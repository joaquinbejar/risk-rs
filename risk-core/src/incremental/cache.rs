//! `IncrementalAccountCache`: exact $O(1)$ per-account incremental margin & scenario evaluator.

use super::funding::InstrumentFunding;
use super::leverage::InstrumentLeverage;
#[cfg(test)]
use super::line_table::ReserveStep;
use super::line_table::{
    BUCKET_HEAD_TAG, CachedPerLotTerms, EMPTY_NODE, INITIAL_RESTING_BUCKETS, LineAggregate,
    LineOverlayMemo, LineRestingAcc, LineRestingPatch, LineRestingScan, LineRestingScanCtx,
    LineSyncedMark, LineTable, MAX_RESERVABLE_NODES, MarkPairNode, RestingNode, ShapeNode,
    splitmix64,
};
use super::sample_sort::MaterializeSortScratch;
use super::tiers::{
    ABS_GUARD_LIMIT, CacheStats, LinearTierTable, compute_order_risk_terms,
    per_lot_mark_delta_and_principal,
};
use crate::traits::{
    FeeModel, MarginOracle, MarginQuery, RestingOrderExposure, quantize_fee_quanta,
};
use crate::types::{
    AccountId, CollateralPool, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind,
    NewOrderInput, PositionEntry, RejectReason, RiskError, SellFeeBound, Side,
};

/// Per-account exact fixed-point incremental evaluator (ADR 0003 §4.A).
///
/// It covers one collateral pool: a host with several pools keeps one cache per
/// `(account, pool)` (see [`Self::with_pool`]) and passes only the positions and orders of it.
///
/// On a clean position-less instrument line (`pos_count == 0 && q_lots == 0`, `!orders_stale`,
/// `!resting_marks_dirty`), `(mark_price_ticks, index_price_ticks)` is deterministically defined
/// as the lexicographic maximum across all live resting orders on that instrument.
///
/// On a dirty position-less line (`pos_count == 0`, `resting_marks_dirty == true`), resting marks
/// must remain uniform at the synced mark: [`Self::on_mark_with_losses`] rejects position-less
/// lines with mixed resting marks, and [`Self::apply_order`] / [`Self::on_fill`] reject off-mark
/// orders on synced position-less lines.
///
/// Per-line shape fallback chains are built lazily on the first dirty-line shape-fallback lookup
/// per line per rebuild in `ensure_line_shape_indexed`: that first lookup on a dirty line pays a
/// one-off `O(R_line)` scan (`0` heap allocations when [`Self::reserve_resting_capacity`] is sized;
/// allocates on unreserved caches), while all subsequent removals/fills on that line are `O(1)`.
///
/// Order-mark tracking maintains `(posless_top_pair, posless_top_count, posless_total_orders)`
/// lazily across [`Self::rebuild`] (`O(1)` per order, `0 B` `mark_pair_arena` allocated). On any
/// uniform/clean line (both position-less and positioned, `top_count == total`), adding a distinct
/// `(mark, index)` pair via [`Self::apply_order`] or [`Self::on_fill`] promotes in `O(1)` to a
/// 2-node intrusive `64 B` balanced AVL tree over `mark_pair_arena` (consuming **2 `MarkPairNode`s**
/// for that line, and collapsing back in `O(1)`), with **worst-case `O(log D)`** insert,
/// arbitrary delete, and top-mark removal regardless of trending/anchor patterns or position
/// closes. Note that this `O(log D)` intrusive `64 B` AVL constant factor (`Z5P` / `M3`) applies
/// to positioned lines carrying multiple distinct `(mark, index)` pairs just as it does to
/// position-less lines, trading a modest mean constant factor for worst-case `O(log D)` bounds
/// and `O(1)` position closes. On a mixed-mark line from [`Self::rebuild`] (`0 < top_count < total`), removing the
/// unique top-mark order on a positioned (`pos_count > 0 || q_lots != 0`) line defers
/// materialization in `O(1)` (`top_count = 0`, `0` `MarkPairNode`s allocated) until transitioning
/// to position-less; removing/replacing the unique top-mark order on a position-less mixed-mark
/// line (or transitioning a deferred positioned line to position-less) triggers at most once per
/// line per rebuild a one-off iterative bottom-up balanced AVL build in `materialize_line_mark_heap`
/// (`O(R_line + D)` when monotonic, pairwise-disjoint run concatenation, or via zero-waste budgeted
/// `2..=65`-way streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for
/// `5..=65` runs applies a small-`d` (`<= 8,192`) `O(k log d)` overlapped-mass pre-merge early-abort
/// check and monitors sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with
/// continuous `k`/run-interleave-aware thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on
/// abort performs an early abort (`<= 12.5%` emitted -> full sample sort + AVL link) or
/// suffix-preserving late abort (`> 12.5%` emitted -> preserves the emitted AVL prefix while
/// compacting/sample-sorting and streaming only the unconsumed suffix) — or worst-case `O(R_line + D log D)`
/// via a dense-mark shift-bucket fast path when `max_mark - min_mark <= 4 * n` and per-cache
/// salted SplitMix64 smooth padded Eytzinger (`2..=256`) sample sort with
/// top-8-bit MSD shift-bucket skew fallback + introsort depth guard, 16-lane intrusive gather, and
/// L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)` using
/// exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit spans (and `<= 512` L1
/// cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with
/// recursive radix tie-breaking for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`,
/// reserved when capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key`
/// over `leaf_u64` when only `leaf_u64` is reserved for `<= 8,192` pairs,
/// using `MarkPairNode::avl_left` as a temporary lane link, keeping caller thread stack usage
/// `<= 16 KiB` in release builds and `<= 32 KiB` in debug builds, with `0`
/// rotations and `0` heap allocations when
/// [`Self::reserve_resting_capacity`], [`Self::try_reserve_resting_capacity`],
/// [`Self::reserve_resting_capacity_with_mark_pairs`], or
/// [`Self::try_reserve_resting_capacity_with_mark_pairs`] is sized; allocates lazily on
/// unreserved caches — `0 B` `materialize_scratch` for `D <= 64`, `O(D)` leaf-only (`16 B/pair` +
/// `3,120 B` `kway_heap`) up to `8,192`, and `380,976 B` only when multi-bucket materialize runs — or if live pairs across all
/// lines exceed `reserved_mark_pair_capacity`), with subsequent top removals running in worst-case
/// `O(log D)`. On a `1M`-record distinct-mark line, first-top-cancel
/// materialization measures `~37.7 ms` reserved monotonic, `~51.8 ms` dense scrambled, `~54.9 ms`
/// sparse 40-bit `random_wide`, and `~51.3 ms` `2^43 + i` + outlier vs `~72.8 ms` cold unreserved
/// (`100k`: `~1.51 ms` reserved monotonic, `~2.36 ms` scrambled, `~4.44 ms` unreserved); preallocate
/// via [`Self::reserve_resting_capacity`] or [`Self::reserve_resting_capacity_with_mark_pairs`]
/// whenever first-top-cancel tail latency matters. Calling [`Self::on_mark_with_losses`] on a line
/// frees its mark-pair AVL tree in `free_line_mark_heap` with `0` heap allocations and zero
/// `mark_pair_hash` recomputation via `BUCKET_HEAD_TAG` in `MarkPairNode::bucket_prev` (Tier 1
/// whole-arena bulk `memset` or Tier 2 dense sequential zero-hash arena reset when that line owns
/// all active mark-pair nodes; Tier 2.5a dense sequential arena scan `O(D_arena)` when
/// `arena.len() <= 4 * D_line`, or Tier 3 single-pass `O(D_line)` zero-hash preorder unlink in
/// sparse multi-line books — amortized `O(1)` per distinct pair placed since the
/// previous sync, measuring `~40.8 µs p50` / `~45.2 µs` Criterion at `10k` and `~397.1 µs p50` /
/// `~463.1 µs` Criterion at `100k` cold multi-line).
///
/// Note on multi-line mark-pair sizing: `max_distinct_mark_pairs` bounds total live distinct
/// `(mark, index)` pairs **summed across all instrument lines**, including the 2 `MarkPairNode`s
/// per line allocated by 2-node promotion whenever a uniform line receives a second distinct pair;
/// size `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes` (for example, `1_024` covers
/// up to `512` uniform lines each carrying one off-mark quote; `600` such lines require
/// `>= 1_200`).
#[derive(Debug, Clone)]
pub struct IncrementalAccountCache {
    pub(super) account: AccountId,
    pub(super) semantics: FillSubsetSemantics,
    pub(super) fee_treatment: FeeTreatment,
    pub(super) tier_table: LinearTierTable,
    pub(super) lines: LineTable,
    pub(super) resting_arena: Vec<RestingNode>,
    pub(super) resting_free_head: u32,
    pub(super) resting_buckets: Vec<u32>,
    pub(super) resting_distinct_len: usize,
    pub(super) shape_arena: Vec<ShapeNode>,
    pub(super) shape_free_head: u32,
    pub(super) shape_buckets: Vec<u32>,
    pub(super) shape_distinct_len: usize,
    pub(super) mark_pair_arena: Vec<MarkPairNode>,
    pub(super) mark_pair_free_head: u32,
    pub(super) mark_pair_buckets: Vec<u32>,
    pub(super) mark_pair_distinct_len: usize,
    pub(super) mark_pair_materialize_buf: Vec<u32>,
    pub(super) materialize_scratch: Box<MaterializeSortScratch>,
    pub(super) reserved_resting_capacity: usize,
    pub(super) reserved_mark_pair_capacity: usize,
    pub(super) total_res: i128,
    pub(super) total_req_lines: i128,
    pub(super) abs_sum: u128,
    pub(super) bad_count: usize,
    pub(super) stale_lines_count: usize,
    pub(super) marks_epoch: u64,
    pub(super) built: bool,
    pub(super) positions_snapshot_dirty: bool,
    pub(super) resting_snapshot_dirty: bool,
    pub(super) tracked_state_version: Option<u64>,
    pub(super) tracked_positions_len: usize,
    pub(super) tracked_resting_len: usize,
    pub(super) tracked_positions_hash: u64,
    pub(super) tracked_resting_hash: u64,
    pub(super) fallback_resting_scratch: Vec<RestingOrderExposure>,
    pub(super) stats: CacheStats,
    /// Chosen leverages, sorted by instrument.
    pub(super) leverages: Vec<InstrumentLeverage>,
    /// Funding terms, sorted by instrument.
    pub(super) funding: Vec<InstrumentFunding>,
    pub(super) pool: CollateralPool,
}

#[inline]
pub(super) fn mix_u64(acc: u64, val: u64) -> u64 {
    let mut x = acc ^ val;
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x.rotate_left(27)
}

#[inline]
pub(super) fn mix_u128(acc: u64, val: u128) -> u64 {
    let lo = mix_u64(acc, val as u64);
    mix_u64(lo, (val >> 64) as u64)
}

#[inline]
pub(super) const fn kind_tag(kind: InstrumentKind) -> u64 {
    match kind {
        InstrumentKind::Spot => 1,
        InstrumentKind::LinearFutureOrPerp => 2,
        InstrumentKind::Option => 3,
    }
}

#[inline]
pub(super) const fn side_tag(side: Side) -> u64 {
    match side {
        Side::Buy => 1,
        Side::Sell => 2,
    }
}

impl IncrementalAccountCache {
    /// Creates an incremental cache for `account`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] for the invalid combination
    /// `(FillSubsetSemantics::AllOrdersFilled, FeeTreatment::RestingFeesIncluded)`.
    #[inline(never)]
    pub fn new(
        account: AccountId,
        semantics: FillSubsetSemantics,
        fee_treatment: FeeTreatment,
        tier_table: LinearTierTable,
    ) -> Result<Self, RiskError> {
        if semantics == FillSubsetSemantics::AllOrdersFilled
            && fee_treatment == FeeTreatment::RestingFeesIncluded
        {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is forbidden; AllOrdersFilled requires FeeTreatment::Adr0014",
            ));
        }
        let pool = CollateralPool {
            cash_quantum: tier_table.cash_quantum,
            ..CollateralPool::default()
        };
        Ok(Self {
            account,
            semantics,
            fee_treatment,
            tier_table,
            lines: LineTable::with_capacity(64),
            resting_arena: Vec::with_capacity(64),
            resting_free_head: EMPTY_NODE,
            resting_buckets: vec![EMPTY_NODE; INITIAL_RESTING_BUCKETS],
            resting_distinct_len: 0,
            shape_arena: Vec::new(),
            shape_free_head: EMPTY_NODE,
            shape_buckets: Vec::new(),
            shape_distinct_len: 0,
            mark_pair_arena: Vec::new(),
            mark_pair_free_head: EMPTY_NODE,
            mark_pair_buckets: Vec::new(),
            mark_pair_distinct_len: 0,
            mark_pair_materialize_buf: Vec::new(),
            materialize_scratch: MaterializeSortScratch::new_boxed(),
            reserved_resting_capacity: 0,
            reserved_mark_pair_capacity: 0,
            total_res: 0,
            total_req_lines: 0,
            abs_sum: 0,
            bad_count: 0,
            stale_lines_count: 0,
            marks_epoch: 0,
            built: false,
            positions_snapshot_dirty: false,
            resting_snapshot_dirty: false,
            tracked_state_version: None,
            tracked_positions_len: 0,
            tracked_resting_len: 0,
            tracked_positions_hash: 0,
            tracked_resting_hash: 0,
            fallback_resting_scratch: Vec::with_capacity(64),
            stats: CacheStats::default(),
            leverages: Vec::new(),
            funding: Vec::new(),
            pool,
        })
    }

    /// Binds the cache to `pool`, which is passed to the fallback [`MarginOracle`].
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if the quantum of `pool` differs from the quantum of
    /// the tier table.
    pub fn with_pool(mut self, pool: CollateralPool) -> Result<Self, RiskError> {
        if pool.cash_quantum != self.tier_table.cash_quantum {
            return Err(RiskError::InvalidConfig(
                "collateral pool cash_quantum must equal the tier table quantum",
            ));
        }
        self.pool = pool;
        Ok(self)
    }

    /// Collateral pool covered by this cache.
    #[must_use]
    pub const fn pool(&self) -> CollateralPool {
        self.pool
    }

    /// Fallibly preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and
    /// `max_distinct_mark_pairs` distinct `(mark_price_ticks, index_price_ticks)` pairs
    /// (`max_load = 0.75`) without heap reallocation on subsequent [`Self::apply_order`],
    /// [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`] calls while live distinct
    /// counts remain within those bounds.
    ///
    /// **Multi-line mark-pair sizing:** `max_distinct_mark_pairs` bounds total live distinct
    /// `(mark, index)` pairs **summed across all instrument lines**, including the **2
    /// `MarkPairNode`s per line** allocated during [`Self::apply_order`] / [`Self::on_fill`]
    /// 2-node AVL promotion whenever a second distinct pair appears on a uniform line (both
    /// position-less and positioned). Size `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes`
    /// (for example, `1_024` covers up to `512` uniform lines each carrying one off-mark quote; `600`
    /// such lines require `>= 1_200` pairs). Both [`Self::apply_order`] / [`Self::on_fill`] 2-node
    /// promotion and `materialize_line_mark_heap` will allocate if total live pairs across all
    /// lines exceed `reserved_mark_pair_capacity` (on a `1M`-record distinct-mark line, first
    /// materialization measures `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` scrambled, sparse
    /// `random_wide`, and outlier vs `~72.8 ms` cold unreserved).
    ///
    /// **Memory footprint:** preallocates one `240 B` `RestingNode`, one `32 B` `ShapeNode`, and
    /// `4 B` each in `resting_buckets` and `shape_buckets` per `max_resting_orders` (`~288.8 B/order`
    /// at `1_000_000` orders), plus one `64 B` `MarkPairNode`, `4 B` in `mark_pair_buckets`, and
    /// `4 B` in `mark_pair_materialize_buf` per `max_distinct_mark_pairs` (plus tiered
    /// `materialize_scratch`: `0 B` when `max_distinct_mark_pairs <= 64`, `16 * max_distinct_mark_pairs`
    /// leaf-only bytes up to `8,192` pairs, and `377,856 B` full sample-sort scratch above `8,192`).
    /// Callers with uniform or bounded-mark books can pass a small `max_distinct_mark_pairs` (for
    /// example `1_024`, covering up to `512` uniform lines each with one off-mark quote and yielding
    /// `275.48 MiB` total at `1_000_000` orders, well under `285 MiB`).
    ///
    /// Clamps retained reservations to the peak of prior reservations so subsequent
    /// [`Self::rebuild`] calls never shrink below the reserved capacity.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if either requested capacity exceeds
    /// `1 << 29` (`MAX_RESERVABLE_NODES`, `536_870_912`), if checked bucket sizing overflows
    /// `usize`, or if `Vec::try_reserve` / `Vec::try_reserve_exact` fails, leaving prior
    /// reservations and live cache state intact.
    ///
    /// Reservations proceed virtual-first in strict order: arenas and scratch buffers
    /// (`resting_arena`, `shape_arena`, `mark_pair_arena`, `mark_pair_materialize_buf`,
    /// `materialize_scratch`) are reserved before any bucket tables, then `resting_buckets`,
    /// `shape_buckets`, and
    /// `mark_pair_buckets` are reserved unfilled via `Vec::try_reserve_exact`, and only after
    /// all reservations succeed are the bucket tables resized/filled with `EMPTY_NODE` and
    /// rehashed. Thus an arena reservation failure allocates and faults zero bucket tables
    /// (earlier arenas that succeeded before a later failure may retain grown virtual capacity
    /// without page writes, while live lengths, contents, and `reserved_*` bounds stay
    /// intact). Note that `try_reserve` / `try_reserve_exact` validate allocator / OS virtual
    /// reservation only and cannot detect deferred overcommit exhaustion (for example under
    /// Linux `vm.overcommit_memory = 1`).
    pub fn try_reserve_resting_capacity_with_mark_pairs(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
    ) -> Result<(), RiskError> {
        #[cfg(test)]
        {
            self.try_reserve_resting_capacity_with_mark_pairs_inner(
                max_resting_orders,
                max_distinct_mark_pairs,
                None,
                None,
            )
        }
        #[cfg(not(test))]
        {
            self.try_reserve_resting_capacity_with_mark_pairs_inner(
                max_resting_orders,
                max_distinct_mark_pairs,
            )
        }
    }

    pub(super) fn try_reserve_resting_capacity_with_mark_pairs_inner(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
        #[cfg(test)] fail_on_step: Option<ReserveStep>,
        #[cfg(test)] mut trace: Option<&mut Vec<ReserveStep>>,
    ) -> Result<(), RiskError> {
        let target_arena = self.reserved_resting_capacity.max(max_resting_orders);
        let target_mp_arena = self
            .reserved_mark_pair_capacity
            .max(max_distinct_mark_pairs);
        if target_arena > MAX_RESERVABLE_NODES {
            return Err(RiskError::InvalidInput(
                "max_resting_orders exceeds u32 node arena limit",
            ));
        }
        if target_mp_arena > MAX_RESERVABLE_NODES {
            return Err(RiskError::InvalidInput(
                "max_distinct_mark_pairs exceeds u32 node arena limit",
            ));
        }
        let target_buckets =
            if target_arena > 0 {
                Some(Self::checked_bucket_capacity_for(target_arena).ok_or(
                    RiskError::InvalidInput("max_resting_orders bucket capacity overflow"),
                )?)
            } else {
                None
            };
        let target_mp_buckets = if target_mp_arena > 0 {
            Some(Self::checked_bucket_capacity_for(target_mp_arena).ok_or(
                RiskError::InvalidInput("max_distinct_mark_pairs bucket capacity overflow"),
            )?)
        } else {
            None
        };

        // 1. Reserve arenas and scratch buffers first (virtual reservation only, no page writes).
        if target_arena > 0 {
            if self.resting_arena.capacity() < target_arena {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::RestingArena);
                    }
                    if fail_on_step == Some(ReserveStep::RestingArena) {
                        return Err(RiskError::InvalidInput("resting arena reservation failed"));
                    }
                }
                let additional = target_arena.saturating_sub(self.resting_arena.len());
                self.resting_arena
                    .try_reserve(additional)
                    .map_err(|_| RiskError::InvalidInput("resting arena reservation failed"))?;
            }
            if self.shape_arena.capacity() < target_arena {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::ShapeArena);
                    }
                    if fail_on_step == Some(ReserveStep::ShapeArena) {
                        return Err(RiskError::InvalidInput("shape arena reservation failed"));
                    }
                }
                let shape_additional = target_arena.saturating_sub(self.shape_arena.len());
                self.shape_arena
                    .try_reserve(shape_additional)
                    .map_err(|_| RiskError::InvalidInput("shape arena reservation failed"))?;
            }
        }
        if target_mp_arena > 0 && self.mark_pair_arena.capacity() < target_mp_arena {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairArena);
                }
                if fail_on_step == Some(ReserveStep::MarkPairArena) {
                    return Err(RiskError::InvalidInput(
                        "mark-pair arena reservation failed",
                    ));
                }
            }
            let mp_additional = target_mp_arena.saturating_sub(self.mark_pair_arena.len());
            self.mark_pair_arena
                .try_reserve(mp_additional)
                .map_err(|_| RiskError::InvalidInput("mark-pair arena reservation failed"))?;
        }
        if target_mp_arena > 0 && self.mark_pair_materialize_buf.capacity() < target_mp_arena {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairMaterializeBuf);
                }
                if fail_on_step == Some(ReserveStep::MarkPairMaterializeBuf) {
                    return Err(RiskError::InvalidInput(
                        "mark-pair materialize buffer reservation failed",
                    ));
                }
            }
            let buf_additional =
                target_mp_arena.saturating_sub(self.mark_pair_materialize_buf.len());
            self.mark_pair_materialize_buf
                .try_reserve(buf_additional)
                .map_err(|_| {
                    RiskError::InvalidInput("mark-pair materialize buffer reservation failed")
                })?;
        }
        if target_mp_arena > 64 && !self.materialize_scratch.is_reserved_for(target_mp_arena) {
            #[cfg(test)]
            {
                if let Some(ref mut log) = trace {
                    log.push(ReserveStep::MarkPairMaterializeScratch);
                }
                if fail_on_step == Some(ReserveStep::MarkPairMaterializeScratch) {
                    return Err(RiskError::InvalidInput(
                        "materialize sort scratch reservation failed",
                    ));
                }
            }
            self.materialize_scratch
                .try_reserve_for_mark_pairs(target_mp_arena)?;
        }

        // 2. Reserve bucket tables unfilled (`len == 0`, zero page writes).
        let new_resting_buckets = match target_buckets {
            Some(cap) if cap > self.resting_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::RestingBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::RestingBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };
        let new_shape_buckets = match target_buckets {
            Some(cap) if cap > self.shape_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::ShapeBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::ShapeBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };
        let new_mp_buckets = match target_mp_buckets {
            Some(cap) if cap > self.mark_pair_buckets.len() => {
                #[cfg(test)]
                {
                    if let Some(ref mut log) = trace {
                        log.push(ReserveStep::MarkPairBucketsReserve);
                    }
                    if fail_on_step == Some(ReserveStep::MarkPairBucketsReserve) {
                        return Err(RiskError::InvalidInput("bucket table reservation failed"));
                    }
                }
                Some((cap, Self::try_reserve_unfilled_buckets(cap)?))
            }
            _ => None,
        };

        // 3. Only after every arena, buffer, and bucket reservation succeeded, fill & rehash.
        #[cfg(test)]
        if let Some(ref mut log) = trace {
            log.push(ReserveStep::BucketsFillAndRehash);
        }
        self.reserved_resting_capacity = target_arena;
        self.reserved_mark_pair_capacity = target_mp_arena;
        if let Some((cap, mut buckets)) = new_resting_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_resting_buckets_into(buckets);
        }
        if let Some((cap, mut buckets)) = new_shape_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_shape_buckets_into(buckets);
        }
        if let Some((cap, mut buckets)) = new_mp_buckets {
            buckets.resize(cap, EMPTY_NODE);
            self.rehash_mark_pair_buckets_into(buckets);
        }
        Ok(())
    }

    /// Fallibly preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and distinct
    /// `(mark, index)` pairs (`max_load = 0.75`) without heap reallocation on subsequent
    /// [`Self::apply_order`], [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`]
    /// calls.
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] with
    /// `(max_resting_orders, max_resting_orders)`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `max_resting_orders` exceeds
    /// `1 << 29` (`MAX_RESERVABLE_NODES`, `536_870_912`), overflows bucket sizing, or fails allocation, leaving prior
    /// reservations and live cache state intact (see
    /// [`Self::try_reserve_resting_capacity_with_mark_pairs`] for allocation ordering and OS
    /// overcommit caveats).
    pub fn try_reserve_resting_capacity(
        &mut self,
        max_resting_orders: usize,
    ) -> Result<(), RiskError> {
        self.try_reserve_resting_capacity_with_mark_pairs(max_resting_orders, max_resting_orders)
    }

    /// Preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and
    /// `max_distinct_mark_pairs` distinct `(mark_price_ticks, index_price_ticks)` pairs
    /// (`max_load = 0.75`) without heap reallocation on subsequent [`Self::apply_order`],
    /// [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`] calls while live distinct
    /// counts remain within those bounds.
    ///
    /// **Multi-line mark-pair sizing:** `max_distinct_mark_pairs` bounds total live distinct
    /// `(mark, index)` pairs **summed across all instrument lines**, including the **2
    /// `MarkPairNode`s per line** allocated during [`Self::apply_order`] / [`Self::on_fill`]
    /// 2-node AVL promotion whenever a second distinct pair appears on a uniform line (both
    /// position-less and positioned). Callers should size
    /// `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes` (for example, `1_024` covers
    /// up to `512` uniform lines each carrying one off-mark quote; `600` such lines require
    /// `>= 1_200` pairs). Both [`Self::apply_order`] / [`Self::on_fill`] 2-node promotion and
    /// `materialize_line_mark_heap` will allocate if live pairs across all lines exceed
    /// `reserved_mark_pair_capacity` (on a `1M`-record distinct-mark line, first materialization
    /// measures `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` scrambled, sparse `random_wide`,
    /// and outlier vs `~72.8 ms` cold unreserved).
    ///
    /// **Memory footprint:** preallocates one `240 B` `RestingNode`, one `32 B` `ShapeNode`, and
    /// `4 B` each in `resting_buckets` and `shape_buckets` per `max_resting_orders` (`~288.8 B/order`
    /// at `1_000_000` orders), plus one `64 B` `MarkPairNode`, `4 B` in `mark_pair_buckets`, and
    /// `4 B` in `mark_pair_materialize_buf` per `max_distinct_mark_pairs` (plus tiered
    /// `materialize_scratch`: `0 B` when `max_distinct_mark_pairs <= 64`, `16 * max_distinct_mark_pairs`
    /// leaf-only bytes up to `8,192` pairs, and `377,856 B` full sample-sort scratch above `8,192`).
    /// Callers with uniform or bounded-mark books can pass a small `max_distinct_mark_pairs` (for
    /// example `1_024`, yielding `275.48 MiB` total at `1_000_000` orders, well under `285 MiB`).
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] and ignores errors so
    /// out-of-range inputs (such as `(0, usize::MAX / 2)` or `(usize::MAX / 2, 0)`) or
    /// unallocatable sizes return cleanly without panicking or aborting and leave prior state
    /// intact. Callers who want explicit failure notification should use
    /// [`Self::try_reserve_resting_capacity_with_mark_pairs`].
    ///
    /// Clamps retained reservations to the peak of prior reservations so subsequent
    /// [`Self::rebuild`] calls never shrink below the reserved capacity.
    pub fn reserve_resting_capacity_with_mark_pairs(
        &mut self,
        max_resting_orders: usize,
        max_distinct_mark_pairs: usize,
    ) {
        let _ = self.try_reserve_resting_capacity_with_mark_pairs(
            max_resting_orders,
            max_distinct_mark_pairs,
        );
    }

    /// Preallocates the internal resting-order index arenas and power-of-two lookup buckets
    /// to accommodate at least `max_resting_orders` distinct resting orders and distinct
    /// `(mark, index)` pairs (`max_load = 0.75`) without heap reallocation on subsequent
    /// [`Self::apply_order`], [`Self::remove_order`], [`Self::on_fill`], or [`Self::rebuild`]
    /// calls (including mixed-mark balanced AVL tree materialization, `apply_order` / `on_fill`
    /// 2-node promotion, and dirty-line shape-chain indexing).
    ///
    /// Delegates to [`Self::try_reserve_resting_capacity_with_mark_pairs`] with
    /// `(max_resting_orders, max_resting_orders)` (`~365.5 B/order`, `348.61 MiB` at `1_000_000`
    /// orders) and ignores errors so out-of-range or unallocatable inputs return cleanly without
    /// panicking or aborting while leaving prior state intact. Call
    /// [`Self::reserve_resting_capacity_with_mark_pairs`] directly when a smaller distinct
    /// mark-pair bound suffices (`275.48 MiB`, `< 285 MiB` at `1_000_000` orders and `1_024` pairs), or
    /// [`Self::try_reserve_resting_capacity`] when explicit failure notification is needed.
    ///
    /// Unreserved [`Self::rebuild`] calls instead leave `shape_arena` / `shape_buckets` and
    /// `mark_pair_arena` / `mark_pair_buckets` / `mark_pair_materialize_buf` /
    /// `materialize_scratch` unallocated (`236.88 MiB` at `1_000_000` orders): shape chains are
    /// built lazily on the first dirty-line shape-fallback lookup per line per rebuild (a one-off
    /// `O(R_line)` scan), and balanced AVL trees are materialized lazily bottom-up at most once per
    /// line per rebuild when removing the unique top-mark order on a rebuilt mixed-mark position-less
    /// line (or deferred on positioned lines until transitioning to position-less), sizing
    /// `materialize_scratch` lazily (`0 B` for `D <= 64`, `O(D)` leaf-only (`16 B/pair`) up to
    /// `8,192`, `377,856 B` only when multi-bucket materialize runs; `1M` distinct-mark first materialization
    /// measures `~72.8 ms` cold unreserved vs `~37.7 ms` reserved monotonic / `~51.3–54.9 ms`
    /// reserved scrambled, sparse `random_wide`, and outlier; `100k`: `~4.44 ms` unreserved vs
    /// `~1.51 ms` reserved monotonic / `~2.36 ms` reserved scrambled; preallocate when
    /// first-top-cancel tail latency matters).
    pub fn reserve_resting_capacity(&mut self, max_resting_orders: usize) {
        let _ = self
            .try_reserve_resting_capacity_with_mark_pairs(max_resting_orders, max_resting_orders);
    }

    #[inline]
    pub(super) fn checked_bucket_capacity_for(distinct_orders: usize) -> Option<usize> {
        if distinct_orders > MAX_RESERVABLE_NODES {
            return None;
        }
        distinct_orders
            .checked_mul(4)?
            .checked_div(3)?
            .checked_add(1)?
            .max(INITIAL_RESTING_BUCKETS)
            .checked_next_power_of_two()
    }

    #[cold]
    pub(super) fn try_reserve_unfilled_buckets(
        target_buckets: usize,
    ) -> Result<Vec<u32>, RiskError> {
        let mut v = Vec::new();
        v.try_reserve_exact(target_buckets)
            .map_err(|_| RiskError::InvalidInput("bucket table reservation failed"))?;
        Ok(v)
    }

    #[inline]
    pub(super) fn bucket_capacity_for(distinct_orders: usize) -> usize {
        (distinct_orders.saturating_mul(4) / 3)
            .saturating_add(1)
            .max(INITIAL_RESTING_BUCKETS)
            .next_power_of_two()
    }

    /// Returns telemetry counters (`answered`, `fallbacks`, `builds`, `deferred`,
    /// `overlay_unmemoizable_misses`).
    #[must_use]
    pub const fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Returns the current marks epoch stored in the cache.
    #[must_use]
    pub const fn marks_epoch(&self) -> u64 {
        self.marks_epoch
    }

    /// Records that the cache's incremental state now matches host snapshot `state_version`
    /// so subsequent [`Self::evaluate_candidate_versioned`] calls with `state_version` avoid
    /// a full rebuild.
    #[inline]
    pub fn ack_state_version(&mut self, state_version: u64) {
        self.built = true;
        self.tracked_state_version = Some(state_version);
    }

    #[inline]
    pub(super) fn line_position_entry(line: &LineAggregate) -> PositionEntry {
        PositionEntry {
            instrument_id: line.instrument_id,
            kind: line.kind,
            position_lots: line.q_lots,
            basis_quanta: line.basis_quanta,
            mark_price_ticks: line.mark_price_ticks,
            index_price_ticks: line.index_price_ticks,
            lot_size: line.lot_size,
            contract_num: line.contract_num,
            contract_den: line.contract_den,
            tick_size: line.tick_size,
        }
    }

    #[inline]
    pub(super) fn position_entry_hash(p: &PositionEntry) -> u64 {
        let mut h = 0x517C_C1B7_2722_0A95_u64;
        h = mix_u64(h, p.instrument_id.0);
        h = mix_u64(h, kind_tag(p.kind));
        h = mix_u64(h, p.position_lots as u64);
        h = mix_u128(h, p.basis_quanta as u128);
        h = mix_u128(h, p.mark_price_ticks);
        h = mix_u128(h, p.index_price_ticks);
        h = mix_u128(h, p.lot_size);
        h = mix_u128(h, p.contract_num);
        h = mix_u128(h, p.contract_den);
        h = mix_u128(h, p.tick_size);
        splitmix64(h)
    }

    #[inline]
    pub(super) fn shape_hash(r: &RestingOrderExposure) -> u64 {
        let mut h = 0x9E37_79B9_7F4A_7C15_u64;
        h = mix_u64(h, r.instrument_id.0);
        h = mix_u64(h, kind_tag(r.kind));
        h = mix_u64(h, side_tag(r.side));
        h = mix_u64(h, r.qty_lots);
        h = mix_u128(h, r.limit_price_ticks);
        h = mix_u128(h, r.lot_size);
        h = mix_u128(h, r.contract_num);
        h = mix_u128(h, r.contract_den);
        h = mix_u128(h, r.tick_size);
        h = mix_u64(h, u64::from(r.res_excluded));
        if r.res_excluded && r.kind == InstrumentKind::Spot && r.side == Side::Buy {
            h = mix_u128(h, r.res_quanta as u128);
        }
        splitmix64(h)
    }

    #[inline]
    pub(super) fn same_order_shape(a: &RestingOrderExposure, b: &RestingOrderExposure) -> bool {
        let spot_res_ok = if a.res_excluded && a.kind == InstrumentKind::Spot && a.side == Side::Buy
        {
            a.res_quanta == b.res_quanta
        } else {
            true
        };
        a.instrument_id == b.instrument_id
            && a.kind == b.kind
            && a.side == b.side
            && a.qty_lots == b.qty_lots
            && a.limit_price_ticks == b.limit_price_ticks
            && a.lot_size == b.lot_size
            && a.contract_num == b.contract_num
            && a.contract_den == b.contract_den
            && a.tick_size == b.tick_size
            && a.res_excluded == b.res_excluded
            && spot_res_ok
    }

    #[inline]
    pub(super) fn resting_entry_hash(r: &RestingOrderExposure) -> u64 {
        let mut h = 0x9E37_79B9_7F4A_7C15_u64;
        h = mix_u64(h, r.instrument_id.0);
        h = mix_u64(h, kind_tag(r.kind));
        h = mix_u64(h, side_tag(r.side));
        h = mix_u64(h, r.qty_lots);
        h = mix_u128(h, r.limit_price_ticks);
        h = mix_u128(h, r.mark_price_ticks);
        h = mix_u128(h, r.index_price_ticks);
        h = mix_u128(h, r.lot_size);
        h = mix_u128(h, r.contract_num);
        h = mix_u128(h, r.contract_den);
        h = mix_u128(h, r.tick_size);
        h = mix_u128(h, r.frag_loss_quanta as u128);
        h = mix_u128(h, r.raw_loss_quanta as u128);
        h = mix_u64(h, u64::from(r.res_excluded));
        h = mix_u128(h, r.res_quanta as u128);
        splitmix64(h)
    }

    pub(super) fn positions_sum_hash(positions: &[PositionEntry]) -> u64 {
        let mut sum = 0_u64;
        for p in positions {
            sum = sum.wrapping_add(Self::position_entry_hash(p));
        }
        sum
    }

    pub(super) fn resting_sum_hash(resting: &[RestingOrderExposure]) -> u64 {
        let mut sum = 0_u64;
        for r in resting {
            sum = sum.wrapping_add(Self::resting_entry_hash(r));
        }
        sum
    }

    #[inline]
    pub(super) fn alloc_resting_node(&mut self, node: RestingNode) -> Option<u32> {
        if self.resting_free_head != EMPTY_NODE {
            let idx = self.resting_free_head;
            self.resting_free_head = self.resting_arena[idx as usize].line_next;
            self.resting_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.resting_arena.len()).ok()?;
            if idx == EMPTY_NODE {
                return None;
            }
            self.resting_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    pub(super) fn free_resting_node(&mut self, idx: u32) {
        let next_free = self.resting_free_head;
        let slot = &mut self.resting_arena[idx as usize];
        slot.cur_mult = 0;
        slot.stale_mult = 0;
        slot.sync_epoch = 0;
        slot.shape_node = EMPTY_NODE;
        slot.line_prev = EMPTY_NODE;
        slot.line_next = next_free;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = EMPTY_NODE;
        slot.shape_member_prev = EMPTY_NODE;
        slot.shape_member_next = EMPTY_NODE;
        self.resting_free_head = idx;
    }

    #[inline]
    pub(super) fn alloc_shape_node(&mut self, node: ShapeNode) -> Option<u32> {
        if self.shape_free_head != EMPTY_NODE {
            let idx = self.shape_free_head;
            self.shape_free_head = self.shape_arena[idx as usize].bucket_next;
            self.shape_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.shape_arena.len()).ok()?;
            if idx == EMPTY_NODE {
                return None;
            }
            self.shape_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    pub(super) fn free_shape_node(&mut self, idx: u32) {
        let next_free = self.shape_free_head;
        let slot = &mut self.shape_arena[idx as usize];
        slot.total_mult = 0;
        slot.head_exact = EMPTY_NODE;
        slot.tail_exact = EMPTY_NODE;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = next_free;
        self.shape_free_head = idx;
    }

    #[cold]
    pub(super) fn rehash_resting_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        if new_buckets.len() <= self.resting_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.resting_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let next = self.resting_arena[cur as usize].bucket_next;
                let b = (self.resting_arena[cur as usize].entry_hash as usize) & mask;
                let old_head = new_buckets[b];
                self.resting_arena[cur as usize].bucket_prev = EMPTY_NODE;
                self.resting_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.resting_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.resting_buckets = new_buckets;
    }

    #[cold]
    pub(super) fn rehash_resting_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap.max(INITIAL_RESTING_BUCKETS).next_power_of_two();
        if new_cap <= self.resting_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_resting_buckets_into(new_buckets);
    }

    #[cold]
    pub(super) fn rehash_shape_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        if new_buckets.len() <= self.shape_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.shape_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let next = self.shape_arena[cur as usize].bucket_next;
                let b = (self.shape_arena[cur as usize].shape_hash as usize) & mask;
                let old_head = new_buckets[b];
                self.shape_arena[cur as usize].bucket_prev = EMPTY_NODE;
                self.shape_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.shape_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.shape_buckets = new_buckets;
    }

    #[cold]
    pub(super) fn rehash_shape_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap.max(INITIAL_RESTING_BUCKETS).next_power_of_two();
        if new_cap <= self.shape_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_shape_buckets_into(new_buckets);
    }

    #[inline]
    pub(super) fn bump_line_sync_epoch(&mut self, line_idx: usize) {
        let cur_epoch = self.lines.resting_sync_epoch[line_idx];
        if cur_epoch == u32::MAX {
            let mut cur = self.lines.resting_heads[line_idx];
            while cur != EMPTY_NODE {
                let node = &mut self.resting_arena[cur as usize];
                node.stale_mult = node.stale_mult.saturating_add(node.cur_mult);
                node.cur_mult = 0;
                node.sync_epoch = 0;
                cur = node.line_next;
            }
            self.lines.resting_sync_epoch[line_idx] = 1;
        } else {
            self.lines.resting_sync_epoch[line_idx] = cur_epoch + 1;
        }
    }

    #[inline]
    pub(super) fn find_shape_node(
        &self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        sh: u64,
    ) -> Option<u32> {
        if self.shape_buckets.is_empty() {
            return None;
        }
        let Ok(line_u32) = u32::try_from(line_idx) else {
            return None;
        };
        let mask = self.shape_buckets.len() - 1;
        let bucket_idx = (sh as usize) & mask;
        let mut cur = self.shape_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &self.shape_arena[cur as usize];
            if node.line_idx == line_u32
                && node.shape_hash == sh
                && node.head_exact != EMPTY_NODE
                && Self::same_order_shape(&self.resting_arena[node.head_exact as usize].ord, ord)
            {
                return Some(cur);
            }
            cur = node.bucket_next;
        }
        None
    }

    #[inline]
    pub(super) fn get_or_insert_shape_node(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        sh: u64,
    ) -> Option<u32> {
        if let Some(existing_shape) = self.find_shape_node(line_idx, ord, sh) {
            return Some(existing_shape);
        }
        if self.shape_buckets.is_empty() {
            self.shape_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        } else if self.shape_distinct_len.saturating_mul(4)
            >= self.shape_buckets.len().saturating_mul(3)
        {
            let next_cap = self.shape_buckets.len().saturating_mul(2);
            self.rehash_shape_buckets(next_cap);
        }
        let line_u32 = u32::try_from(line_idx).ok()?;
        let s_mask = self.shape_buckets.len() - 1;
        let s_bucket_idx = (sh as usize) & s_mask;
        let s_bucket_head = self.shape_buckets[s_bucket_idx];
        let new_shape = ShapeNode {
            shape_hash: sh,
            total_mult: 0,
            tail_exact: EMPTY_NODE,
            line_idx: line_u32,
            head_exact: EMPTY_NODE,
            bucket_prev: EMPTY_NODE,
            bucket_next: s_bucket_head,
        };
        let new_shape_idx = self.alloc_shape_node(new_shape)?;
        if s_bucket_head != EMPTY_NODE {
            self.shape_arena[s_bucket_head as usize].bucket_prev = new_shape_idx;
        }
        self.shape_buckets[s_bucket_idx] = new_shape_idx;
        self.shape_distinct_len = self.shape_distinct_len.saturating_add(1);
        Some(new_shape_idx)
    }

    #[inline]
    pub(super) fn link_resting_node_into_shape(
        &mut self,
        shape_idx: u32,
        node_idx: u32,
        mult: u32,
        at_head: bool,
    ) {
        if at_head {
            let head = self.shape_arena[shape_idx as usize].head_exact;
            if head == EMPTY_NODE {
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            } else {
                self.resting_arena[head as usize].shape_member_prev = node_idx;
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = head;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            }
        } else {
            let tail = self.shape_arena[shape_idx as usize].tail_exact;
            if tail == EMPTY_NODE {
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = EMPTY_NODE;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.head_exact = node_idx;
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            } else {
                self.resting_arena[tail as usize].shape_member_next = node_idx;
                let node = &mut self.resting_arena[node_idx as usize];
                node.shape_node = shape_idx;
                node.shape_member_prev = tail;
                node.shape_member_next = EMPTY_NODE;
                let s = &mut self.shape_arena[shape_idx as usize];
                s.tail_exact = node_idx;
                s.total_mult = s.total_mult.saturating_add(mult);
            }
        }
    }

    #[inline]
    pub(super) fn move_shape_member_to_tail(&mut self, shape_idx: u32, node_idx: u32) {
        let tail = self.shape_arena[shape_idx as usize].tail_exact;
        if tail == node_idx || tail == EMPTY_NODE {
            return;
        }
        let sm_prev = self.resting_arena[node_idx as usize].shape_member_prev;
        let sm_next = self.resting_arena[node_idx as usize].shape_member_next;
        if sm_prev == EMPTY_NODE {
            self.shape_arena[shape_idx as usize].head_exact = sm_next;
        } else {
            self.resting_arena[sm_prev as usize].shape_member_next = sm_next;
        }
        if sm_next != EMPTY_NODE {
            self.resting_arena[sm_next as usize].shape_member_prev = sm_prev;
        }
        self.resting_arena[tail as usize].shape_member_next = node_idx;
        let node = &mut self.resting_arena[node_idx as usize];
        node.shape_member_prev = tail;
        node.shape_member_next = EMPTY_NODE;
        self.shape_arena[shape_idx as usize].tail_exact = node_idx;
    }

    pub(super) fn ensure_line_shape_indexed(&mut self, line_idx: usize) {
        if self.lines.shape_indexed[line_idx] {
            return;
        }
        self.lines.shape_indexed[line_idx] = true;
        if self.shape_buckets.is_empty() {
            self.shape_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        }
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let (ord, next, sync_epoch, cur_mult, stale_mult) = {
                let node = &self.resting_arena[cur as usize];
                (
                    node.ord,
                    node.line_next,
                    node.sync_epoch,
                    node.cur_mult,
                    node.stale_mult,
                )
            };
            let total_mult = cur_mult.saturating_add(stale_mult);
            let sh = Self::shape_hash(&ord);
            if let Some(shape_idx) = self.get_or_insert_shape_node(line_idx, &ord, sh) {
                let is_stale = sync_epoch != line_sync_epoch || stale_mult > 0;
                self.link_resting_node_into_shape(shape_idx, cur, total_mult, is_stale);
            }
            cur = next;
        }
    }

    #[inline(never)]
    pub(super) fn find_resting_node_dirty_shape(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
    ) -> Option<(u32, bool)> {
        if !self.lines.resting_marks_dirty[line_idx] {
            return None;
        }
        let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx] else {
            return None;
        };
        if ord.mark_price_ticks != mark || ord.index_price_ticks != index {
            return None;
        }
        self.ensure_line_shape_indexed(line_idx);
        let sh = Self::shape_hash(ord);
        let shape_idx = self.find_shape_node(line_idx, ord, sh)?;
        let head = self.shape_arena[shape_idx as usize].head_exact;
        if head == EMPTY_NODE {
            return None;
        }
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let head_node = &self.resting_arena[head as usize];
        if head_node.sync_epoch != line_sync_epoch || head_node.stale_mult > 0 {
            Some((head, false))
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn find_resting_node_with_hash(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        eh: u64,
    ) -> Option<(u32, bool)> {
        if !self.resting_buckets.is_empty() {
            let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
            let mask = self.resting_buckets.len() - 1;
            let bucket_idx = (eh as usize) & mask;
            let mut cur = self.resting_buckets[bucket_idx];
            while cur != EMPTY_NODE {
                let node = &self.resting_arena[cur as usize];
                if node.entry_hash == eh && node.ord == *ord {
                    if node.sync_epoch == line_sync_epoch && node.cur_mult > 0 {
                        return Some((cur, true));
                    }
                    break;
                }
                cur = node.bucket_next;
            }
        }
        if !self.lines.resting_marks_dirty[line_idx] {
            return None;
        }
        self.find_resting_node_dirty_shape(line_idx, ord)
    }

    #[inline]
    pub(super) fn insert_resting_node_with_hash(
        &mut self,
        line_idx: usize,
        ord: RestingOrderExposure,
        eh: u64,
    ) {
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let mask = self.resting_buckets.len() - 1;
        let bucket_idx = (eh as usize) & mask;
        let mut cur = self.resting_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &mut self.resting_arena[cur as usize];
            if node.entry_hash == eh && node.ord == ord {
                node.normalize(line_sync_epoch);
                if let Some(next_cur) = node.cur_mult.checked_add(1) {
                    node.cur_mult = next_cur;
                    let shape_idx = node.shape_node;
                    if shape_idx != EMPTY_NODE {
                        let s_node = &mut self.shape_arena[shape_idx as usize];
                        s_node.total_mult = s_node.total_mult.saturating_add(1);
                    }
                }
                return;
            }
            cur = node.bucket_next;
        }

        if self.resting_distinct_len.saturating_mul(4)
            >= self.resting_buckets.len().saturating_mul(3)
        {
            let next_cap = self.resting_buckets.len().saturating_mul(2);
            self.rehash_resting_buckets(next_cap);
        }

        let mask = self.resting_buckets.len() - 1;
        let bucket_idx = (eh as usize) & mask;
        let line_head = self.lines.resting_heads[line_idx];
        let bucket_head = self.resting_buckets[bucket_idx];

        let new_node = RestingNode {
            ord,
            entry_hash: eh,
            sync_epoch: line_sync_epoch,
            cur_mult: 1,
            stale_mult: 0,
            shape_node: EMPTY_NODE,
            line_prev: EMPTY_NODE,
            line_next: line_head,
            bucket_prev: EMPTY_NODE,
            bucket_next: bucket_head,
            shape_member_prev: EMPTY_NODE,
            shape_member_next: EMPTY_NODE,
        };
        let Some(node_idx) = self.alloc_resting_node(new_node) else {
            return;
        };
        if line_head != EMPTY_NODE {
            self.resting_arena[line_head as usize].line_prev = node_idx;
        }
        self.lines.resting_heads[line_idx] = node_idx;

        if bucket_head != EMPTY_NODE {
            self.resting_arena[bucket_head as usize].bucket_prev = node_idx;
        }
        self.resting_buckets[bucket_idx] = node_idx;
        self.resting_distinct_len = self.resting_distinct_len.saturating_add(1);

        if self.lines.shape_indexed[line_idx] {
            let sh = Self::shape_hash(&ord);
            if let Some(shape_idx) = self.get_or_insert_shape_node(line_idx, &ord, sh) {
                self.link_resting_node_into_shape(shape_idx, node_idx, 1, false);
            }
        }
    }

    #[inline]
    pub(super) fn unlink_shape_node(&mut self, shape_idx: u32) {
        let s_node = self.shape_arena[shape_idx as usize];
        let b_prev = s_node.bucket_prev;
        let b_next = s_node.bucket_next;
        if b_prev == EMPTY_NODE {
            let mask = self.shape_buckets.len() - 1;
            let bucket_idx = (s_node.shape_hash as usize) & mask;
            self.shape_buckets[bucket_idx] = b_next;
        } else {
            self.shape_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.shape_arena[b_next as usize].bucket_prev = b_prev;
        }
        self.shape_distinct_len = self.shape_distinct_len.saturating_sub(1);
        self.free_shape_node(shape_idx);
    }

    #[inline]
    pub(super) fn unlink_resting_node(&mut self, line_idx: usize, node_idx: u32) {
        let node = self.resting_arena[node_idx as usize];
        let l_prev = node.line_prev;
        let l_next = node.line_next;
        if l_prev == EMPTY_NODE {
            self.lines.resting_heads[line_idx] = l_next;
        } else {
            self.resting_arena[l_prev as usize].line_next = l_next;
        }
        if l_next != EMPTY_NODE {
            self.resting_arena[l_next as usize].line_prev = l_prev;
        }
        if self.lines.resting_heads[line_idx] == EMPTY_NODE {
            self.lines.shape_indexed[line_idx] = false;
        }

        let b_prev = node.bucket_prev;
        let b_next = node.bucket_next;
        if b_prev == EMPTY_NODE {
            let mask = self.resting_buckets.len() - 1;
            let bucket_idx = (node.entry_hash as usize) & mask;
            self.resting_buckets[bucket_idx] = b_next;
        } else {
            self.resting_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.resting_arena[b_next as usize].bucket_prev = b_prev;
        }

        let shape_idx = node.shape_node;
        if shape_idx != EMPTY_NODE {
            let sm_prev = node.shape_member_prev;
            let sm_next = node.shape_member_next;
            if sm_prev == EMPTY_NODE {
                self.shape_arena[shape_idx as usize].head_exact = sm_next;
            } else {
                self.resting_arena[sm_prev as usize].shape_member_next = sm_next;
            }
            if sm_next == EMPTY_NODE {
                self.shape_arena[shape_idx as usize].tail_exact = sm_prev;
            } else {
                self.resting_arena[sm_next as usize].shape_member_prev = sm_prev;
            }
            let s_node = &mut self.shape_arena[shape_idx as usize];
            s_node.total_mult = s_node.total_mult.saturating_sub(node.total_mult());
            if s_node.total_mult == 0 || s_node.head_exact == EMPTY_NODE {
                self.unlink_shape_node(shape_idx);
            }
        }

        self.resting_distinct_len = self.resting_distinct_len.saturating_sub(1);
        self.free_resting_node(node_idx);
    }

    #[inline]
    pub(super) fn decrement_resting_node(
        &mut self,
        line_idx: usize,
        node_idx: u32,
        matched_exact: bool,
    ) {
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];
        let (cur_mult, stale_mult, shape_idx) = {
            let node = &mut self.resting_arena[node_idx as usize];
            node.normalize(line_sync_epoch);
            if matched_exact {
                node.cur_mult = node.cur_mult.saturating_sub(1);
            } else {
                node.stale_mult = node.stale_mult.saturating_sub(1);
            }
            (node.cur_mult, node.stale_mult, node.shape_node)
        };
        if cur_mult == 0 && stale_mult == 0 {
            if shape_idx != EMPTY_NODE {
                let s_node = &mut self.shape_arena[shape_idx as usize];
                s_node.total_mult = s_node.total_mult.saturating_sub(1);
            }
            self.unlink_resting_node(line_idx, node_idx);
            return;
        }
        if shape_idx != EMPTY_NODE {
            let s_node = &mut self.shape_arena[shape_idx as usize];
            s_node.total_mult = s_node.total_mult.saturating_sub(1);
            if !matched_exact && stale_mult == 0 && cur_mult > 0 {
                self.move_shape_member_to_tail(shape_idx, node_idx);
            }
        }
    }

    #[inline]
    pub(super) fn free_line_resting_nodes(&mut self, line_idx: usize) {
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let next = self.resting_arena[cur as usize].line_next;
            self.unlink_resting_node(line_idx, cur);
            cur = next;
        }
        self.lines.resting_heads[line_idx] = EMPTY_NODE;
        self.lines.resting_marks_dirty[line_idx] = false;
        self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Clean;
        self.lines.shape_indexed[line_idx] = false;
        self.free_line_mark_heap(line_idx);
        self.lines.posless_top_pair[line_idx] = (0, 0);
        self.lines.posless_top_count[line_idx] = 0;
        self.lines.posless_total_orders[line_idx] = 0;
    }

    /// Rebuilds the incremental cache from current host positions and resting orders.
    pub fn rebuild(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        marks_epoch: u64,
    ) {
        if self.resting_distinct_len > 0 {
            let clear_r_fill = !self.resting_buckets.is_empty()
                && (self.resting_buckets.len() <= 1024
                    || self.resting_distinct_len.saturating_mul(4) >= self.resting_buckets.len());
            let clear_s_fill = self.shape_distinct_len > 0
                && !self.shape_buckets.is_empty()
                && (self.shape_buckets.len() <= 1024
                    || self.shape_distinct_len.saturating_mul(4) >= self.shape_buckets.len());
            if clear_r_fill {
                self.resting_buckets.fill(EMPTY_NODE);
            }
            if clear_s_fill {
                self.shape_buckets.fill(EMPTY_NODE);
            }
            if (!clear_r_fill && !self.resting_buckets.is_empty())
                || (self.shape_distinct_len > 0 && !clear_s_fill && !self.shape_buckets.is_empty())
            {
                let r_mask = self.resting_buckets.len().saturating_sub(1);
                let s_mask = self.shape_buckets.len().saturating_sub(1);
                let clear_s =
                    self.shape_distinct_len > 0 && !clear_s_fill && !self.shape_buckets.is_empty();
                for &line_idx_u32 in &self.lines.active_lines {
                    let line_idx = line_idx_u32 as usize;
                    let mut cur = self.lines.resting_heads[line_idx];
                    while cur != EMPTY_NODE {
                        let node = &self.resting_arena[cur as usize];
                        if !clear_r_fill && !self.resting_buckets.is_empty() {
                            self.resting_buckets[(node.entry_hash as usize) & r_mask] = EMPTY_NODE;
                        }
                        if clear_s {
                            let shape_idx = node.shape_node;
                            if shape_idx != EMPTY_NODE {
                                let shape = &self.shape_arena[shape_idx as usize];
                                self.shape_buckets[(shape.shape_hash as usize) & s_mask] =
                                    EMPTY_NODE;
                            }
                        }
                        cur = node.line_next;
                    }
                }
            }
        }
        if self.mark_pair_distinct_len > 0 {
            let clear_mp_fill = !self.mark_pair_buckets.is_empty()
                && (self.mark_pair_buckets.len() <= 1024
                    || self.mark_pair_distinct_len.saturating_mul(4)
                        >= self.mark_pair_buckets.len());
            if clear_mp_fill {
                self.mark_pair_buckets.fill(EMPTY_NODE);
            } else if !self.mark_pair_buckets.is_empty() {
                for &line_idx_u32 in &self.lines.active_lines {
                    let mut cur = self.lines.posless_heap_root[line_idx_u32 as usize];
                    while cur != EMPTY_NODE {
                        let left = self.mark_pair_arena[cur as usize].avl_left;
                        if left != EMPTY_NODE {
                            self.mark_pair_arena[cur as usize].avl_left = EMPTY_NODE;
                            cur = left;
                            continue;
                        }
                        let right = self.mark_pair_arena[cur as usize].avl_right;
                        if right != EMPTY_NODE {
                            self.mark_pair_arena[cur as usize].avl_right = EMPTY_NODE;
                            cur = right;
                            continue;
                        }
                        let node = self.mark_pair_arena[cur as usize];
                        if (node.bucket_prev & BUCKET_HEAD_TAG) != 0 {
                            debug_assert_ne!(node.bucket_prev, EMPTY_NODE);
                            self.mark_pair_buckets
                                [(node.bucket_prev & !BUCKET_HEAD_TAG) as usize] = EMPTY_NODE;
                        }
                        cur = node.avl_parent;
                    }
                }
            }
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
        }
        self.mark_pair_materialize_buf.clear();
        self.lines.clear();

        let target_arena = resting.len().max(self.reserved_resting_capacity);
        self.resting_arena.clear();
        let additional = target_arena.saturating_sub(self.resting_arena.len());
        if self.resting_arena.capacity() < target_arena {
            self.resting_arena.reserve(additional);
        }
        self.resting_free_head = EMPTY_NODE;
        self.resting_distinct_len = 0;

        self.shape_arena.clear();
        self.shape_free_head = EMPTY_NODE;
        self.shape_distinct_len = 0;
        if self.reserved_resting_capacity > 0 {
            let target_shape_arena = self.reserved_resting_capacity;
            let shape_additional = target_shape_arena.saturating_sub(self.shape_arena.len());
            if self.shape_arena.capacity() < target_shape_arena {
                self.shape_arena.reserve(shape_additional);
            }
            let target_shape_buckets = Self::bucket_capacity_for(target_shape_arena);
            if self.shape_buckets.len() < target_shape_buckets {
                self.shape_buckets.resize(target_shape_buckets, EMPTY_NODE);
            }
        }

        let target_buckets = Self::bucket_capacity_for(target_arena);
        if self.resting_buckets.len() < target_buckets {
            self.resting_buckets.resize(target_buckets, EMPTY_NODE);
        }
        self.marks_epoch = marks_epoch;
        self.built = true;
        self.stale_lines_count = 0;
        self.positions_snapshot_dirty = false;
        self.resting_snapshot_dirty = false;
        self.tracked_state_version = Some(marks_epoch);
        self.tracked_positions_len = positions.len();
        self.tracked_resting_len = resting.len();
        self.stats.builds = self.stats.builds.saturating_add(1);

        let mut pos_sum_hash = 0_u64;
        for pos in positions {
            let ph = Self::position_entry_hash(pos);
            pos_sum_hash = pos_sum_hash.wrapping_add(ph);
            let mut line = LineAggregate::from_position(pos, ph)
                .with_leverage(self.leverage(pos.instrument_id));
            if let Some(existing) = self.lines.get(pos.instrument_id) {
                line.pos_count = existing.pos_count.saturating_add(1);
            }
            self.lines.upsert(pos.instrument_id, line);
        }
        self.tracked_positions_hash = pos_sum_hash;

        let mut rest_sum_hash = 0_u64;
        let cash_quantum = self.tier_table.cash_quantum;
        for ord in resting {
            let rh = Self::resting_entry_hash(ord);
            rest_sum_hash = rest_sum_hash.wrapping_add(rh);
            let (line_idx, line, existed) =
                if let Some((idx, l)) = self.lines.get_idx_and_mut(ord.instrument_id) {
                    (idx, l, true)
                } else {
                    let leverage = self.leverage(ord.instrument_id);
                    let (idx, l) = self.lines.upsert_with_idx(
                        ord.instrument_id,
                        LineAggregate::from_resting(ord).with_leverage(leverage),
                    );
                    (idx, l, false)
                };
            line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
            line.apply_resting_order(cash_quantum, ord);
            let accum_bad = line.accum_bad;
            let is_posless = !accum_bad && line.is_positionless();
            let prev_pair = if existed {
                Some((line.mark_price_ticks, line.index_price_ticks))
            } else {
                None
            };
            if accum_bad {
                self.free_line_resting_nodes(line_idx);
            } else {
                let ord_pair = (ord.mark_price_ticks, ord.index_price_ticks);
                let top_pair = self.posless_add_order_lazy(line_idx, ord_pair, 1);
                if is_posless && existed && top_pair != prev_pair.unwrap_or(top_pair) {
                    let line_mut = &mut self.lines.slab[line_idx].line;
                    line_mut.mark_price_ticks = top_pair.0;
                    line_mut.index_price_ticks = top_pair.1;
                }
                self.insert_resting_node_with_hash(line_idx, *ord, rh);
            }
        }
        self.tracked_resting_hash = rest_sum_hash;

        self.recompute_totals();
    }

    /// Computes the signed cashflow in quantized cash units for a single order fill.
    ///
    /// Returns a negative cash delta for buys (rounded up) and a positive cash delta
    /// for sells (rounded down).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if any multiplier or quantum is zero, or
    /// [`RiskError::ArithmeticOverflow`] on checked integer overflow.
    #[doc(hidden)]
    #[inline]
    pub fn order_cash_signed_cq(
        cash_quantum: u128,
        side: Side,
        qty: u64,
        limit_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 || cash_quantum == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, contract_den, and cash_quantum must be positive",
            ));
        }
        let raw = u128::from(qty)
            .checked_mul(limit_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let ceil = matches!(side, Side::Buy);
        let q = quantize_fee_quanta(raw, contract_den, cash_quantum, ceil)?;
        Ok(match side {
            Side::Buy => -q,
            Side::Sell => q,
        })
    }

    /// Computes the signed mark-to-market value in quantized cash units for `lots`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if any multiplier or quantum is zero, or
    /// [`RiskError::ArithmeticOverflow`] on checked integer overflow.
    #[doc(hidden)]
    #[inline]
    pub fn signed_value_cq(
        cash_quantum: u128,
        lots: i128,
        mark_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> Result<i128, RiskError> {
        if lot_size == 0 || contract_num == 0 || contract_den == 0 || cash_quantum == 0 {
            return Err(RiskError::InvalidInput(
                "lot_size, contract_num, contract_den, and cash_quantum must be positive",
            ));
        }
        if lots == 0 || mark_ticks == 0 {
            return Ok(0);
        }
        let raw = lots
            .unsigned_abs()
            .checked_mul(mark_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let mag = quantize_fee_quanta(raw, contract_den, cash_quantum, false)?;
        Ok(if lots < 0 { -mag } else { mag })
    }

    #[inline]
    pub(super) fn line_abs_from(line: &LineAggregate) -> u128 {
        line.cash_buy_net
            .unsigned_abs()
            .saturating_add(line.cash_sell_net.unsigned_abs())
            .saturating_add(line.value_new.unsigned_abs())
            .saturating_add(line.value_old.unsigned_abs())
            .saturating_add(line.dv_quanta.unsigned_abs())
            .saturating_add(line.im_req.unsigned_abs())
            .saturating_add(line.mm_req.unsigned_abs())
    }

    pub(super) fn recompute_line_with(
        tier_table: &LinearTierTable,
        semantics: FillSubsetSemantics,
        fee_treatment: FeeTreatment,
        line: &mut LineAggregate,
    ) -> Result<(i128, i128, u128), RiskError> {
        if line.accum_bad || !line.terms_valid() {
            return Err(RiskError::InvalidInput("invalid or overflowed line state"));
        }

        let buys = i128::from(line.buys_lots);
        let sells = i128::from(line.sells_lots);
        let q = i128::from(line.q_lots);
        let lot_budget = q
            .unsigned_abs()
            .checked_add(buys.unsigned_abs())
            .and_then(|v| v.checked_add(sells.unsigned_abs()))
            .ok_or(RiskError::ArithmeticOverflow)?;
        if lot_budget > (i64::MAX as u128) {
            return Err(RiskError::ArithmeticOverflow);
        }

        let value_old = Self::signed_value_cq(
            tier_table.cash_quantum,
            q,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;
        let new_lots = q
            .checked_add(buys)
            .and_then(|v| v.checked_sub(sells))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let value_new = Self::signed_value_cq(
            tier_table.cash_quantum,
            new_lots,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
        )?;

        let (im0, mm0, im_b, im_s, im_req, mm_req, dv) = if line.kind == InstrumentKind::Spot {
            (0, 0, 0, 0, 0, 0, 0)
        } else {
            match semantics {
                FillSubsetSemantics::WorstCaseFillSubset => {
                    let q_plus_b = q.checked_add(buys).ok_or(RiskError::ArithmeticOverflow)?;
                    let q_minus_s = q.checked_sub(sells).ok_or(RiskError::ArithmeticOverflow)?;
                    let (im0, mm0) = tier_table.margin_for_lots_at(
                        line.leverage,
                        q,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let im_b = if buys == 0 {
                        im0
                    } else {
                        tier_table.im_for_lots_at(
                            line.leverage,
                            q_plus_b,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let im_s = if sells == 0 {
                        im0
                    } else {
                        tier_table.im_for_lots_at(
                            line.leverage,
                            q_minus_s,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let im = im0.max(im_b).max(im_s);
                    let dv = match fee_treatment {
                        FeeTreatment::RestingFeesIncluded => line.frag_loss_sum,
                        FeeTreatment::Adr0014 => line.raw_loss_pos_sum,
                    };
                    (im0, mm0, im_b, im_s, im, mm0, dv)
                }
                FillSubsetSemantics::AllOrdersFilled => {
                    let (im0, mm0) = tier_table.margin_for_lots_at(
                        line.leverage,
                        q,
                        line.mark_price_ticks,
                        line.lot_size,
                        line.contract_num,
                        line.contract_den,
                    )?;
                    let (im, mm) = if buys == 0 && sells == 0 {
                        (im0, mm0)
                    } else {
                        tier_table.margin_for_lots_at(
                            line.leverage,
                            new_lots,
                            line.mark_price_ticks,
                            line.lot_size,
                            line.contract_num,
                            line.contract_den,
                        )?
                    };
                    let dv = line
                        .cash_buy_net
                        .checked_add(line.cash_sell_net)
                        .and_then(|v| v.checked_add(value_new))
                        .and_then(|v| v.checked_sub(value_old))
                        .ok_or(RiskError::ArithmeticOverflow)?;
                    (im0, mm0, im, im, im, mm, dv)
                }
            }
        };

        let req = match semantics {
            FillSubsetSemantics::WorstCaseFillSubset => im_req
                .checked_add(dv)
                .ok_or(RiskError::ArithmeticOverflow)?,
            FillSubsetSemantics::AllOrdersFilled => im_req
                .checked_sub(dv)
                .ok_or(RiskError::ArithmeticOverflow)?,
        };

        line.value_old = value_old;
        line.value_new = value_new;
        line.dv_quanta = dv;
        line.im0 = im0;
        line.mm0 = mm0;
        line.im_b = im_b;
        line.im_s = im_s;
        line.im_req = im_req;
        line.mm_req = mm_req;
        line.req_line = req;
        line.line_abs = Self::line_abs_from(line);

        Ok((line.res_quanta, req, line.line_abs))
    }

    pub(super) fn recompute_totals(&mut self) {
        let mut total_res = 0_i128;
        let mut total_req = 0_i128;
        let mut abs_sum = 0_u128;
        let mut bad_count = 0_usize;
        let mut stale_count = 0_usize;

        let tier_table = &self.tier_table;
        let semantics = self.semantics;
        let fee_treatment = self.fee_treatment;

        for &line_idx_u32 in &self.lines.active_lines {
            let line = &mut self.lines.slab[line_idx_u32 as usize].line;
            if line.is_stale() {
                stale_count += 1;
            }
            match Self::recompute_line_with(tier_table, semantics, fee_treatment, line) {
                Ok((res, req, l_abs)) => {
                    if let (Some(next_res), Some(next_req)) =
                        (total_res.checked_add(res), total_req.checked_add(req))
                    {
                        line.bad_line = false;
                        total_res = next_res;
                        total_req = next_req;
                        abs_sum = abs_sum.saturating_add(l_abs);
                    } else {
                        line.bad_line = true;
                        bad_count += 1;
                    }
                }
                Err(_) => {
                    line.bad_line = true;
                    bad_count += 1;
                }
            }
        }
        self.total_res = total_res;
        self.total_req_lines = total_req;
        self.abs_sum = abs_sum;
        self.bad_count = bad_count;
        self.stale_lines_count = stale_count;
    }

    pub(super) fn recompute_abs_sum(&self) -> u128 {
        self.lines
            .values()
            .filter(|l| !l.bad_line)
            .fold(0_u128, |acc, l| acc.saturating_add(l.line_abs))
    }

    pub(super) fn commit_line_delta(
        &mut self,
        inst: InstrumentId,
        old: Option<&LineAggregate>,
        mut new_line: LineAggregate,
    ) -> Result<(), RiskError> {
        let (had_old, old_bad, old_stale, old_res, old_req, old_abs) = match old {
            Some(l) => (
                true,
                l.bad_line,
                l.is_stale(),
                l.res_quanta,
                l.req_line,
                l.line_abs,
            ),
            None => (false, false, false, 0, 0, 0),
        };
        let (new_bad, new_res, new_req, new_abs) = match Self::recompute_line_with(
            &self.tier_table,
            self.semantics,
            self.fee_treatment,
            &mut new_line,
        ) {
            Ok((res, req, l_abs)) => {
                new_line.bad_line = false;
                (false, res, req, l_abs)
            }
            Err(_) => {
                new_line.bad_line = true;
                (true, 0, 0, 0)
            }
        };

        let next_total_res = self
            .total_res
            .checked_sub(if old_bad { 0 } else { old_res })
            .and_then(|v| v.checked_add(if new_bad { 0 } else { new_res }))
            .ok_or(RiskError::ArithmeticOverflow)?;
        let next_total_req = self
            .total_req_lines
            .checked_sub(if old_bad { 0 } else { old_req })
            .and_then(|v| v.checked_add(if new_bad { 0 } else { new_req }))
            .ok_or(RiskError::ArithmeticOverflow)?;

        let old_bad_n = usize::from(had_old && old_bad);
        let new_bad_n = usize::from(new_bad);
        self.bad_count = self.bad_count - old_bad_n + new_bad_n;
        self.total_res = next_total_res;
        self.total_req_lines = next_total_req;

        let remove_line = !new_bad && new_line.is_empty_line();
        if remove_line {
            new_line.orders_stale = false;
            new_line.pos_mark_unknown = false;
            if let Some(idx) = self.lines.get_idx(inst) {
                self.free_line_resting_nodes(idx);
            }
            self.lines.remove(inst);
        } else {
            new_line.rev = old.map_or(0, |l| l.rev.wrapping_add(1));
            self.lines.upsert(inst, new_line);
        }

        let old_stale_n = usize::from(had_old && old_stale);
        let new_stale_n = usize::from(!remove_line && new_line.is_stale());
        self.stale_lines_count = self.stale_lines_count - old_stale_n + new_stale_n;

        if self.abs_sum == u128::MAX && old_abs > 0 {
            self.abs_sum = self.recompute_abs_sum();
        } else {
            self.abs_sum = self
                .abs_sum
                .saturating_sub(if old_bad { 0 } else { old_abs })
                .saturating_add(if new_bad { 0 } else { new_abs });
        }
        Ok(())
    }

    /// Incrementally applies a newly committed resting order to its single instrument line,
    /// adjusting `total_res`, `total_req_lines`, `abs_sum`, and `bad_count` by delta.
    ///
    /// On a clean position-less line (`pos_count == 0 && q_lots == 0`, `!orders_stale`,
    /// `!resting_marks_dirty`), updates `(mark_price_ticks, index_price_ticks)` to the
    /// lexicographic maximum across live resting orders (or directly from `ord` if no resting
    /// lots remain). On a dirty synced position-less line (`pos_count == 0`,
    /// `resting_marks_dirty == true`), off-mark orders are rejected with [`RiskError::InvalidInput`].
    ///
    /// On a uniform/clean line (`top_count == total`, both position-less and positioned), adding a
    /// distinct `(mark, index)` pair promotes that line's mark tracker in `O(1)` to a 2-node
    /// intrusive `64 B` balanced AVL tree over `mark_pair_arena`, allocating **2 `MarkPairNode`s**
    /// counted toward `reserved_mark_pair_capacity` summed across all lines (`0` heap allocations
    /// when `max_distinct_mark_pairs >= 2 * lines_with_off_mark_quotes`, e.g. `1_024` for up to `512`
    /// lines or `>= 1_200` for `600` lines; allocates if live pairs across all lines exceed
    /// `reserved_mark_pair_capacity`), with subsequent inserts/removals running in worst-case
    /// `O(log D)` and position closes staying `O(1)`. Note that the `O(log D)` intrusive `64 B` AVL
    /// constant factor (`Z5P` / `M3`) applies to positioned lines carrying multiple distinct
    /// `(mark, index)` pairs just as it does to position-less lines, trading a modest mean constant
    /// factor for worst-case `O(log D)` bounds and `O(1)` position closes. On a mixed-mark rebuilt
    /// line (`0 < top_count < total`), lazy top-mark tracking remains `O(1)` until the unique top is
    /// removed.
    ///
    /// Preserves [`Self::evaluate_candidate_versioned`]'s tracked state version; call
    /// [`Self::ack_state_version`] if the host bumped its snapshot version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark or an
    /// off-mark order on a dirty synced position-less line, or [`RiskError::ArithmeticOverflow`]
    /// if `i128` accumulation overflows.
    pub fn apply_order(&mut self, ord: &RestingOrderExposure) -> Result<(), RiskError> {
        if ord.qty_lots == 0
            || ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "apply_order requires positive qty_lots, multipliers, tick_size, and non-option mark",
            ));
        }

        let rh = Self::resting_entry_hash(ord);
        let existing_idx = self.lines.get_idx(ord.instrument_id);
        let existing = existing_idx.map(|idx| *self.lines.get_by_idx(idx));
        if let Some(line_idx) = existing_idx
            && let Some(ex) = existing
            && ex.pos_count == 0
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
            && (ord.mark_price_ticks, ord.index_price_ticks) != (mark, index)
        {
            return Err(RiskError::InvalidInput(
                "cannot apply off-mark resting order to a synced position-less line",
            ));
        }

        let mut line = existing.unwrap_or_else(|| {
            LineAggregate::from_resting(ord).with_leverage(self.leverage(ord.instrument_id))
        });
        if let Some(line_idx) = existing_idx
            && let Some(ex) = existing
            && ex.is_positionless()
            && !ex.orders_stale
            && !self.lines.resting_marks_dirty[line_idx]
            && ((ex.buys_lots == 0 && ex.sells_lots == 0)
                || (ord.mark_price_ticks, ord.index_price_ticks)
                    > (line.mark_price_ticks, line.index_price_ticks))
        {
            line.mark_price_ticks = ord.mark_price_ticks;
            line.index_price_ticks = ord.index_price_ticks;
        }
        line.apply_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
        self.commit_line_delta(ord.instrument_id, existing.as_ref(), line)?;
        if let Some(line_idx) = self.lines.get_idx(ord.instrument_id) {
            let _ =
                self.posless_add_order(line_idx, (ord.mark_price_ticks, ord.index_price_ticks), 1);
            self.insert_resting_node_with_hash(line_idx, *ord, rh);
        }
        self.built = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_add(1);
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_add(rh);
        Ok(())
    }

    #[inline(never)]
    pub(super) fn remove_order_commit_line_delta(
        &mut self,
        line_idx: usize,
        ord: &RestingOrderExposure,
        rh: u64,
    ) -> Result<(), RiskError> {
        let old_line = *self.lines.get_by_idx(line_idx);
        let mut line = old_line;
        line.remove_resting_order_checked(self.tier_table.cash_quantum, ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_sub(rh);
        self.commit_line_delta(ord.instrument_id, Some(&old_line), line)
    }

    #[inline(never)]
    pub(super) fn remove_order_clear_empty_line(&mut self, cur_line_idx: usize) {
        self.lines.resting_marks_dirty[cur_line_idx] = false;
        self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
        self.lines.shape_indexed[cur_line_idx] = false;
        self.free_line_mark_heap(cur_line_idx);
        self.lines.posless_top_pair[cur_line_idx] = (0, 0);
        self.lines.posless_top_count[cur_line_idx] = 0;
        self.lines.posless_total_orders[cur_line_idx] = 0;
    }

    #[inline(never)]
    pub(super) fn remove_order_sync_next_top(
        &mut self,
        inst: InstrumentId,
        cur_line_idx: usize,
        next_mark: u128,
        next_index: u128,
    ) -> Result<(), RiskError> {
        let l = *self.lines.get_by_idx(cur_line_idx);
        if l.is_positionless()
            && !l.is_stale()
            && !self.lines.resting_marks_dirty[cur_line_idx]
            && (next_mark, next_index) != (l.mark_price_ticks, l.index_price_ticks)
        {
            let mut updated = l;
            updated.mark_price_ticks = next_mark;
            updated.index_price_ticks = next_index;
            self.commit_line_delta(inst, Some(&l), updated)?;
        }
        Ok(())
    }

    /// Incrementally removes a resting order (cancel or release) from its single instrument line,
    /// adjusting cache totals by delta.
    ///
    /// Note on dirty-line shape-fallback and mixed-mark heap complexity:
    /// - The first shape-fallback removal/fill on a dirty line (`resting_marks_dirty`) after a
    ///   `rebuild` lazily builds that line's shape chains in a one-off `O(R_line)` scan (`0` heap
    ///   allocations when [`Self::reserve_resting_capacity`] is sized; allocates on unreserved
    ///   caches), while all subsequent removals/fills on that line run in `O(1)`.
    /// - On a clean/uniform line, removing an order runs in `O(1)` (or worst-case `O(log D)` when an
    ///   intrusive `64 B` balanced AVL tree is active, collapsing back to `O(1)` when down to 1
    ///   pair; the `O(log D)` intrusive `64 B` AVL constant factor applies to positioned lines
    ///   carrying multiple distinct `(mark, index)` pairs just as it does to position-less lines,
    ///   trading a modest mean constant factor for worst-case `O(log D)` bounds and `O(1)` position
    ///   closes). On a mixed-mark line built by [`Self::rebuild`] (`0 < top_count < total`), removing
    ///   the unique top-mark order on a positioned (`pos_count > 0 || q_lots != 0`) line defers
    ///   materialization in `O(1)` (`top_count = 0`) until [`Self::remove_position`] / transition to
    ///   position-less; removing it on a position-less line runs a one-off iterative bottom-up
    ///   balanced AVL build in `materialize_line_mark_heap` (`O(R_line + D)` monotonic, pairwise-disjoint
    ///   `2..=65`-way streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for
    ///   `5..=65` runs applies a small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort
    ///   check and monitors sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with
    ///   `d`/sparsity-aware `log2` thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on
    ///   abort performs an early abort (`<= 12.5%` emitted -> full sample sort + AVL link) or
    ///   suffix-preserving late abort (`> 12.5%` emitted -> preserves the emitted AVL prefix while
    ///   compacting/sample-sorting and streaming only the unconsumed suffix) — or worst-case
    ///   `O(R_line + D log D)` via dense-mark shift-bucket fast path and per-cache salted SplitMix64
    ///   smooth padded Eytzinger (`2..=256`) sample sort with top-8-bit MSD shift-bucket
    ///   skew fallback + introsort depth guard + 16-lane intrusive gather + L2-local `16 B` `(u64, u32)`
    ///   LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)` using exact unshifted `u64` keys +
    ///   in-register tie-breaking for `<= 64`-bit spans (and `<= 512` L1 cache / shifted `u64` radix
    ///   for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with recursive radix tie-breaking
    ///   for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`, reserved when
    ///   capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key` over `leaf_u64`
    ///   when only `leaf_u64` is reserved for `<= 8,192` pairs, with `<= 16 KiB`
    ///   caller stack in release builds and `<= 32 KiB` in debug builds) at
    ///   most once per line per rebuild (`0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::reserve_resting_capacity_with_mark_pairs`] is
    ///   sized; allocates lazily on unreserved caches — `0 B` `materialize_scratch` for `D <= 64`,
    ///   `O(D)` leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket materialize
    ///   runs — where `1M` distinct-mark first materialization measures `~37.7 ms` reserved monotonic /
    ///   `~51.3–54.9 ms` reserved scrambled, sparse `random_wide`, and outlier; `100k`: `~4.44 ms`
    ///   unreserved vs `~1.51 ms` reserved monotonic / `~2.36 ms` reserved scrambled — preallocate
    ///   whenever first-top-cancel tail latency matters), with subsequent arbitrary and top-mark
    ///   removals in worst-case `O(log D)`.
    ///
    /// Preserves [`Self::evaluate_candidate_versioned`]'s tracked state version; call
    /// [`Self::ack_state_version`] if the host bumped its snapshot version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if the instrument line or target order is absent/invalid,
    /// or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn remove_order(&mut self, ord: &RestingOrderExposure) -> Result<(), RiskError> {
        if ord.qty_lots == 0
            || ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "remove_order requires positive qty_lots, multipliers, tick_size, and non-option mark",
            ));
        }
        let Some(line_idx) = self.lines.get_idx(ord.instrument_id) else {
            return Err(RiskError::InvalidInput(
                "remove_order target instrument not present in cache",
            ));
        };
        let rh = Self::resting_entry_hash(ord);
        let Some((node_idx, matched_exact)) = self.find_resting_node_with_hash(line_idx, ord, rh)
        else {
            return Err(RiskError::InvalidInput(
                "remove_order target order not present in cache",
            ));
        };
        let eff_pair = if !matched_exact
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
        {
            (mark, index)
        } else {
            (ord.mark_price_ticks, ord.index_price_ticks)
        };
        self.remove_order_commit_line_delta(line_idx, ord, rh)?;
        if let Some(cur_line_idx) = self.lines.get_idx(ord.instrument_id) {
            self.decrement_resting_node(cur_line_idx, node_idx, matched_exact);
            let (is_empty, is_posless) = {
                let l = self.lines.get_by_idx(cur_line_idx);
                (l.buys_lots == 0 && l.sells_lots == 0, l.is_positionless())
            };
            if is_empty {
                self.remove_order_clear_empty_line(cur_line_idx);
            } else {
                let next_top = self.posless_remove_order(cur_line_idx, eff_pair, !is_posless);
                if is_posless && let Some((next_mark, next_index)) = next_top {
                    self.remove_order_sync_next_top(
                        ord.instrument_id,
                        cur_line_idx,
                        next_mark,
                        next_index,
                    )?;
                }
            }
        }
        self.built = true;
        self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_sub(rh);
        Ok(())
    }

    /// Incrementally applies an execution fill of `filled_lots` against `old_ord`, replacing any
    /// remaining resting order with `new_ord` (`None` on full fill) and updating position `q_lots`.
    ///
    /// Hosts must call [`Self::on_position_entry`] after an opening fill on a position-less
    /// non-[`InstrumentKind::Spot`] line (`pos_count == 0`, `q_lots: 0 -> != 0`) to supply the
    /// host `PositionEntry` mark/basis: while `pos_count == 0 && q_lots != 0`, the line is flagged
    /// `pos_mark_unknown` (counted in `stale_lines_count`), so [`Self::evaluate_cached`] fails
    /// closed with [`RejectReason::InvalidState`] and [`Self::evaluate_candidate_versioned`]
    /// rebuilds automatically until [`Self::on_position_entry`] (or a closing fill returning
    /// `q_lots` to `0`) clears it.
    ///
    /// Note on dirty-line shape-fallback and mixed-mark heap complexity:
    /// - The first shape-fallback lookup on a dirty line (`resting_marks_dirty`) after a `rebuild`
    ///   lazily builds that line's shape chains in a one-off `O(R_line)` scan (`0` heap allocations
    ///   when [`Self::reserve_resting_capacity`] is sized; allocates on unreserved caches), while all
    ///   subsequent fills/removals on that line run in `O(1)`.
    /// - Adding/promoting a distinct mark on a uniform/clean line (both position-less and
    ///   positioned, `top_count == total`) runs in `O(1)` via 2-node AVL promotion (allocating
    ///   **2 `MarkPairNode`s** counted toward `reserved_mark_pair_capacity` summed across all
    ///   lines, allocating if live pairs across all lines exceed `reserved_mark_pair_capacity`). On
    ///   a mixed-mark line built by [`Self::rebuild`] (`0 < top_count < total`, or a deferred
    ///   `pos_count == 0` line whose fill closes `q_lots` back to `0`), filling/replacing the
    ///   unique top-mark order with a lower mark or `None` on a position-less line runs a one-off
    ///   iterative bottom-up balanced AVL build in `materialize_line_mark_heap` (`O(R_line + D)`
    ///   monotonic, pairwise-disjoint block concatenation, or budgeted `2..=65`-way streaming run-merge
    ///   directly into balanced AVL — unbudgeted for `<= 4` runs; for `5..=65` runs applies a
    ///   small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort check and monitors sift swaps
    ///   per `d`-adaptive window (`128`/`256`/`1,024` keys with `d`/sparsity-aware `log2` thresholds,
    ///   `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on abort performs an early abort (`<= 12.5%`
    ///   emitted -> full sample sort + AVL link) or suffix-preserving late abort (`> 12.5%` emitted ->
    ///   preserves the emitted AVL prefix while compacting/sample-sorting and streaming only the
    ///   unconsumed suffix) — or worst-case `O(R_line + D log D)` via dense-mark shift-bucket fast path
    ///   and per-cache salted SplitMix64 smooth padded Eytzinger (`2..=256`) sample
    ///   sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard + 16-lane intrusive
    ///   gather + L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs) on `(mark, index)`
    ///   using exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit spans (and `<= 512`
    ///   L1 cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit shifted keys with
    ///   recursive radix tie-breaking for `> 64`-bit spans when full scratch (`leaf_u64_tmp` + `radix_hist`,
    ///   reserved when capacity `> 8,192` pairs) is available, falling back to `sort_unstable_by_key`
    ///   over `leaf_u64` when only `leaf_u64` is reserved for `<= 8,192` pairs,
    ///   `<= 16 KiB` caller stack in release builds and `<= 32 KiB` in debug builds) at most once per line per rebuild (`0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::try_reserve_resting_capacity`] /
    ///   [`Self::reserve_resting_capacity_with_mark_pairs`] /
    ///   [`Self::try_reserve_resting_capacity_with_mark_pairs`] is sized for all live pairs summed
    ///   across lines; allocates lazily on unreserved caches — `0 B` `materialize_scratch` for
    ///   `D <= 64`, `O(D)` leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket
    ///   materialize runs — `1M` first materialization measures `~72.8 ms` unreserved vs `~37.7 ms`
    ///   reserved monotonic / `~51.3–54.9 ms` reserved scrambled, sparse `random_wide`, and outlier;
    ///   `100k`: `~4.44 ms` unreserved vs `~1.51 ms` reserved monotonic / `~2.36 ms` reserved
    ///   scrambled — or if live pairs exceed `reserved_mark_pair_capacity`; deferred in `O(1)` on
    ///   positioned lines until transitioning to position-less), with subsequent top operations in
    ///   worst-case `O(log D)`.
    ///
    /// Updates tracked position and resting hashes incrementally (when `pos_count == 1`) and
    /// preserves [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError`] on invalid fill sizes, an off-mark replacement order on a dirty
    /// synced position-less line, or arithmetic overflow.
    pub fn on_fill(
        &mut self,
        old_ord: &RestingOrderExposure,
        new_ord: Option<&RestingOrderExposure>,
        filled_lots: u64,
    ) -> Result<(), RiskError> {
        if filled_lots == 0 {
            return Ok(());
        }
        if filled_lots > old_ord.qty_lots {
            return Err(RiskError::InvalidInput(
                "filled_lots exceeds order qty_lots",
            ));
        }
        if old_ord.lot_size == 0
            || old_ord.contract_num == 0
            || old_ord.contract_den == 0
            || old_ord.tick_size == 0
            || (old_ord.kind != InstrumentKind::Option && old_ord.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput("invalid order multipliers or mark"));
        }
        if let Some(next_ord) = new_ord {
            if next_ord.instrument_id != old_ord.instrument_id || next_ord.side != old_ord.side {
                return Err(RiskError::InvalidInput(
                    "replacement order must match instrument_id and side",
                ));
            }
            if next_ord.lot_size == 0
                || next_ord.contract_num == 0
                || next_ord.contract_den == 0
                || next_ord.tick_size == 0
                || (next_ord.kind != InstrumentKind::Option && next_ord.mark_price_ticks == 0)
            {
                return Err(RiskError::InvalidInput(
                    "invalid replacement order multipliers or mark",
                ));
            }
        }

        let Some(line_idx) = self.lines.get_idx(old_ord.instrument_id) else {
            return Err(RiskError::InvalidInput(
                "on_fill target instrument not present in cache",
            ));
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if let Some(next_ord) = new_ord
            && old_line.pos_count == 0
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
            && (next_ord.mark_price_ticks, next_ord.index_price_ticks) != (mark, index)
        {
            return Err(RiskError::InvalidInput(
                "cannot apply off-mark resting order to a synced position-less line",
            ));
        }
        let old_rh = Self::resting_entry_hash(old_ord);
        let Some((old_node_idx, matched_exact)) =
            self.find_resting_node_with_hash(line_idx, old_ord, old_rh)
        else {
            return Err(RiskError::InvalidInput(
                "on_fill target order not present in cache",
            ));
        };
        let old_eff_pair = if !matched_exact
            && self.lines.resting_marks_dirty[line_idx]
            && let LineSyncedMark::Known { mark, index } = self.lines.resting_synced_mark[line_idx]
        {
            (mark, index)
        } else {
            (old_ord.mark_price_ticks, old_ord.index_price_ticks)
        };
        let new_rh = new_ord.map(Self::resting_entry_hash);
        let mut line = old_line;

        line.remove_resting_order_checked(self.tier_table.cash_quantum, old_ord)?;
        line.rest_entry_hash = line.rest_entry_hash.wrapping_sub(old_rh);
        let emptied_before_replace = line.buys_lots == 0 && line.sells_lots == 0;
        if let Some(next_ord) = new_ord {
            line.apply_resting_order_checked(self.tier_table.cash_quantum, next_ord)?;
            if let Some(rh) = new_rh {
                line.rest_entry_hash = line.rest_entry_hash.wrapping_add(rh);
            }
        }

        let fill_signed = match old_ord.side {
            Side::Buy => i64::try_from(filled_lots).map_err(|_| RiskError::ArithmeticOverflow)?,
            Side::Sell => {
                let pos = i64::try_from(filled_lots).map_err(|_| RiskError::ArithmeticOverflow)?;
                pos.checked_neg().ok_or(RiskError::ArithmeticOverflow)?
            }
        };
        if line.kind != InstrumentKind::Spot {
            line.q_lots = line
                .q_lots
                .checked_add(fill_signed)
                .ok_or(RiskError::ArithmeticOverflow)?;
        }
        if line.pos_count == 0 {
            line.pos_mark_unknown = line.q_lots != 0;
        }
        line.reducing_buys = if line.q_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if line.q_lots > 0 { line.sells_lots } else { 0 };

        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };

        self.commit_line_delta(old_ord.instrument_id, Some(&old_line), line)?;
        if let Some(cur_line_idx) = self.lines.get_idx(old_ord.instrument_id) {
            self.decrement_resting_node(cur_line_idx, old_node_idx, matched_exact);
            let l = *self.lines.get_by_idx(cur_line_idx);
            if l.buys_lots == 0 && l.sells_lots == 0 {
                self.lines.resting_marks_dirty[cur_line_idx] = false;
                self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
                self.lines.shape_indexed[cur_line_idx] = false;
                self.free_line_mark_heap(cur_line_idx);
                self.lines.posless_top_pair[cur_line_idx] = (0, 0);
                self.lines.posless_top_count[cur_line_idx] = 0;
                self.lines.posless_total_orders[cur_line_idx] = 0;
            } else {
                if emptied_before_replace && let Some(next_ord) = new_ord {
                    self.lines.resting_marks_dirty[cur_line_idx] = false;
                    self.lines.resting_synced_mark[cur_line_idx] = LineSyncedMark::Clean;
                    self.lines.shape_indexed[cur_line_idx] = false;
                    self.free_line_mark_heap(cur_line_idx);
                    self.lines.posless_top_pair[cur_line_idx] =
                        (next_ord.mark_price_ticks, next_ord.index_price_ticks);
                    self.lines.posless_top_count[cur_line_idx] = 1;
                    self.lines.posless_total_orders[cur_line_idx] = 1;
                } else {
                    let defer_materialize = !l.is_positionless();
                    let new_ord_pair = new_ord.map(|n| (n.mark_price_ticks, n.index_price_ticks));
                    if new_ord_pair != Some(old_eff_pair) {
                        if self.lines.posless_heap_root[cur_line_idx] == EMPTY_NODE
                            && self.lines.posless_top_count[cur_line_idx] == 0
                            && self.lines.posless_total_orders[cur_line_idx] > 0
                        {
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                        } else if self.lines.posless_heap_root[cur_line_idx] == EMPTY_NODE
                            && new_ord_pair
                                .is_some_and(|np| np >= self.lines.posless_top_pair[cur_line_idx])
                        {
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                        } else {
                            let _ = self.posless_remove_order(
                                cur_line_idx,
                                old_eff_pair,
                                defer_materialize,
                            );
                            if let Some(np) = new_ord_pair {
                                let _ = self.posless_add_order(cur_line_idx, np, 1);
                            }
                        }
                    }
                }
                if let Some(next_ord) = new_ord {
                    let rh = new_rh.unwrap_or_else(|| Self::resting_entry_hash(next_ord));
                    self.insert_resting_node_with_hash(cur_line_idx, *next_ord, rh);
                }
                if l.is_positionless() {
                    let mut updated = l;
                    let bump_epoch = self
                        .apply_positionless_transition_mark_or_stale(&mut updated, cur_line_idx);
                    if updated != l {
                        self.commit_line_delta(old_ord.instrument_id, Some(&l), updated)?;
                    }
                    if bump_epoch {
                        self.marks_epoch = self.marks_epoch.wrapping_add(1);
                    }
                }
            }
        }
        self.built = true;
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if (old_line.pos_count == 0 && old_line.kind != InstrumentKind::Spot)
            || old_line.pos_count > 1
        {
            self.positions_snapshot_dirty = true;
        }
        self.tracked_resting_hash = self.tracked_resting_hash.wrapping_sub(old_rh);
        if let Some(rh) = new_rh {
            self.tracked_resting_hash = self.tracked_resting_hash.wrapping_add(rh);
        } else {
            self.tracked_resting_len = self.tracked_resting_len.saturating_sub(1);
        }
        Ok(())
    }

    /// Incrementally updates signed `position_lots` for an instrument already present in the cache.
    ///
    /// Setting `position_lots = 0` keeps the `PositionEntry` in the cache (`pos_count` unchanged,
    /// retaining the position mark) for hosts that keep zero-lot entries in their `positions`
    /// slice. Hosts that drop zero-lot entries from their slice must call
    /// [`Self::remove_position`] instead.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `instrument` is absent and `position_lots != 0`, or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_position(
        &mut self,
        instrument: InstrumentId,
        position_lots: i64,
    ) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            if position_lots == 0 {
                return Ok(());
            }
            return Err(RiskError::InvalidInput(
                "unknown instrument in on_position; use on_position_entry or rebuild",
            ));
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        let mut line = old_line;
        line.q_lots = position_lots;
        line.reducing_buys = if position_lots < 0 { line.buys_lots } else { 0 };
        line.reducing_sells = if position_lots > 0 {
            line.sells_lots
        } else {
            0
        };
        let mut bump_epoch = false;
        if old_line.pos_count == 0 {
            if position_lots == 0 {
                line.pos_mark_unknown = false;
                if line.buys_lots > 0 || line.sells_lots > 0 {
                    bump_epoch =
                        self.apply_positionless_transition_mark_or_stale(&mut line, line_idx);
                }
            } else {
                line.pos_mark_unknown = true;
            }
        }
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };

        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if bump_epoch {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if (old_line.pos_count == 0 && position_lots != 0) || old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally upserts a [`PositionEntry`] into the cache, adjusting totals by delta.
    ///
    /// Setting `pos.position_lots = 0` keeps the `PositionEntry` in the cache (`pos_count = 1`,
    /// retaining the position mark) for hosts that keep zero-lot entries in their `positions`
    /// slice. Hosts that drop zero-lot entries from their slice must call
    /// [`Self::remove_position`] when closing a position.
    ///
    /// Mark/index refreshes on lines with resting orders must go through
    /// [`Self::on_mark_with_losses`]: if resting orders exist on `pos.instrument_id` and `pos`
    /// changes `(mark_price_ticks, index_price_ticks)`, the line is marked `orders_stale = true`
    /// (failing closed until refreshed via [`Self::on_mark_with_losses`] or re-applying orders)
    /// and [`Self::marks_epoch`] is incremented without altering the resting synced mark.
    ///
    /// Updates `tracked_positions_hash` incrementally (when `pos_count <= 1`) and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] on zero multipliers/tick size/non-option mark, on
    /// mutating contract terms (`kind`, `lot_size`, `contract_num`, `contract_den`, `tick_size`)
    /// while resting orders exist, or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_position_entry(&mut self, pos: &PositionEntry) -> Result<(), RiskError> {
        if pos.lot_size == 0
            || pos.contract_num == 0
            || pos.contract_den == 0
            || pos.tick_size == 0
            || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
        {
            return Err(RiskError::InvalidInput(
                "on_position_entry requires positive multipliers, tick_size, and non-option mark",
            ));
        }
        let ph = Self::position_entry_hash(pos);
        let existing = self.lines.get(pos.instrument_id).copied();
        let has_resting = existing.is_some_and(|l| l.buys_lots > 0 || l.sells_lots > 0);
        let mark_changed = existing.is_some_and(|old_line| {
            pos.mark_price_ticks != old_line.mark_price_ticks
                || pos.index_price_ticks != old_line.index_price_ticks
        });
        if let Some(old_line) = existing
            && has_resting
            && (pos.kind != old_line.kind
                || pos.lot_size != old_line.lot_size
                || pos.contract_num != old_line.contract_num
                || pos.contract_den != old_line.contract_den
                || pos.tick_size != old_line.tick_size)
        {
            return Err(RiskError::InvalidInput(
                "on_position_entry cannot mutate contract terms while resting orders exist",
            ));
        }
        let old_pos_count = existing.map_or(0, |l| l.pos_count);
        let old_ph = existing.map_or(0, |l| l.pos_entry_hash);
        let mut line = existing.unwrap_or_else(|| {
            LineAggregate::from_position(pos, ph).with_leverage(self.leverage(pos.instrument_id))
        });
        line.kind = pos.kind;
        line.q_lots = pos.position_lots;
        line.basis_quanta = pos.basis_quanta;
        line.mark_price_ticks = pos.mark_price_ticks;
        line.index_price_ticks = pos.index_price_ticks;
        line.lot_size = pos.lot_size;
        line.contract_num = pos.contract_num;
        line.contract_den = pos.contract_den;
        line.tick_size = pos.tick_size;
        line.pos_entry_hash = ph;
        line.pos_count = 1;
        line.pos_mark_unknown = false;
        if has_resting && mark_changed {
            line.orders_stale = true;
        }
        line.reducing_buys = if pos.position_lots < 0 {
            line.buys_lots
        } else {
            0
        };
        line.reducing_sells = if pos.position_lots > 0 {
            line.sells_lots
        } else {
            0
        };

        self.commit_line_delta(pos.instrument_id, existing.as_ref(), line)?;
        if has_resting && mark_changed {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        if old_pos_count == 1 {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_ph)
                .wrapping_add(ph);
        } else if old_pos_count == 0 {
            self.tracked_positions_len = self.tracked_positions_len.saturating_add(1);
            self.tracked_positions_hash = self.tracked_positions_hash.wrapping_add(ph);
        } else {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally removes a [`PositionEntry`] for `instrument` when a host drops closed or
    /// zero-lot position entries from its `positions` slice.
    ///
    /// - If `instrument` is absent or has `pos_count == 0`, returns `Ok(())`.
    /// - If `pos_count == 1` and no resting orders remain, removes the instrument line.
    /// - If `pos_count == 1` and resting orders remain, transitions the line to position-less
    ///   (`pos_count = 0, q_lots = 0`), resolves position-less mark tracking from the live
    ///   resting orders (running the one-off iterative `materialize_line_mark_heap` balanced AVL
    ///   build — `O(R_line + D)` monotonic, pairwise-disjoint block concatenation, or budgeted `2..=65`-way
    ///   streaming run-merge directly into balanced AVL — unbudgeted for `<= 4` runs; for `5..=65` runs
    ///   applies a small-`d` (`<= 8,192`) `O(k log k)` pre-merge run-overlap early-abort check and monitors
    ///   sift swaps per `d`-adaptive window (`128`/`256`/`1,024` keys with `d`/sparsity-aware `log2`
    ///   thresholds, `max_rem_run` tail preservation, and `short_total <= 512` drain exemption) and on abort performs an early
    ///   abort (`<= 12.5%` emitted -> full sample sort + AVL link) or suffix-preserving late abort
    ///   (`> 12.5%` emitted -> preserves the emitted AVL prefix while compacting/sample-sorting and
    ///   streaming only the unconsumed suffix) — or worst-case `O(R_line + D log D)` via dense-mark
    ///   shift-bucket fast path and per-cache salted SplitMix64 smooth padded Eytzinger (`2..=256`)
    ///   sample sort with top-8-bit MSD shift-bucket skew fallback + introsort depth guard +
    ///   16-lane intrusive gather + L2-local `16 B` `(u64, u32)` LSB-radix leaf sort (`<= 8,192` pairs)
    ///   on `(mark, index)` using exact unshifted `u64` keys + in-register tie-breaking for `<= 64`-bit
    ///   spans (and `<= 512` L1 cache / shifted `u64` radix for `<= 64`-bit `prev_shift`), or top-40-bit
    ///   shifted keys with recursive radix tie-breaking for `> 64`-bit spans when full scratch
    ///   (`leaf_u64_tmp` + `radix_hist`, reserved when capacity `> 8,192` pairs) is
    ///   available, falling back to `sort_unstable_by_key` over `leaf_u64` when only `leaf_u64` is
    ///   reserved for `<= 8,192` pairs, `<= 16 KiB` caller stack in release builds and
    ///   `<= 32 KiB` in debug builds — only if top-mark tracking was deferred
    ///   on a mixed-mark positioned line; `0` heap allocations when
    ///   [`Self::reserve_resting_capacity`] / [`Self::reserve_resting_capacity_with_mark_pairs`] is
    ///   sized, whereas unreserved `materialize_scratch` sizes lazily (`0 B` for `D <= 64`, `O(D)`
    ///   leaf-only (`16 B/pair` + `3,120 B` `kway_heap`) up to `8,192`, `380,976 B` only when multi-bucket materialize runs) and
    ///   `1M` first materialization
    ///   measures `~72.8 ms` vs `~37.7 ms` reserved monotonic / `~51.3–54.9 ms` reserved scrambled,
    ///   sparse `random_wide`, and outlier;
    ///   the `O(log D)` intrusive `64 B` AVL constant factor applies to positioned lines carrying
    ///   multiple distinct `(mark, index)` pairs just as it does to position-less lines, trading a
    ///   modest mean constant factor for worst-case `O(log D)` bounds and `O(1)` position closes),
    ///   and (when
    ///   `!orders_stale && !resting_marks_dirty`) updates the line mark to the lexicographic
    ///   maximum across those live resting orders, or marks `orders_stale = true` if a dirty line
    ///   holds mixed or off-mark resting orders.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] if `pos_count > 1` (multiple [`PositionEntry`] rows
    /// share `instrument`; caller must `rebuild`), or [`RiskError::ArithmeticOverflow`] on `i128`
    /// overflow.
    pub fn remove_position(&mut self, instrument: InstrumentId) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            return Ok(());
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if old_line.pos_count == 0 {
            return Ok(());
        }
        if old_line.pos_count > 1 {
            return Err(RiskError::InvalidInput(
                "cannot remove_position incrementally when multiple PositionEntry rows share an instrument; use rebuild",
            ));
        }

        let mut line = old_line;
        let has_resting = old_line.buys_lots > 0 || old_line.sells_lots > 0;
        line.pos_count = 0;
        line.q_lots = 0;
        line.basis_quanta = 0;
        line.pos_entry_hash = 0;
        line.reducing_buys = 0;
        line.reducing_sells = 0;
        line.pos_mark_unknown = false;
        let bump_epoch = if has_resting {
            self.apply_positionless_transition_mark_or_stale(&mut line, line_idx)
        } else {
            line.orders_stale = false;
            false
        };

        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if bump_epoch {
            self.marks_epoch = self.marks_epoch.wrapping_add(1);
        }
        self.built = true;
        self.tracked_positions_len = self.tracked_positions_len.saturating_sub(1);
        self.tracked_positions_hash = self
            .tracked_positions_hash
            .wrapping_sub(old_line.pos_entry_hash);
        Ok(())
    }

    /// Incrementally refreshes `(mark_ticks, index_ticks)` for `instrument` and adjusts totals
    /// by delta.
    ///
    /// If the line has resting order lots (`buys_lots > 0 || sells_lots > 0`) and `mark_ticks`
    /// or `index_ticks` changed, marks the line's resting order losses as stale so
    /// [`Self::evaluate_cached`] fails closed until refreshed via [`Self::on_mark_with_losses`]
    /// or by re-applying orders.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-option `mark_ticks == 0` or
    /// [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_mark(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
    ) -> Result<(), RiskError> {
        let Some(old_line) = self.lines.get(instrument).copied() else {
            return Ok(());
        };
        if old_line.kind != InstrumentKind::Option && mark_ticks == 0 {
            return Err(RiskError::InvalidInput(
                "mark_ticks must be positive for non-option instruments",
            ));
        }
        let mark_changed =
            mark_ticks != old_line.mark_price_ticks || index_ticks != old_line.index_price_ticks;
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        if mark_changed && (old_line.buys_lots > 0 || old_line.sells_lots > 0) {
            line.orders_stale = true;
        }
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    /// Incrementally refreshes `(mark_ticks, index_ticks)` together with updated resting order
    /// loss sums (`new_frag_loss_sum`, `new_raw_loss_pos_sum`) for `instrument`, clearing any
    /// resting-order staleness flag set by [`Self::on_mark`].
    ///
    /// **Contract:** Calling `on_mark_with_losses` certifies that every resting record on
    /// `instrument` has been repriced to `(mark_ticks, index_ticks)` (otherwise call
    /// [`Self::rebuild`]). Calling it on a clean/stale position-less line with mixed resting marks
    /// fails closed with [`RiskError::InvalidInput`].
    ///
    /// Note on dirty-line shape-fallback and mark-pair free complexity:
    /// - Marking a line dirty does not pre-build shape chains; the first dirty-line shape-fallback
    ///   lookup (`remove_order` / `on_fill`) per line per rebuild pays a one-off `O(R_line)` scan
    ///   (`0` heap allocations when [`Self::reserve_resting_capacity`] is sized; allocates on
    ///   unreserved caches), while all subsequent lookups on that line are `O(1)`.
    /// - If the line has accumulated a mark-pair AVL tree (`D_line` distinct `(mark, index)` pairs
    ///   placed since the previous sync, including positioned lines carrying multiple distinct
    ///   quote marks), `on_mark_with_losses` frees that line's tree in `free_line_mark_heap` with
    ///   `0` heap allocations and zero `mark_pair_hash` recomputation via `BUCKET_HEAD_TAG`: a bulk
    ///   `memset` reset (`O(buckets)`) or dense sequential zero-hash arena reset (`O(D_line)`) when
    ///   the line owns all active mark-pair nodes, a linear sequential arena scan (`O(D_arena)`) in
    ///   multi-line books (`~40.8 µs p50` / `~45.2 µs` Criterion at `D = 10k` and `~397.1 µs p50` /
    ///   `~463.1 µs` Criterion at `D = 100k` on cold multi-line arenas), or a single-pass `O(D_line)`
    ///   zero-hash intrusive preorder unlink on sparse multi-line arenas — amortized `O(1)` per
    ///   distinct pair placed since the previous sync.
    ///
    /// Updates `tracked_positions_hash` incrementally when `pos_count == 1` and preserves
    /// [`Self::evaluate_candidate_versioned`]'s tracked state version.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidInput`] for non-option `mark_ticks == 0` or a position-less
    /// line with mixed resting marks, or [`RiskError::ArithmeticOverflow`] on `i128` overflow.
    pub fn on_mark_with_losses(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
        new_frag_loss_sum: i128,
        new_raw_loss_pos_sum: i128,
    ) -> Result<(), RiskError> {
        let Some(line_idx) = self.lines.get_idx(instrument) else {
            return Ok(());
        };
        let old_line = *self.lines.get_by_idx(line_idx);
        if old_line.kind != InstrumentKind::Option && mark_ticks == 0 {
            return Err(RiskError::InvalidInput(
                "mark_ticks must be positive for non-option instruments",
            ));
        }
        if old_line.pos_count == 0
            && old_line.q_lots == 0
            && (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && self.lines.posless_top_count[line_idx] < self.lines.posless_total_orders[line_idx]
        {
            return Err(RiskError::InvalidInput(
                "cannot call on_mark_with_losses on a position-less line with mixed resting marks",
            ));
        }
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        line.frag_loss_sum = new_frag_loss_sum;
        line.raw_loss_pos_sum = new_raw_loss_pos_sum;
        line.orders_stale = false;
        let new_ph = if old_line.pos_count == 1 {
            let ph = Self::position_entry_hash(&Self::line_position_entry(&line));
            line.pos_entry_hash = ph;
            Some(ph)
        } else {
            None
        };
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && let Some(line_idx) = self.lines.get_idx(instrument)
        {
            self.lines.resting_marks_dirty[line_idx] = true;
            self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Known {
                mark: mark_ticks,
                index: index_ticks,
            };
            self.bump_line_sync_epoch(line_idx);
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (mark_ticks, index_ticks);
            self.lines.posless_top_count[line_idx] = self.lines.posless_total_orders[line_idx];
            self.resting_snapshot_dirty = true;
        }
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        if let Some(ph) = new_ph {
            self.tracked_positions_hash = self
                .tracked_positions_hash
                .wrapping_sub(old_line.pos_entry_hash)
                .wrapping_add(ph);
        } else if old_line.pos_count > 1 {
            self.positions_snapshot_dirty = true;
        }
        Ok(())
    }

    #[inline]
    pub(super) fn on_mark_single_line_in_place(
        &mut self,
        instrument: InstrumentId,
        mark_ticks: u128,
        index_ticks: u128,
        new_losses: Option<(i128, i128)>,
        new_pos_entry_hash: Option<u64>,
        new_rest_entry_hash: Option<u64>,
    ) -> Result<(), RiskError> {
        let Some(old_line) = self.lines.get(instrument).copied() else {
            return Ok(());
        };
        let mut line = old_line;
        line.mark_price_ticks = mark_ticks;
        line.index_price_ticks = index_ticks;
        if let Some((frag_sum, raw_sum)) = new_losses {
            line.frag_loss_sum = frag_sum;
            line.raw_loss_pos_sum = raw_sum;
            line.orders_stale = false;
        }
        if let Some(ph) = new_pos_entry_hash {
            line.pos_entry_hash = ph;
        }
        if let Some(rh) = new_rest_entry_hash {
            line.rest_entry_hash = rh;
        }
        self.commit_line_delta(instrument, Some(&old_line), line)?;
        if new_losses.is_some()
            && (old_line.buys_lots > 0 || old_line.sells_lots > 0)
            && let Some(line_idx) = self.lines.get_idx(instrument)
        {
            self.lines.resting_marks_dirty[line_idx] = true;
            self.lines.resting_synced_mark[line_idx] = LineSyncedMark::Known {
                mark: mark_ticks,
                index: index_ticks,
            };
            self.bump_line_sync_epoch(line_idx);
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (mark_ticks, index_ticks);
            self.lines.posless_top_count[line_idx] = self.lines.posless_total_orders[line_idx];
            if new_rest_entry_hash.is_none() {
                self.resting_snapshot_dirty = true;
            }
        }
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        Ok(())
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_eval_line_worst_case_req(
        &self,
        side: Side,
        q: i128,
        buys: i128,
        sells: i128,
        frag_loss_sum: i128,
        raw_loss_pos_sum: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, i128)> {
        let (im_b, im_s) = match side {
            Side::Buy => {
                let q_plus_b = q.checked_add(buys)?;
                let im_b = self
                    .tier_table
                    .im_for_lots_at(
                        existing_line.leverage,
                        q_plus_b,
                        existing_line.mark_price_ticks,
                        existing_line.lot_size,
                        existing_line.contract_num,
                        existing_line.contract_den,
                    )
                    .ok()?;
                (im_b, existing_line.im_s)
            }
            Side::Sell => {
                let q_minus_s = q.checked_sub(sells)?;
                let im_s = self
                    .tier_table
                    .im_for_lots_at(
                        existing_line.leverage,
                        q_minus_s,
                        existing_line.mark_price_ticks,
                        existing_line.lot_size,
                        existing_line.contract_num,
                        existing_line.contract_den,
                    )
                    .ok()?;
                (existing_line.im_b, im_s)
            }
        };
        let im = existing_line.im0.max(im_b).max(im_s);
        let dv = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => frag_loss_sum,
            FeeTreatment::Adr0014 => raw_loss_pos_sum,
        };
        Some((im, existing_line.mm0, dv))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn fast_eval_line_all_filled_req(
        &self,
        new_lots: i128,
        cash_buy_net: i128,
        cash_sell_net: i128,
        value_new: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, i128)> {
        let (im, mm) = self
            .tier_table
            .margin_for_lots_at(
                existing_line.leverage,
                new_lots,
                existing_line.mark_price_ticks,
                existing_line.lot_size,
                existing_line.contract_num,
                existing_line.contract_den,
            )
            .ok()?;
        let dv = cash_buy_net
            .checked_add(cash_sell_net)?
            .checked_add(value_new)?
            .checked_sub(existing_line.value_old)?;
        Some((im, mm, dv))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn fast_eval_non_spot_buy_line(
        &self,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        existing_line: &LineAggregate,
    ) -> Option<(i128, i128, u128)> {
        let (buys_lots, sells_lots) = match cand.side {
            Side::Buy => (
                existing_line.buys_lots.checked_add(cand.qty_lots)?,
                existing_line.sells_lots,
            ),
            Side::Sell => (
                existing_line.buys_lots,
                existing_line.sells_lots.checked_add(cand.qty_lots)?,
            ),
        };
        let frag_loss_sum = existing_line.frag_loss_sum.checked_add(cand_frag_loss)?;
        let raw_loss_pos_sum = if cand_raw_loss > 0 {
            existing_line.raw_loss_pos_sum.checked_add(cand_raw_loss)?
        } else {
            existing_line.raw_loss_pos_sum
        };
        let cm = Self::order_cash_signed_cq(
            self.tier_table.cash_quantum,
            cand.side,
            cand.qty_lots,
            cand.limit_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
        )
        .ok()?;
        let (cash_buy_net, cash_sell_net) = match cand.side {
            Side::Buy => (
                existing_line.cash_buy_net.checked_add(cm)?,
                existing_line.cash_sell_net,
            ),
            Side::Sell => (
                existing_line.cash_buy_net,
                existing_line.cash_sell_net.checked_add(cm)?,
            ),
        };

        let q = i128::from(existing_line.q_lots);
        let buys = i128::from(buys_lots);
        let sells = i128::from(sells_lots);
        let lot_budget = q
            .unsigned_abs()
            .checked_add(buys.unsigned_abs())?
            .checked_add(sells.unsigned_abs())?;
        if lot_budget > (i64::MAX as u128) {
            return None;
        }

        let new_lots = q.checked_add(buys)?.checked_sub(sells)?;
        let value_new = Self::signed_value_cq(
            self.tier_table.cash_quantum,
            new_lots,
            existing_line.mark_price_ticks,
            existing_line.lot_size,
            existing_line.contract_num,
            existing_line.contract_den,
        )
        .ok()?;

        let (im_req, mm_req, dv) = if existing_line.kind == InstrumentKind::Spot {
            (0, 0, 0)
        } else {
            match self.semantics {
                FillSubsetSemantics::WorstCaseFillSubset => self.fast_eval_line_worst_case_req(
                    cand.side,
                    q,
                    buys,
                    sells,
                    frag_loss_sum,
                    raw_loss_pos_sum,
                    existing_line,
                )?,
                FillSubsetSemantics::AllOrdersFilled => self.fast_eval_line_all_filled_req(
                    new_lots,
                    cash_buy_net,
                    cash_sell_net,
                    value_new,
                    existing_line,
                )?,
            }
        };

        let req = match self.semantics {
            FillSubsetSemantics::WorstCaseFillSubset => im_req.checked_add(dv)?,
            FillSubsetSemantics::AllOrdersFilled => im_req.checked_sub(dv)?,
        };
        let new_line_abs = cash_buy_net
            .unsigned_abs()
            .saturating_add(cash_sell_net.unsigned_abs())
            .saturating_add(value_new.unsigned_abs())
            .saturating_add(existing_line.value_old.unsigned_abs())
            .saturating_add(dv.unsigned_abs())
            .saturating_add(im_req.unsigned_abs())
            .saturating_add(mm_req.unsigned_abs());
        Some((existing_line.res_quanta, req, new_line_abs))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_eval_with_line(
        &self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
        baseline_res: i128,
        baseline_req: i128,
        baseline_abs: u128,
        existing_line: &LineAggregate,
    ) -> Option<(bool, i128, i128)> {
        if self.bad_count != 0 {
            return None;
        }

        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };

        let (new_line_res, new_line_req, new_line_abs) = if cand.kind == InstrumentKind::Spot
            && cand.side == Side::Buy
        {
            let res = existing_line.res_quanta.checked_add(cand_res)?;
            (res, existing_line.req_line, existing_line.line_abs)
        } else {
            self.fast_eval_non_spot_buy_line(cand, cand_frag_loss, cand_raw_loss, existing_line)?
        };

        let proj_res = self
            .total_res
            .checked_sub(baseline_res)?
            .checked_add(new_line_res)?;
        let proj_req = self
            .total_req_lines
            .checked_sub(baseline_req)?
            .checked_add(new_line_req)?;

        let total_abs = collateral_quanta
            .unsigned_abs()
            .saturating_add(proj_res.unsigned_abs())
            .saturating_add(extra_lhs_fee.unsigned_abs())
            .saturating_add(self.abs_sum.saturating_sub(baseline_abs))
            .saturating_add(new_line_abs)
            .saturating_add(cand_frag_loss.unsigned_abs());

        if total_abs >= ABS_GUARD_LIMIT {
            return None;
        }
        let avail = collateral_quanta
            .checked_sub(proj_res)?
            .checked_sub(extra_lhs_fee)?;
        Some((avail >= proj_req, avail, proj_req))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn fast_eval_candidate_on_cache(
        &self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
    ) -> Option<(bool, i128, i128)> {
        if let Some(line) = self.lines.get(cand.instrument_id) {
            self.fast_eval_with_line(
                collateral_quanta,
                cand,
                cand_frag_loss,
                cand_raw_loss,
                cand_res,
                cand_fee_lhs,
                line.res_quanta,
                line.req_line,
                line.line_abs,
                line,
            )
        } else {
            let empty = LineAggregate::from_candidate(cand)
                .with_leverage(self.leverage(cand.instrument_id));
            self.fast_eval_with_line(
                collateral_quanta,
                cand,
                cand_frag_loss,
                cand_raw_loss,
                cand_res,
                cand_fee_lhs,
                0,
                0,
                0,
                &empty,
            )
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_eval_differing_mark_overlay(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
        line_idx: usize,
    ) -> Result<Option<(bool, i128, i128)>, RejectReason> {
        let stored_line = self.lines.get_by_idx(line_idx);
        let has_resting = stored_line.buys_lots > 0 || stored_line.sells_lots > 0;
        if let Some(memo) = self.lines.overlay_memos[line_idx]
            && memo.line_rev == stored_line.rev
            && memo.mark_price_ticks == cand.mark_price_ticks
            && memo.index_price_ticks == cand.index_price_ticks
            && memo.has_resting_orders == has_resting
        {
            let fee_ok = if !memo.used_fee_model {
                true
            } else {
                matches!(
                    (memo.fee_identity, fee_model.schedule_identity()),
                    (Some(cached_id), Some(current_id)) if cached_id == current_id
                )
            };
            if fee_ok {
                return Ok(self.fast_eval_with_line(
                    collateral_quanta,
                    cand,
                    cand_frag_loss,
                    cand_raw_loss,
                    cand_res,
                    cand_fee_lhs,
                    stored_line.res_quanta,
                    stored_line.req_line,
                    stored_line.line_abs,
                    &memo.overlaid_line,
                ));
            }
        }

        let stored_copy = *stored_line;
        let mut overlaid = stored_copy;
        overlaid.mark_price_ticks = cand.mark_price_ticks;
        overlaid.index_price_ticks = cand.index_price_ticks;
        let used_fee_model = if has_resting {
            let scan = self.scan_indexed_line_resting_at_mark(
                line_idx,
                &stored_copy,
                cand.mark_price_ticks,
                cand.index_price_ticks,
                fee_model,
            )?;
            match scan {
                LineRestingScan::Matched(patch) => {
                    overlaid.frag_loss_sum = patch.frag_loss_sum;
                    overlaid.raw_loss_pos_sum = patch.raw_loss_pos_sum;
                    patch.used_fee_model
                }
                LineRestingScan::Mismatch | LineRestingScan::Overflow => return Ok(None),
            }
        } else {
            false
        };
        if Self::recompute_line_with(
            &self.tier_table,
            self.semantics,
            self.fee_treatment,
            &mut overlaid,
        )
        .is_err()
        {
            return Ok(None);
        }
        if !used_fee_model {
            self.lines.overlay_memos[line_idx] = Some(LineOverlayMemo {
                line_rev: stored_copy.rev,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                has_resting_orders: has_resting,
                used_fee_model: false,
                fee_identity: None,
                overlaid_line: overlaid,
            });
        } else if let Some(fee_id) = fee_model.schedule_identity() {
            self.lines.overlay_memos[line_idx] = Some(LineOverlayMemo {
                line_rev: stored_copy.rev,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                has_resting_orders: has_resting,
                used_fee_model: true,
                fee_identity: Some(fee_id),
                overlaid_line: overlaid,
            });
        } else {
            self.lines.overlay_memos[line_idx] = None;
            self.stats.overlay_unmemoizable_misses =
                self.stats.overlay_unmemoizable_misses.saturating_add(1);
        }
        Ok(self.fast_eval_with_line(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
            stored_copy.res_quanta,
            stored_copy.req_line,
            stored_copy.line_abs,
            &overlaid,
        ))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_eval_candidate_with_overlay(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        cand_res: i128,
        cand_fee_lhs: i128,
    ) -> Result<Option<(bool, i128, i128)>, RejectReason> {
        if self.bad_count != 0 {
            return Ok(None);
        }
        let empty;
        let (baseline_res, baseline_req, baseline_abs, existing_line): (
            i128,
            i128,
            u128,
            &LineAggregate,
        ) = if let Some(line_idx) = self.lines.get_idx(cand.instrument_id) {
            let stored_line = self.lines.get_by_idx(line_idx);
            let mark_differs = stored_line.mark_price_ticks != cand.mark_price_ticks
                || stored_line.index_price_ticks != cand.index_price_ticks;
            if mark_differs && !Self::line_terms_differ(stored_line, cand) {
                return self.fast_eval_differing_mark_overlay(
                    collateral_quanta,
                    cand,
                    fee_model,
                    cand_frag_loss,
                    cand_raw_loss,
                    cand_res,
                    cand_fee_lhs,
                    line_idx,
                );
            }
            (
                stored_line.res_quanta,
                stored_line.req_line,
                stored_line.line_abs,
                stored_line,
            )
        } else {
            empty = LineAggregate::from_candidate(cand)
                .with_leverage(self.leverage(cand.instrument_id));
            (0, 0, 0, &empty)
        };

        Ok(self.fast_eval_with_line(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
            baseline_res,
            baseline_req,
            baseline_abs,
            existing_line,
        ))
    }

    /// Evaluates candidate admission using only the incrementally maintained cache state
    /// (without re-passing `positions`/`resting` slices).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on invalid order terms or when resting order losses
    /// are stale after [`Self::on_mark`], or [`RejectReason::ArithmeticOverflow`] if
    /// `bad_count > 0` or `ABS >= 2^126`.
    pub fn evaluate_cached(
        &mut self,
        collateral_quanta: i128,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
    ) -> Result<(bool, i128, i128), RejectReason> {
        if cand.lot_size == 0
            || cand.contract_num == 0
            || cand.contract_den == 0
            || cand.tick_size == 0
            || (cand.kind != InstrumentKind::Option && cand.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }
        if self.stale_lines_count > 0 {
            return Err(RejectReason::InvalidState);
        }
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_lhs, _) = compute_order_risk_terms(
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
            self.tier_table.cash_quantum,
            self.fee_treatment,
            fee_model,
        )?;
        if let Some(res) = self.fast_eval_candidate_on_cache(
            collateral_quanta,
            cand,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
        ) {
            self.stats.answered = self.stats.answered.saturating_add(1);
            self.with_funding(res, cand)
        } else {
            self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
            Err(RejectReason::ArithmeticOverflow)
        }
    }

    #[inline]
    pub(super) fn validate_candidate(cand: &NewOrderInput) -> Result<(), RejectReason> {
        if cand.lot_size == 0
            || cand.contract_num == 0
            || cand.contract_den == 0
            || cand.tick_size == 0
            || (cand.kind != InstrumentKind::Option && cand.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }
        Ok(())
    }

    #[inline]
    pub(super) fn line_terms_differ(existing: &LineAggregate, cand: &NewOrderInput) -> bool {
        existing.kind != cand.kind
            || existing.lot_size != cand.lot_size
            || existing.contract_num != cand.contract_num
            || existing.contract_den != cand.contract_den
            || existing.tick_size != cand.tick_size
    }

    pub(super) fn step_line_resting_acc(
        acc: &mut LineRestingAcc,
        ctx: &LineRestingScanCtx<'_>,
        ord: &RestingOrderExposure,
        multiplicity: u32,
        fee_model: &dyn FeeModel,
    ) -> Result<core::ops::ControlFlow<LineRestingScan>, RejectReason> {
        use core::ops::ControlFlow;
        let existing = ctx.existing;
        let mark_ticks = ctx.mark_ticks;
        let index_ticks = ctx.index_ticks;
        let cash_quantum = ctx.cash_quantum;
        if ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }
        if ord.kind != existing.kind
            || ord.lot_size != existing.lot_size
            || ord.contract_num != existing.contract_num
            || ord.contract_den != existing.contract_den
            || ord.tick_size != existing.tick_size
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }
        if ctx.require_matching_order_marks
            && (ord.mark_price_ticks != mark_ticks || ord.index_price_ticks != index_ticks)
        {
            return Ok(ControlFlow::Break(LineRestingScan::Mismatch));
        }

        let mult_u64 = u64::from(multiplicity);
        let mult_i128 = i128::from(multiplicity);

        if ctx.compute_hash {
            acc.rest_entry_hash = acc
                .rest_entry_hash
                .wrapping_add(Self::resting_entry_hash(ord).wrapping_mul(mult_u64));
        }
        let Some(total_qty) = ord.qty_lots.checked_mul(mult_u64) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        match ord.side {
            Side::Buy => {
                let Some(next) = acc.buys_lots.checked_add(total_qty) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.buys_lots = next;
            }
            Side::Sell => {
                let Some(next) = acc.sells_lots.checked_add(total_qty) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.sells_lots = next;
            }
        }

        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            let Some(total_res) = ord.res_quanta.checked_mul(mult_i128) else {
                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
            };
            let Some(next_res) = acc.res_quanta.checked_add(total_res) else {
                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
            };
            acc.res_quanta = next_res;
            return Ok(ControlFlow::Continue(()));
        }

        let Ok(cash_move_one) = Self::order_cash_signed_cq(
            cash_quantum,
            ord.side,
            ord.qty_lots,
            ord.limit_price_ticks,
            ord.lot_size,
            ord.contract_num,
            ord.contract_den,
        ) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(cash_move) = cash_move_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        match ord.side {
            Side::Buy => {
                let Some(next) = acc.cash_buy_net.checked_add(cash_move) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.cash_buy_net = next;
            }
            Side::Sell => {
                let Some(next) = acc.cash_sell_net.checked_add(cash_move) else {
                    return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                };
                acc.cash_sell_net = next;
            }
        }

        let (fl_one, rl_one) = if ctx.allow_stored_order_losses
            && ord.mark_price_ticks == mark_ticks
            && ord.index_price_ticks == index_ticks
        {
            (ord.frag_loss_quanta, ord.raw_loss_quanta)
        } else {
            let is_spot_buy = ord.kind == InstrumentKind::Spot && ord.side == Side::Buy;
            let qty_i128 = i128::from(ord.qty_lots);
            match ctx.fee_treatment {
                FeeTreatment::Adr0014 => {
                    // Under Adr0014, resting-order risk terms depend only on per-lot mark delta
                    // (`fl = max(0, qty * d_lot)`, `rl = qty * d_lot`) and never touch `fee_model`.
                    let d_lot = if let Some(cached) = acc.last_terms
                        && cached.side == ord.side
                        && cached.limit_price_ticks == ord.limit_price_ticks
                    {
                        cached.d_lot
                    } else {
                        let (d_lot, _) = match per_lot_mark_delta_and_principal(
                            ord.side,
                            ord.limit_price_ticks,
                            mark_ticks,
                            ord.lot_size,
                            ord.contract_num,
                            ord.contract_den,
                            cash_quantum,
                        ) {
                            Ok(v) => v,
                            Err(RiskError::InvalidInput(_) | RiskError::InvalidConfig(_)) => {
                                return Err(RejectReason::InvalidState);
                            }
                            Err(_) => return Ok(ControlFlow::Break(LineRestingScan::Overflow)),
                        };
                        acc.last_terms = Some(CachedPerLotTerms {
                            side: ord.side,
                            limit_price_ticks: ord.limit_price_ticks,
                            d_lot,
                            fee_ind: 0,
                            pos_per_lot: 0,
                            spot_buy_per_lot_res: 0,
                        });
                        d_lot
                    };
                    let Some(raw_d_order) = qty_i128.checked_mul(d_lot) else {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    };
                    let fl = if is_spot_buy || raw_d_order <= 0 {
                        0
                    } else {
                        raw_d_order
                    };
                    (fl, raw_d_order)
                }
                FeeTreatment::RestingFeesIncluded => {
                    acc.used_fee_model = true;
                    let terms = if let Some(cached) = acc.last_terms
                        && cached.side == ord.side
                        && cached.limit_price_ticks == ord.limit_price_ticks
                    {
                        cached
                    } else {
                        let (d_lot, principal_per_lot) = match per_lot_mark_delta_and_principal(
                            ord.side,
                            ord.limit_price_ticks,
                            mark_ticks,
                            ord.lot_size,
                            ord.contract_num,
                            ord.contract_den,
                            cash_quantum,
                        ) {
                            Ok(v) => v,
                            Err(RiskError::InvalidInput(_) | RiskError::InvalidConfig(_)) => {
                                return Err(RejectReason::InvalidState);
                            }
                            Err(_) => return Ok(ControlFlow::Break(LineRestingScan::Overflow)),
                        };
                        let fee_ind = fee_model
                            .max_fee_per_lot_index_independent(
                                ord.instrument_id,
                                ord.side,
                                ord.limit_price_ticks,
                            )
                            .map_err(|_| RejectReason::InvalidState)?;
                        let spot_buy_per_lot_res = if is_spot_buy {
                            let Some(v) = principal_per_lot.checked_add(fee_ind) else {
                                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                            };
                            v
                        } else {
                            0
                        };
                        let pos_per_lot = if is_spot_buy {
                            0
                        } else {
                            let sell_bound = match ord.side {
                                Side::Buy => SellFeeBound::NonIncreasing,
                                Side::Sell => match acc.cached_sell_bound {
                                    Some(b) => b,
                                    None => {
                                        let b = fee_model.sell_fee_bound(ord.instrument_id);
                                        acc.cached_sell_bound = Some(b);
                                        b
                                    }
                                },
                            };
                            let combined = match (ord.side, sell_bound) {
                                (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => {
                                    d_lot.checked_add(fee_ind)
                                }
                                (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => {
                                    let Ok(cq_i128) = i128::try_from(cash_quantum) else {
                                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                                    };
                                    d_lot
                                        .checked_add(fee_ind)
                                        .and_then(|v| v.checked_add(cq_i128))
                                }
                                (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => {
                                    let opt = fee_model
                                        .certified_max_loss_plus_fee_per_lot(
                                            ord.instrument_id,
                                            Side::Sell,
                                            ord.limit_price_ticks,
                                            mark_ticks,
                                            index_ticks,
                                        )
                                        .map_err(|_| RejectReason::InvalidState)?;
                                    Some(opt.ok_or(RejectReason::FeeUncertified)?)
                                }
                            };
                            let Some(per_lot_combined_signed) = combined else {
                                return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                            };
                            if per_lot_combined_signed > 0 {
                                per_lot_combined_signed
                            } else {
                                0
                            }
                        };
                        let t = CachedPerLotTerms {
                            side: ord.side,
                            limit_price_ticks: ord.limit_price_ticks,
                            d_lot,
                            fee_ind,
                            pos_per_lot,
                            spot_buy_per_lot_res,
                        };
                        acc.last_terms = Some(t);
                        t
                    };
                    if qty_i128.checked_mul(terms.fee_ind).is_none() {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    }
                    if is_spot_buy && qty_i128.checked_mul(terms.spot_buy_per_lot_res).is_none() {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    }
                    let Some(raw_d_order) = qty_i128.checked_mul(terms.d_lot) else {
                        return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                    };
                    let fl = if is_spot_buy {
                        0
                    } else {
                        let Some(v) = qty_i128.checked_mul(terms.pos_per_lot) else {
                            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
                        };
                        v
                    };
                    (fl, raw_d_order)
                }
            }
        };

        let Some(fl) = fl_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(next_frag) = acc.frag_loss_sum.checked_add(fl) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        acc.frag_loss_sum = next_frag;
        let raw_pos_one = if rl_one > 0 { rl_one } else { 0 };
        let Some(raw_pos) = raw_pos_one.checked_mul(mult_i128) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        let Some(next_raw) = acc.raw_loss_pos_sum.checked_add(raw_pos) else {
            return Ok(ControlFlow::Break(LineRestingScan::Overflow));
        };
        acc.raw_loss_pos_sum = next_raw;
        Ok(ControlFlow::Continue(()))
    }

    pub(super) fn finish_line_resting_acc(
        acc: LineRestingAcc,
        existing: &LineAggregate,
    ) -> LineRestingScan {
        if acc.buys_lots != existing.buys_lots
            || acc.sells_lots != existing.sells_lots
            || acc.res_quanta != existing.res_quanta
            || acc.cash_buy_net != existing.cash_buy_net
            || acc.cash_sell_net != existing.cash_sell_net
        {
            return LineRestingScan::Mismatch;
        }
        LineRestingScan::Matched(LineRestingPatch {
            frag_loss_sum: acc.frag_loss_sum,
            raw_loss_pos_sum: acc.raw_loss_pos_sum,
            rest_entry_hash: acc.rest_entry_hash,
            used_fee_model: acc.used_fee_model,
        })
    }

    pub(super) fn scan_indexed_line_resting_at_mark(
        &self,
        line_idx: usize,
        existing: &LineAggregate,
        mark_ticks: u128,
        index_ticks: u128,
        fee_model: &dyn FeeModel,
    ) -> Result<LineRestingScan, RejectReason> {
        let mut acc = LineRestingAcc::default();
        let ctx = LineRestingScanCtx {
            existing,
            mark_ticks,
            index_ticks,
            cash_quantum: self.tier_table.cash_quantum,
            fee_treatment: self.fee_treatment,
            require_matching_order_marks: false,
            allow_stored_order_losses: !self.lines.resting_marks_dirty[line_idx],
            compute_hash: false,
        };
        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let node = &self.resting_arena[cur as usize];
            if let core::ops::ControlFlow::Break(early) = Self::step_line_resting_acc(
                &mut acc,
                &ctx,
                &node.ord,
                node.total_mult(),
                fee_model,
            )? {
                return Ok(early);
            }
            cur = node.line_next;
        }
        Ok(Self::finish_line_resting_acc(acc, existing))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn scan_line_resting_at_mark(
        &self,
        resting: &[RestingOrderExposure],
        existing: &LineAggregate,
        mark_ticks: u128,
        index_ticks: u128,
        fee_model: &dyn FeeModel,
        require_matching_order_marks: bool,
        compute_hash: bool,
    ) -> Result<LineRestingScan, RejectReason> {
        let mut acc = LineRestingAcc::default();
        let ctx = LineRestingScanCtx {
            existing,
            mark_ticks,
            index_ticks,
            cash_quantum: self.tier_table.cash_quantum,
            fee_treatment: self.fee_treatment,
            require_matching_order_marks,
            allow_stored_order_losses: true,
            compute_hash,
        };
        for ord in resting {
            if ord.instrument_id != existing.instrument_id {
                continue;
            }
            if let core::ops::ControlFlow::Break(early) =
                Self::step_line_resting_acc(&mut acc, &ctx, ord, 1, fee_model)?
            {
                return Ok(early);
            }
        }
        Ok(Self::finish_line_resting_acc(acc, existing))
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, using an explicit host `state_version` for O(1) staleness detection
    /// and falling back to `oracle` when out of domain (**I5**).
    ///
    /// - **Version-matched fast path (`O(1)` for equal marks and per-line memoized overlays, zero
    ///   slice hashing):** when the cache is built, has no stale lines (`stale_lines_count == 0`),
    ///   and its tracked version equals `state_version`, slice hashing is skipped entirely. If
    ///   `cand`'s `(mark_price_ticks, index_price_ticks)` differs from the cached line and
    ///   contract terms match, `cand`'s mark/index is applied as a non-mutating single-evaluation
    ///   overlay without mutating cached lines or triggering a `rebuild`:
    ///   - when the line has no resting orders, or under [`FeeTreatment::Adr0014`] (where resting
    ///     losses depend only on per-lot mark deltas and never touch `fee_model`), the overlay is
    ///     `O(1)` on repeat evaluations via the per-line memo regardless of
    ///     [`FeeModel::schedule_identity`], and the first miss scans only that instrument's
    ///     `R_line` resting orders in `O(R_line)` (not `O(R_total)`);
    ///   - under [`FeeTreatment::RestingFeesIncluded`] when resting orders require fee-model
    ///     repricing, the first candidate-mark overlay at `(instrument, mark, index)` scans only
    ///     that line's resting orders in `O(R_line)` via the per-line doubly-linked multiset
    ///     resting index (even after [`Self::on_mark_with_losses`] or single-line mark patches,
    ///     which mark the line dirty in `O(1)` so nodes are repriced from
    ///     `(side, qty_lots, limit_price_ticks)` without scanning the full `resting` slice) and
    ///     memoizes per line if and only if
    ///     [`FeeModel::schedule_identity`] returns `Some(id)` (so repeat evaluations with matching
    ///     `(line_rev, mark, index, id)` run in `O(1)` even across mutations or alternating
    ///     evaluations on other instruments); fee models returning `None` (the default) increment
    ///     [`CacheStats::overlay_unmemoizable_misses`] and recompute conservatively in `O(R_line)`
    ///     on every differing-mark evaluation.
    /// - **Version-bumped single-instrument mark patch (`O(P + R)`, zero `rebuild`):** when
    ///   `state_version` advances, before falling back to a full `rebuild`, the cache checks
    ///   the `(positions, resting)` hashes modulo `cand.instrument_id`; if only
    ///   `cand.instrument_id`'s host slice mark/index/resting-losses moved (all other
    ///   instruments, lots, terms, and slice lengths unchanged), only that line is patched
    ///   in-place and `state_version` is recorded without rebuilding.
    /// - **Constant-time mark updates across version bumps (`O(1)`):** hosts that apply
    ///   incremental mark/loss updates via [`Self::on_mark_with_losses`] (or [`Self::on_mark`]
    ///   when no resting orders exist) followed by [`Self::ack_state_version`] stay on the
    ///   `O(1)` version-matched fast path on every tick with zero slice hashing and zero rebuilds.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_candidate_versioned(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        state_version: u64,
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        Self::validate_candidate(cand)?;

        let version_ok = self.built
            && self.stale_lines_count == 0
            && self.tracked_state_version == Some(state_version);

        if !version_ok {
            if self.try_patch_candidate_from_slices(positions, resting, cand, fee_model)? {
                self.tracked_state_version = Some(state_version);
            } else {
                self.stats.deferred = self.stats.deferred.saturating_add(1);
                self.rebuild(positions, resting, state_version);
            }
        } else if let Some(existing) = self.lines.get(cand.instrument_id)
            && Self::line_terms_differ(existing, cand)
        {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            self.rebuild(positions, resting, state_version);
        }

        self.evaluate_candidate_inner(
            collateral_quanta,
            positions,
            resting,
            cand,
            fee_model,
            oracle,
        )
    }

    pub(super) fn try_patch_candidate_from_slices(
        &mut self,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
    ) -> Result<bool, RejectReason> {
        if !self.built
            || self.stale_lines_count > 0
            || self.positions_snapshot_dirty
            || self.resting_snapshot_dirty
            || positions.len() != self.tracked_positions_len
            || resting.len() != self.tracked_resting_len
        {
            return Ok(false);
        }

        let r_hash = Self::resting_sum_hash(resting);
        let p_hash = Self::positions_sum_hash(positions);
        let r_changed = r_hash != self.tracked_resting_hash;
        let p_changed = p_hash != self.tracked_positions_hash;

        if !r_changed && !p_changed {
            if let Some(existing) = self.lines.get(cand.instrument_id)
                && Self::line_terms_differ(existing, cand)
            {
                return Ok(false);
            }
            return Ok(true);
        }

        let Some(existing) = self.lines.get(cand.instrument_id).copied() else {
            return Ok(false);
        };
        if Self::line_terms_differ(&existing, cand) {
            return Ok(false);
        }

        let new_pos_hash = if p_changed {
            if existing.pos_count != 1 {
                return Ok(false);
            }
            let new_pos = PositionEntry {
                instrument_id: cand.instrument_id,
                kind: existing.kind,
                position_lots: existing.q_lots,
                basis_quanta: existing.basis_quanta,
                mark_price_ticks: cand.mark_price_ticks,
                index_price_ticks: cand.index_price_ticks,
                lot_size: existing.lot_size,
                contract_num: existing.contract_num,
                contract_den: existing.contract_den,
                tick_size: existing.tick_size,
            };
            let new_ph = Self::position_entry_hash(&new_pos);
            let expected_p_hash = self
                .tracked_positions_hash
                .wrapping_sub(existing.pos_entry_hash)
                .wrapping_add(new_ph);
            if p_hash != expected_p_hash {
                return Ok(false);
            }
            Some(new_ph)
        } else {
            None
        };

        let mark_differs = existing.mark_price_ticks != cand.mark_price_ticks
            || existing.index_price_ticks != cand.index_price_ticks;

        if r_changed {
            if existing.buys_lots == 0 && existing.sells_lots == 0 {
                return Ok(false);
            }
            if !p_changed && existing.pos_count > 0 && mark_differs {
                return Ok(false);
            }
            match self.scan_line_resting_at_mark(
                resting,
                &existing,
                cand.mark_price_ticks,
                cand.index_price_ticks,
                fee_model,
                true,
                true,
            )? {
                LineRestingScan::Matched(patch) => {
                    let expected_r_hash = self
                        .tracked_resting_hash
                        .wrapping_sub(existing.rest_entry_hash)
                        .wrapping_add(patch.rest_entry_hash);
                    if r_hash != expected_r_hash {
                        return Ok(false);
                    }
                    self.stats.deferred = self.stats.deferred.saturating_add(1);
                    if self
                        .on_mark_single_line_in_place(
                            cand.instrument_id,
                            cand.mark_price_ticks,
                            cand.index_price_ticks,
                            Some((patch.frag_loss_sum, patch.raw_loss_pos_sum)),
                            new_pos_hash,
                            Some(patch.rest_entry_hash),
                        )
                        .is_err()
                    {
                        return Ok(false);
                    }
                    if let Some(line_idx) = self.lines.get_idx(cand.instrument_id) {
                        self.free_line_resting_nodes(line_idx);
                        let line_snap = *self.lines.get_by_idx(line_idx);
                        if !line_snap.accum_bad {
                            for ord in resting {
                                if ord.instrument_id == cand.instrument_id {
                                    let rh = Self::resting_entry_hash(ord);
                                    let _ = self.posless_add_order_lazy(
                                        line_idx,
                                        (ord.mark_price_ticks, ord.index_price_ticks),
                                        1,
                                    );
                                    self.insert_resting_node_with_hash(line_idx, *ord, rh);
                                }
                            }
                        }
                    }
                    if p_changed {
                        self.tracked_positions_hash = p_hash;
                    }
                    self.tracked_resting_hash = r_hash;
                    return Ok(true);
                }
                LineRestingScan::Mismatch | LineRestingScan::Overflow => return Ok(false),
            }
        }

        if mark_differs {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            if self
                .on_mark_single_line_in_place(
                    cand.instrument_id,
                    cand.mark_price_ticks,
                    cand.index_price_ticks,
                    None,
                    new_pos_hash,
                    None,
                )
                .is_err()
            {
                return Ok(false);
            }
            if p_changed {
                self.tracked_positions_hash = p_hash;
            }
            return Ok(true);
        }

        if let Some(ph) = new_pos_hash {
            if let Some(line_mut) = self.lines.get_mut(cand.instrument_id) {
                line_mut.pos_entry_hash = ph;
                line_mut.rev = line_mut.rev.wrapping_add(1);
                self.tracked_positions_hash = p_hash;
                return Ok(true);
            }
            return Ok(false);
        }

        Ok(true)
    }

    /// Evaluates candidate admission using the O(1) incremental path when `bad == 0` and
    /// `ABS < 2^126`, falling back to `oracle` otherwise (**I5**, ADR 0003 §4.A).
    ///
    /// Automatically detects stale cache snapshots against `(positions, resting)` or candidate
    /// line terms by hashing every field of `positions` and `resting`. When host slices moved
    /// only `cand.instrument_id`'s mark/index (and losses when resting orders moved), only that
    /// single line is patched in-place without a full `rebuild`. When only `cand`'s
    /// `(mark_price_ticks, index_price_ticks)` differs from the host slices and contract terms
    /// match, `cand`'s mark/index is applied as a non-mutating single-evaluation overlay
    /// (memoized per line across repeat evaluations with unchanged line revision whenever no
    /// fee-model repricing was needed — including all [`FeeTreatment::Adr0014`] lines — or
    /// [`FeeModel::schedule_identity`] returns `Some(id)`, and recomputed in `O(R_line)`
    /// otherwise while incrementing [`CacheStats::overlay_unmemoizable_misses`]) without mutating
    /// cached lines or tracked hashes.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_candidate(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        Self::validate_candidate(cand)?;

        if !self.try_patch_candidate_from_slices(positions, resting, cand, fee_model)? {
            self.stats.deferred = self.stats.deferred.saturating_add(1);
            self.rebuild(positions, resting, self.marks_epoch.wrapping_add(1));
        }

        self.evaluate_candidate_inner(
            collateral_quanta,
            positions,
            resting,
            cand,
            fee_model,
            oracle,
        )
    }

    pub(super) fn evaluate_candidate_inner(
        &mut self,
        collateral_quanta: i128,
        positions: &[PositionEntry],
        resting: &[RestingOrderExposure],
        cand: &NewOrderInput,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
    ) -> Result<(bool, i128, i128), RejectReason> {
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_lhs, _) = compute_order_risk_terms(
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
            self.tier_table.cash_quantum,
            self.fee_treatment,
            fee_model,
        )?;

        if let Some(res) = self.fast_eval_candidate_with_overlay(
            collateral_quanta,
            cand,
            fee_model,
            cand_frag_loss,
            cand_raw_loss,
            cand_res,
            cand_fee_lhs,
        )? {
            self.stats.answered = self.stats.answered.saturating_add(1);
            return self.with_funding(res, cand);
        }

        // Transparent fallback to full-precision oracle when ABS >= 2^126 or out-of-domain.
        // Uses reusable `fallback_resting_scratch` so oracle always sees `cand` with 0 allocs when warm.
        self.stats.fallbacks = self.stats.fallbacks.saturating_add(1);
        let Some(oracle_impl) = oracle else {
            return Err(RejectReason::ArithmeticOverflow);
        };
        let extra_lhs_fee = match self.fee_treatment {
            FeeTreatment::RestingFeesIncluded => 0,
            FeeTreatment::Adr0014 => cand_fee_lhs,
        };
        let res_excluded = cand.kind == InstrumentKind::Spot && cand.side == Side::Buy;
        let cand_exp = RestingOrderExposure {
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
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            res_excluded,
            res_quanta: cand_res,
        };
        self.fallback_resting_scratch.clear();
        self.fallback_resting_scratch.extend_from_slice(resting);
        self.fallback_resting_scratch.push(cand_exp);
        let query = MarginQuery {
            account: self.account,
            collateral_quanta,
            fee_treatment: self.fee_treatment,
            positions,
            resting_orders: &self.fallback_resting_scratch,
            candidate: Some(cand),
            leverages: &self.leverages,
            pool: self.pool,
        };
        let res = oracle_impl
            .evaluate_margin(&query)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let base_res = if self.bad_count == 0 {
            self.total_res
        } else {
            let mut sum_res = 0_i128;
            for ord in resting {
                if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                    sum_res = sum_res
                        .checked_add(ord.res_quanta)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
            }
            sum_res
        };
        let avail = collateral_quanta
            .checked_sub(base_res)
            .and_then(|v| v.checked_sub(cand_res))
            .and_then(|v| v.checked_sub(extra_lhs_fee))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        self.with_funding(
            (
                avail >= res.required_with_orders,
                avail,
                res.required_with_orders,
            ),
            cand,
        )
    }
}
