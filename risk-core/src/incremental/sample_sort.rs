//! Smooth padded Eytzinger sample sort, 16-lane gather, and radix/3-way leaf sort.

use super::avl::StreamAvlBuilder;
use super::cache::IncrementalAccountCache;
use super::kway::KWayHeapEntry;
use super::line_table::{EMPTY_NODE, MarkPairNode};
use crate::types::RiskError;

pub(super) const SAMPLE_SORT_SAMPLES: usize = 2_048;
pub(super) const SAMPLE_SORT_BUCKETS: usize = 256;
pub(super) const SAMPLE_SORT_LANES: usize = 16;
pub(super) const SAMPLE_SORT_HEADS_LEN: usize = SAMPLE_SORT_BUCKETS * SAMPLE_SORT_LANES;
pub(super) const SAMPLE_SORT_LEAF_U64_CAP: usize = 8_192;
pub(super) const SAMPLE_SORT_RADIX_HIST_LEN: usize = 8 * 256;
pub(super) const SAMPLE_SORT_PENDING_CAP: usize = 64;
pub(super) const SAMPLE_SORT_KWAY_HEAP_CAP: usize = 65;

pub(super) static CACHE_SALT_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone)]
pub(super) struct MaterializeSortScratch {
    pub(super) samples: Vec<(u128, u128)>,
    pub(super) sorted_splitters: Vec<(u128, u128)>,
    pub(super) eytzinger_u64: Vec<u64>,
    pub(super) eytzinger_u128: Vec<u128>,
    pub(super) eytzinger_pair: Vec<(u128, u128)>,
    pub(super) heads_16: Vec<u32>,
    pub(super) counts: Vec<u32>,
    pub(super) leaf_u64: Vec<(u64, u32)>,
    pub(super) leaf_u64_tmp: Vec<(u64, u32)>,
    pub(super) radix_hist: Vec<u16>,
    pub(super) pending: Vec<SampleSortPendingRange>,
    pub(super) kway_heap: Vec<KWayHeapEntry>,
    pub(super) kway_avl: StreamAvlBuilder,
    pub(super) descent_pos: [u32; 64],
    pub(super) ascent_pos: [u32; 64],
    pub(super) seed_counter: u64,
    pub(super) seed_salt: u64,
    #[cfg(test)]
    pub(super) rotate_fast_path_hits: u64,
    #[cfg(test)]
    pub(super) disjoint_runs_fast_path_hits: u64,
    #[cfg(test)]
    pub(super) kway_merge_hits: u64,
    #[cfg(test)]
    pub(super) kway_merge_aborts: u64,
}

impl Default for MaterializeSortScratch {
    fn default() -> Self {
        use std::hash::{BuildHasher, RandomState};
        let seq = CACHE_SALT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let raw_salt = RandomState::new().hash_one(seq);
        let seed_salt = if raw_salt == 0 { 1 } else { raw_salt };
        Self {
            samples: Vec::new(),
            sorted_splitters: Vec::new(),
            eytzinger_u64: Vec::new(),
            eytzinger_u128: Vec::new(),
            eytzinger_pair: Vec::new(),
            heads_16: Vec::new(),
            counts: Vec::new(),
            leaf_u64: Vec::new(),
            leaf_u64_tmp: Vec::new(),
            radix_hist: Vec::new(),
            pending: Vec::new(),
            kway_heap: Vec::new(),
            kway_avl: StreamAvlBuilder::empty(),
            descent_pos: [0_u32; 64],
            ascent_pos: [0_u32; 64],
            seed_counter: 0,
            seed_salt,
            #[cfg(test)]
            rotate_fast_path_hits: 0,
            #[cfg(test)]
            disjoint_runs_fast_path_hits: 0,
            #[cfg(test)]
            kway_merge_hits: 0,
            #[cfg(test)]
            kway_merge_aborts: 0,
        }
    }
}

impl MaterializeSortScratch {
    #[inline(never)]
    pub(super) fn new_boxed() -> Box<Self> {
        Box::new(Self::default())
    }

    pub(super) fn is_reserved(&self) -> bool {
        self.samples.capacity() >= SAMPLE_SORT_SAMPLES
            && self.sorted_splitters.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_u64.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_u128.capacity() >= SAMPLE_SORT_BUCKETS
            && self.eytzinger_pair.capacity() >= SAMPLE_SORT_BUCKETS
            && self.heads_16.capacity() >= SAMPLE_SORT_HEADS_LEN
            && self.counts.capacity() >= SAMPLE_SORT_BUCKETS
            && self.leaf_u64.capacity() >= SAMPLE_SORT_LEAF_U64_CAP
            && self.leaf_u64_tmp.capacity() >= SAMPLE_SORT_LEAF_U64_CAP
            && self.radix_hist.capacity() >= SAMPLE_SORT_RADIX_HIST_LEN
            && self.pending.capacity() >= SAMPLE_SORT_PENDING_CAP
            && self.kway_heap.capacity() >= SAMPLE_SORT_KWAY_HEAP_CAP
    }

    pub(super) fn is_reserved_for(&self, target_mp_arena: usize) -> bool {
        if target_mp_arena <= 64 {
            true
        } else if target_mp_arena <= SAMPLE_SORT_LEAF_U64_CAP {
            self.leaf_u64.capacity() >= target_mp_arena
                && self.kway_heap.capacity() >= SAMPLE_SORT_KWAY_HEAP_CAP
        } else {
            self.is_reserved()
        }
    }

    pub(super) fn try_reserve_exact_vec<T>(v: &mut Vec<T>, target: usize) -> Result<(), RiskError> {
        if v.capacity() < target {
            v.try_reserve_exact(target.saturating_sub(v.len()))
                .map_err(|_| {
                    RiskError::InvalidInput("materialize sort scratch reservation failed")
                })?;
        }
        Ok(())
    }

    pub(super) fn try_reserve_for_mark_pairs(
        &mut self,
        target_mp_arena: usize,
    ) -> Result<(), RiskError> {
        if target_mp_arena <= 64 {
            Ok(())
        } else if target_mp_arena <= SAMPLE_SORT_LEAF_U64_CAP {
            Self::try_reserve_exact_vec(&mut self.leaf_u64, target_mp_arena)?;
            Self::try_reserve_exact_vec(&mut self.kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP)?;
            Ok(())
        } else {
            self.try_reserve_all()
        }
    }

    pub(super) fn try_reserve_all(&mut self) -> Result<(), RiskError> {
        Self::try_reserve_exact_vec(&mut self.samples, SAMPLE_SORT_SAMPLES)?;
        Self::try_reserve_exact_vec(&mut self.sorted_splitters, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_u64, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_u128, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.eytzinger_pair, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.heads_16, SAMPLE_SORT_HEADS_LEN)?;
        Self::try_reserve_exact_vec(&mut self.counts, SAMPLE_SORT_BUCKETS)?;
        Self::try_reserve_exact_vec(&mut self.leaf_u64, SAMPLE_SORT_LEAF_U64_CAP)?;
        Self::try_reserve_exact_vec(&mut self.leaf_u64_tmp, SAMPLE_SORT_LEAF_U64_CAP)?;
        Self::try_reserve_exact_vec(&mut self.radix_hist, SAMPLE_SORT_RADIX_HIST_LEN)?;
        Self::try_reserve_exact_vec(&mut self.pending, SAMPLE_SORT_PENDING_CAP)?;
        Self::try_reserve_exact_vec(&mut self.kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP)?;
        Ok(())
    }

    #[inline]
    pub(super) fn ensure_leaf_u64(&mut self, len: usize) {
        let target = len.min(SAMPLE_SORT_LEAF_U64_CAP);
        if self.leaf_u64.capacity() < target {
            let cap = target.next_power_of_two().min(SAMPLE_SORT_LEAF_U64_CAP);
            let _ = Self::try_reserve_exact_vec(&mut self.leaf_u64, cap);
        }
    }

    #[inline]
    pub(super) fn ensure_full_reserved(&mut self) {
        if !self.is_reserved() {
            let _ = self.try_reserve_all();
        }
    }

    #[cfg(test)]
    pub(super) fn allocated_bytes(&self) -> usize {
        self.samples.capacity() * core::mem::size_of::<(u128, u128)>()
            + self.sorted_splitters.capacity() * core::mem::size_of::<(u128, u128)>()
            + self.eytzinger_u64.capacity() * core::mem::size_of::<u64>()
            + self.eytzinger_u128.capacity() * core::mem::size_of::<u128>()
            + self.eytzinger_pair.capacity() * core::mem::size_of::<(u128, u128)>()
            + (self.heads_16.capacity() + self.counts.capacity()) * core::mem::size_of::<u32>()
            + (self.leaf_u64.capacity() + self.leaf_u64_tmp.capacity())
                * core::mem::size_of::<(u64, u32)>()
            + self.radix_hist.capacity() * core::mem::size_of::<u16>()
            + self.pending.capacity() * core::mem::size_of::<SampleSortPendingRange>()
            + self.kway_heap.capacity() * core::mem::size_of::<KWayHeapEntry>()
    }
}

pub(super) struct MaterializeOrderState {
    pub(super) prev_pair: Option<(u128, u128)>,
    pub(super) min_mark: u128,
    pub(super) max_mark: u128,
    pub(super) min_index: u128,
    pub(super) max_index: u128,
    pub(super) descents: usize,
    pub(super) ascents: usize,
    pub(super) all_index_eq_mark: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SampleSortPendingRange {
    pub(super) lo: usize,
    pub(super) hi: usize,
    pub(super) min_mark: u128,
    pub(super) max_mark: u128,
    pub(super) min_idx: u128,
    pub(super) max_idx: u128,
    pub(super) depth: u8,
    pub(super) retried: bool,
    pub(super) force_msd: bool,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SampleSortTestStats {
    pub(super) guard_triggers: usize,
    pub(super) max_depth_seen: u8,
    pub(super) first_pass_buckets: usize,
    pub(super) tie_break_index_u64_hits: usize,
    pub(super) tie_break_full_u64_hits: usize,
    pub(super) eytzinger_u64_hits: usize,
    pub(super) eytzinger_u128_hits: usize,
    pub(super) eytzinger_u128_pair_hits: usize,
    pub(super) medium_3way_leaf_hits: usize,
    pub(super) low_bits_zero_hits: usize,
    pub(super) sparse_first_hits: usize,
    pub(super) mark_tie_nudge_hits: usize,
}

impl IncrementalAccountCache {
    #[inline]
    pub(super) fn sort_2_mark_pairs_slice(arena: &[MarkPairNode], slice: &mut [u32]) {
        let i0 = slice[0];
        let i1 = slice[1];
        let a = &arena[i0 as usize];
        let b = &arena[i1 as usize];
        if (a.mark, a.index) > (b.mark, b.index) {
            slice[0] = i1;
            slice[1] = i0;
        }
    }

    #[inline(never)]
    pub(super) fn sort_small_mark_pairs_slice(arena: &[MarkPairNode], slice: &mut [u32]) {
        slice.sort_unstable_by(|&a, &b| {
            let na = &arena[a as usize];
            let nb = &arena[b as usize];
            (na.mark, na.index).cmp(&(nb.mark, nb.index))
        });
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_index_radix_group(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        let max_node = arena.len().saturating_sub(1);
        if parent_idx_span <= u64::MAX as u128 {
            if len <= 512 || tmp_slice.len() < len || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
            {
                for item in slice.iter_mut() {
                    item.0 = (arena[(item.1 as usize).min(max_node)].index - parent_min_idx) as u64;
                }
                slice.sort_unstable_by_key(|&(k, _)| k);
                return;
            }
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.tie_break_index_u64_hits += 1;
            }
            let mut min_lo = u64::MAX;
            let mut max_lo = 0_u64;
            for item in slice.iter_mut() {
                let lo = (arena[(item.1 as usize).min(max_node)].index - parent_min_idx) as u64;
                item.0 = lo;
                min_lo = min_lo.min(lo);
                max_lo = max_lo.max(lo);
            }
            let grp_span = max_lo - min_lo;
            if grp_span == 0 {
                return;
            }
            let idx_shift = (64 - grp_span.leading_zeros()).saturating_sub(40);
            let mut or_keys = 0_u64;
            for item in slice.iter_mut() {
                let k = item.0 - min_lo;
                item.0 = k;
                or_keys |= k;
            }
            let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
                slice,
                &mut tmp_slice[..len],
                radix_hist,
                or_keys,
                idx_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            if !in_src {
                slice.copy_from_slice(&tmp_slice[..len]);
            }
            if idx_shift > 0 && !fully_sorted {
                Self::tie_break_leaf_u64_in_register(
                    slice,
                    &mut tmp_slice[..len],
                    radix_hist,
                    idx_shift,
                    #[cfg(test)]
                    stats,
                );
            }
            return;
        }
        if len <= 512
            || depth >= 4
            || tmp_slice.len() < len
            || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
        {
            slice.sort_unstable_by(|a, b| {
                arena[(a.1 as usize).min(max_node)]
                    .index
                    .cmp(&arena[(b.1 as usize).min(max_node)].index)
            });
            return;
        }
        let first_idx = arena[(slice[0].1 as usize).min(max_node)].index;
        let mut grp_min_idx = first_idx;
        let mut grp_max_idx = first_idx;
        for item in &slice[1..] {
            let idx_val = arena[(item.1 as usize).min(max_node)].index;
            grp_min_idx = grp_min_idx.min(idx_val);
            grp_max_idx = grp_max_idx.max(idx_val);
        }
        let grp_span = grp_max_idx - grp_min_idx;
        if grp_span == 0 {
            return;
        }
        let idx_shift = (128 - grp_span.leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for item in slice.iter_mut() {
            let k =
                ((arena[(item.1 as usize).min(max_node)].index - grp_min_idx) >> idx_shift) as u64;
            item.0 = k;
            or_keys |= k;
        }
        let in_src =
            Self::radix_sort_u64_pair_slice_flag(slice, &mut tmp_slice[..len], radix_hist, or_keys);
        if !in_src {
            slice.copy_from_slice(&tmp_slice[..len]);
        }
        if idx_shift > 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                slice,
                tmp_slice,
                radix_hist,
                grp_min_idx,
                grp_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_index(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let k = slice[s].0;
            let mut e = s + 1;
            while e < len && slice[e].0 == k {
                e += 1;
            }
            if e - s == 2 {
                let i0 = slice[s].1;
                let i1 = slice[s + 1].1;
                if arena[(i0 as usize).min(max_node)].index
                    > arena[(i1 as usize).min(max_node)].index
                {
                    slice.swap(s, s + 1);
                }
            } else if e - s > 2 {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    &mut slice[s..e],
                    tmp_slice,
                    radix_hist,
                    parent_min_idx,
                    parent_idx_span,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
            s = e;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_low_bits_small(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        low_mask_u64: u64,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        if !mark_only && parent_idx_span <= u64::MAX as u128 {
            let first_mark = arena[(grp[0].1 as usize).min(max_node)].mark;
            let mut all_same = true;
            for item in grp.iter_mut() {
                let node = &arena[(item.1 as usize).min(max_node)];
                if node.mark != first_mark {
                    all_same = false;
                    break;
                }
                item.0 = (node.index - parent_min_idx) as u64;
            }
            if all_same {
                grp.sort_unstable_by_key(|&(k, _)| k);
                return;
            }
        }
        let mut first_lo = 0_u64;
        let mut all_same = true;
        for (pos, item) in grp.iter_mut().enumerate() {
            let lo = ((arena[(item.1 as usize).min(max_node)].mark - prev_min_mark) as u64)
                & low_mask_u64;
            item.0 = lo;
            if pos == 0 {
                first_lo = lo;
            } else if lo != first_lo {
                all_same = false;
            }
        }
        if !all_same {
            grp.sort_unstable_by_key(|&(k, _)| k);
        }
        if !mark_only {
            Self::tie_break_leaf_u64_index(
                arena,
                grp,
                tmp_slice,
                radix_hist,
                parent_min_idx,
                parent_idx_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_low_bits_radix(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        low_mask_u64: u64,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        #[cfg(test)]
        if let Some(st) = stats.as_deref_mut() {
            st.tie_break_full_u64_hits += 1;
        }
        let max_node = arena.len().saturating_sub(1);
        let grp_len = grp.len();
        let mut min_lo = u64::MAX;
        let mut max_lo = 0_u64;
        for item in grp.iter_mut() {
            let lo = ((arena[(item.1 as usize).min(max_node)].mark - prev_min_mark) as u64)
                & low_mask_u64;
            item.0 = lo;
            min_lo = min_lo.min(lo);
            max_lo = max_lo.max(lo);
        }
        let sub_span = max_lo - min_lo;
        if sub_span == 0 {
            if !mark_only {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    parent_min_idx,
                    parent_idx_span,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
            return;
        }
        let sub_shift = (64 - sub_span.leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for item in grp.iter_mut() {
            let k_sub = item.0 - min_lo;
            item.0 = k_sub;
            or_keys |= k_sub;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            grp,
            &mut tmp_slice[..grp_len],
            radix_hist,
            or_keys,
            sub_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            grp.copy_from_slice(&tmp_slice[..grp_len]);
        }
        if sub_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                grp,
                &mut tmp_slice[..grp_len],
                radix_hist,
                sub_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if !mark_only {
            Self::tie_break_leaf_u64_index(
                arena,
                grp,
                tmp_slice,
                radix_hist,
                parent_min_idx,
                parent_idx_span,
                depth + 1,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    pub(super) fn tie_break_leaf_u64_cmp_fallback(arena: &[MarkPairNode], grp: &mut [(u64, u32)]) {
        let max_node = arena.len().saturating_sub(1);
        grp.sort_unstable_by(|a, b| {
            let na = &arena[(a.1 as usize).min(max_node)];
            let nb = &arena[(b.1 as usize).min(max_node)];
            (na.mark, na.index).cmp(&(nb.mark, nb.index))
        });
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_wide_group(
        arena: &[MarkPairNode],
        grp: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_mark_span: u128,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let grp_len = grp.len();
        let first = &arena[(grp[0].1 as usize).min(max_node)];
        let mut sub_min_m = first.mark;
        let mut sub_max_m = first.mark;
        let mut sub_min_i = first.index;
        let mut sub_max_i = first.index;
        if mark_only {
            for item in &grp[1..] {
                let m = arena[(item.1 as usize).min(max_node)].mark;
                sub_min_m = sub_min_m.min(m);
                sub_max_m = sub_max_m.max(m);
            }
        } else {
            for item in &grp[1..] {
                let node = &arena[(item.1 as usize).min(max_node)];
                sub_min_m = sub_min_m.min(node.mark);
                sub_max_m = sub_max_m.max(node.mark);
                sub_min_i = sub_min_i.min(node.index);
                sub_max_i = sub_max_i.max(node.index);
            }
        }
        let sub_mark_span = sub_max_m - sub_min_m;
        if sub_mark_span == 0 {
            if !mark_only && sub_min_i != sub_max_i {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    sub_min_i,
                    sub_max_i - sub_min_i,
                    depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            }
        } else if sub_mark_span < prev_mark_span {
            let sub_shift = (128 - sub_mark_span.leading_zeros()).saturating_sub(40);
            let mut or_keys = 0_u64;
            for item in grp.iter_mut() {
                let k_sub =
                    ((arena[(item.1 as usize).min(max_node)].mark - sub_min_m) >> sub_shift) as u64;
                item.0 = k_sub;
                or_keys |= k_sub;
            }
            let in_src = Self::radix_sort_u64_pair_slice_flag(
                grp,
                &mut tmp_slice[..grp_len],
                radix_hist,
                or_keys,
            );
            if !in_src {
                grp.copy_from_slice(&tmp_slice[..grp_len]);
            }
            if sub_shift == 0 {
                if !mark_only && sub_min_i != sub_max_i {
                    Self::tie_break_leaf_u64_index(
                        arena,
                        grp,
                        tmp_slice,
                        radix_hist,
                        sub_min_i,
                        sub_max_i - sub_min_i,
                        depth + 1,
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                }
            } else {
                Self::tie_break_leaf_u64_full(
                    arena,
                    grp,
                    tmp_slice,
                    radix_hist,
                    sub_min_m,
                    sub_mark_span,
                    sub_shift,
                    mark_only,
                    parent_min_idx,
                    parent_idx_span,
                    depth + 1,
                    #[cfg(test)]
                    stats,
                );
            }
        } else {
            Self::tie_break_leaf_u64_cmp_fallback(arena, grp);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_leaf_u64_full(
        arena: &[MarkPairNode],
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        prev_min_mark: u128,
        prev_mark_span: u128,
        prev_shift: u32,
        mark_only: bool,
        parent_min_idx: u128,
        parent_idx_span: u128,
        depth: u8,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let k = slice[s].0;
            let mut e = s + 1;
            while e < len && slice[e].0 == k {
                e += 1;
            }
            if e - s == 2 {
                let na = &arena[(slice[s].1 as usize).min(max_node)];
                let nb = &arena[(slice[s + 1].1 as usize).min(max_node)];
                if (na.mark, na.index) > (nb.mark, nb.index) {
                    slice.swap(s, s + 1);
                }
            } else if e - s > 2 {
                let grp_len = e - s;
                if prev_shift > 0 && prev_shift <= 64 {
                    let low_mask_u64: u64 = if prev_shift == 64 {
                        u64::MAX
                    } else {
                        (1_u64 << prev_shift) - 1
                    };
                    if grp_len <= 512
                        || tmp_slice.len() < grp_len
                        || radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
                    {
                        Self::tie_break_leaf_u64_low_bits_small(
                            arena,
                            &mut slice[s..e],
                            tmp_slice,
                            radix_hist,
                            prev_min_mark,
                            low_mask_u64,
                            mark_only,
                            parent_min_idx,
                            parent_idx_span,
                            depth,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                    } else {
                        Self::tie_break_leaf_u64_low_bits_radix(
                            arena,
                            &mut slice[s..e],
                            tmp_slice,
                            radix_hist,
                            prev_min_mark,
                            low_mask_u64,
                            mark_only,
                            parent_min_idx,
                            parent_idx_span,
                            depth,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                    }
                } else if grp_len > 512
                    && tmp_slice.len() >= grp_len
                    && radix_hist.len() >= SAMPLE_SORT_RADIX_HIST_LEN
                    && depth < 4
                {
                    Self::tie_break_leaf_u64_wide_group(
                        arena,
                        &mut slice[s..e],
                        tmp_slice,
                        radix_hist,
                        prev_mark_span,
                        mark_only,
                        parent_min_idx,
                        parent_idx_span,
                        depth,
                        #[cfg(test)]
                        stats.as_deref_mut(),
                    );
                } else {
                    Self::tie_break_leaf_u64_cmp_fallback(arena, &mut slice[s..e]);
                }
            }
            s = e;
        }
    }

    #[cfg(test)]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_u64(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
    ) {
        let mut empty_tmp = Vec::new();
        let mut empty_hist = Vec::new();
        Self::sort_leaf_u64_with_tmp(
            arena,
            slice,
            leaf,
            &mut empty_tmp,
            &mut empty_hist,
            min_mark,
            max_mark,
            min_idx,
            max_idx,
            all_index_eq_mark,
            None,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_radix_single_u64<const BY_MARK: bool>(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        base: u128,
        span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let shift = (64 - (span as u64).leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let node = &arena[(idx as usize).min(max_node)];
            let raw = if BY_MARK { node.mark } else { node.index };
            let k = (raw - base) as u64;
            *dst = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst_leaf,
            tmp_slice,
            hist_slice,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (dst_leaf, tmp_slice)
        } else {
            (tmp_slice, dst_leaf)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                hist_slice,
                shift,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_radix_wide_idx(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let shift64 = (128 - idx_span.leading_zeros()).saturating_sub(64);
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift64) as u64;
            *dst = (k, idx);
        }
        dst_leaf.sort_unstable_by_key(|&(k, _)| k);
        if shift64 > 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_radix_wide_mark(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let shift64 = (128 - mark_span.leading_zeros()).saturating_sub(64);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift64) as u64;
            *dst = (k, idx);
            or_keys |= k;
        }
        // Use 5-pass LSB radix on dense uniform wide leaves (`> 4,096` with >= 136 distinct
        // top bytes across 256 seeded probes), while clustered/outlier shapes (`clu65`, `clu65p`,
        // `outl20`, `pair64w`) go straight to `sort_unstable_by_key` without histogram overhead.
        let use_radix_wide = dst_leaf.len() > 4_096 && {
            let n = dst_leaf.len() as u128;
            let seed = (dst_leaf.len() as u64)
                ^ (min_mark as u64).rotate_left(7)
                ^ (mark_span as u64).rotate_left(29)
                ^ ((mark_span >> 64) as u64).rotate_left(47)
                ^ 0x9e37_79b9_7f4a_7c15;
            let mut seen = [0_u64; 4];
            for p in 0..256_u64 {
                let pos =
                    (((Self::sample_sort_mix64(seed.wrapping_add(p)) as u128) * n) >> 64) as usize;
                let top = (dst_leaf[pos].0 >> 56) as usize;
                seen[top >> 6] |= 1_u64 << (top & 63);
            }
            let distinct_top = seen[0].count_ones()
                + seen[1].count_ones()
                + seen[2].count_ones()
                + seen[3].count_ones();
            distinct_top >= 136
        };
        let (in_src, fully_sorted) = if use_radix_wide {
            Self::radix_sort_u64_pair_slice_shifted(
                dst_leaf,
                tmp_slice,
                hist_slice,
                or_keys,
                24,
                #[cfg(test)]
                stats.as_deref_mut(),
            )
        } else {
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            (true, true)
        };
        let (sorted, scratch_tmp) = if in_src {
            (dst_leaf, tmp_slice)
        } else {
            (tmp_slice, dst_leaf)
        };
        if !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                hist_slice,
                24,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if !mark_only && shift64 == 0 {
            Self::tie_break_leaf_u64_index(
                arena,
                sorted,
                scratch_tmp,
                hist_slice,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        } else if shift64 > 0 {
            Self::tie_break_leaf_u64_full(
                arena,
                sorted,
                scratch_tmp,
                hist_slice,
                min_mark,
                mark_span,
                shift64,
                mark_only,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_radix_packed_u8_u32(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        min_idx: u128,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let node = &arena[(idx as usize).min(max_node)];
            let k = (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64);
            *dst = (k, idx);
            or_keys |= k;
        }
        Self::radix_sort_u64_pair_slice_flag(dst_leaf, tmp_slice, hist_slice, or_keys)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_radix_mark_u64_tie_idx(
        arena: &[MarkPairNode],
        slice: &[u32],
        dst_leaf: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        hist_slice: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let max_node = arena.len().saturating_sub(1);
        let shift = (64 - (mark_span as u64).leading_zeros()).saturating_sub(40);
        let mut or_keys = 0_u64;
        for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
            let k = (arena[(idx as usize).min(max_node)].mark - min_mark) as u64;
            *dst = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst_leaf,
            tmp_slice,
            hist_slice,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (dst_leaf, tmp_slice)
        } else {
            (tmp_slice, dst_leaf)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                hist_slice,
                shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        Self::tie_break_leaf_u64_index(
            arena,
            sorted,
            scratch_tmp,
            hist_slice,
            min_idx,
            idx_span,
            0,
            #[cfg(test)]
            stats,
        );
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_u64_radix(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut [(u64, u32)],
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut Vec<u16>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        debug_assert!(len <= SAMPLE_SORT_LEAF_U64_CAP);
        if leaf_tmp.len() < len {
            leaf_tmp.resize(len, (0, 0));
        }
        if radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
            radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
        }
        let dst_leaf = &mut leaf[..len];
        let tmp_slice = &mut leaf_tmp[..len];
        let hist_slice = &mut radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;

        let in_src = if mark_span == 0 {
            if idx_span <= u64::MAX as u128 {
                Self::sort_leaf_radix_single_u64::<false>(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::sort_leaf_radix_wide_idx(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
                true
            }
        } else if idx_span == 0 || all_index_eq_mark {
            if mark_span <= u64::MAX as u128 {
                Self::sort_leaf_radix_single_u64::<true>(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_mark,
                    mark_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::sort_leaf_radix_wide_mark(
                    arena,
                    slice,
                    dst_leaf,
                    tmp_slice,
                    hist_slice,
                    min_mark,
                    mark_span,
                    true,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            }
        } else if mark_span <= 255 && idx_span <= u32::MAX as u128 {
            Self::sort_leaf_radix_packed_u8_u32(
                arena, slice, dst_leaf, tmp_slice, hist_slice, min_mark, min_idx,
            )
        } else if mark_span <= u64::MAX as u128 {
            Self::sort_leaf_radix_mark_u64_tie_idx(
                arena,
                slice,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_mark,
                mark_span,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else {
            Self::sort_leaf_radix_wide_mark(
                arena,
                slice,
                dst_leaf,
                tmp_slice,
                hist_slice,
                min_mark,
                mark_span,
                false,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        };

        let final_slice: &[(u64, u32)] = if in_src { dst_leaf } else { tmp_slice };
        for (dst, &(_, idx)) in slice.iter_mut().zip(final_slice.iter()) {
            *dst = idx;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_u64_fallback(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        dst_leaf: &mut [(u64, u32)],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        if mark_span == 0 {
            let shift = (128 - idx_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift > 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        } else if idx_span == 0 || all_index_eq_mark {
            let shift = (128 - mark_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift > 0 {
                Self::tie_break_leaf_u64_full(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_mark,
                    mark_span,
                    shift,
                    true,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        } else if mark_span <= u32::MAX as u128 && idx_span <= u32::MAX as u128 {
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                let node = &arena[(idx as usize).min(max_node)];
                let k = (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64);
                *dst = (k, idx);
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
        } else {
            let shift = (128 - mark_span.leading_zeros()).saturating_sub(64);
            for (dst, &idx) in dst_leaf.iter_mut().zip(slice.iter()) {
                *dst = (
                    ((arena[(idx as usize).min(max_node)].mark - min_mark) >> shift) as u64,
                    idx,
                );
            }
            dst_leaf.sort_unstable_by_key(|&(k, _)| k);
            if shift == 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            } else {
                Self::tie_break_leaf_u64_full(
                    arena,
                    dst_leaf,
                    &mut [],
                    &mut [],
                    min_mark,
                    mark_span,
                    shift,
                    false,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        for (dst, &(_, idx)) in slice.iter_mut().zip(dst_leaf.iter()) {
            *dst = idx;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_leaf_u64_with_tmp(
        arena: &[MarkPairNode],
        slice: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut Vec<u16>,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = slice.len();
        if leaf.len() < len {
            leaf.resize(len, (0, 0));
        }
        let use_radix = len > 64
            && len <= SAMPLE_SORT_LEAF_U64_CAP
            && leaf_tmp.capacity() >= len
            && radix_hist.capacity() >= SAMPLE_SORT_RADIX_HIST_LEN;

        if use_radix {
            Self::sort_leaf_u64_radix(
                arena,
                slice,
                &mut leaf[..len],
                leaf_tmp,
                radix_hist,
                min_mark,
                max_mark,
                min_idx,
                max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
        } else {
            Self::sort_leaf_u64_fallback(
                arena,
                slice,
                &mut leaf[..len],
                min_mark,
                max_mark,
                min_idx,
                max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    pub(super) fn merge_2way_u64_exact(x: &[(u64, u32)], y: &[(u64, u32)], out: &mut [u32]) {
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        while ix < nx && iy < ny {
            let (kx, vx) = x[ix];
            let (ky, vy) = y[iy];
            let take_x = kx <= ky;
            out[w] = if take_x { vx } else { vy };
            w += 1;
            ix += usize::from(take_x);
            iy += usize::from(!take_x);
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline]
    pub(super) fn merge_2way_same_mark_index(
        arena: &[MarkPairNode],
        x: &[(u64, u32)],
        y: &[(u64, u32)],
        out: &mut [u32],
    ) {
        let max_node = arena.len().saturating_sub(1);
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        if ix < nx && iy < ny {
            let mut xx = arena[(x[0].1 as usize).min(max_node)].index;
            let mut xy = arena[(y[0].1 as usize).min(max_node)].index;
            loop {
                if xx <= xy {
                    out[w] = x[ix].1;
                    w += 1;
                    ix += 1;
                    if ix == nx {
                        break;
                    }
                    xx = arena[(x[ix].1 as usize).min(max_node)].index;
                } else {
                    out[w] = y[iy].1;
                    w += 1;
                    iy += 1;
                    if iy == ny {
                        break;
                    }
                    xy = arena[(y[iy].1 as usize).min(max_node)].index;
                }
            }
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline(never)]
    pub(super) fn merge_2way_u64_tiebreak(
        arena: &[MarkPairNode],
        x: &[(u64, u32)],
        y: &[(u64, u32)],
        out: &mut [u32],
    ) {
        let max_node = arena.len().saturating_sub(1);
        let (nx, ny) = (x.len(), y.len());
        let (mut ix, mut iy, mut w) = (0_usize, 0_usize, 0_usize);
        while ix < nx && iy < ny {
            let (kx, vx) = x[ix];
            let (ky, vy) = y[iy];
            if kx < ky {
                out[w] = vx;
                ix += 1;
                w += 1;
            } else if kx > ky {
                out[w] = vy;
                iy += 1;
                w += 1;
            } else {
                let mut ex = ix + 1;
                while ex < nx && x[ex].0 == kx {
                    ex += 1;
                }
                let mut ey = iy + 1;
                while ey < ny && y[ey].0 == kx {
                    ey += 1;
                }
                let m0 = arena[(vx as usize).min(max_node)].mark;
                if arena[(x[ex - 1].1 as usize).min(max_node)].mark == m0
                    && arena[(vy as usize).min(max_node)].mark == m0
                    && arena[(y[ey - 1].1 as usize).min(max_node)].mark == m0
                {
                    let count = (ex - ix) + (ey - iy);
                    Self::merge_2way_same_mark_index(
                        arena,
                        &x[ix..ex],
                        &y[iy..ey],
                        &mut out[w..w + count],
                    );
                    w += count;
                } else {
                    let mut jx = ix;
                    let mut jy = iy;
                    let mut nx_node = &arena[(x[jx].1 as usize).min(max_node)];
                    let mut ny_node = &arena[(y[jy].1 as usize).min(max_node)];
                    let mut fx = (nx_node.mark, nx_node.index);
                    let mut fy = (ny_node.mark, ny_node.index);
                    loop {
                        if fx <= fy {
                            out[w] = x[jx].1;
                            w += 1;
                            jx += 1;
                            if jx == ex {
                                break;
                            }
                            nx_node = &arena[(x[jx].1 as usize).min(max_node)];
                            fx = (nx_node.mark, nx_node.index);
                        } else {
                            out[w] = y[jy].1;
                            w += 1;
                            jy += 1;
                            if jy == ey {
                                break;
                            }
                            ny_node = &arena[(y[jy].1 as usize).min(max_node)];
                            fy = (ny_node.mark, ny_node.index);
                        }
                    }
                    while jx < ex {
                        out[w] = x[jx].1;
                        jx += 1;
                        w += 1;
                    }
                    while jy < ey {
                        out[w] = y[jy].1;
                        jy += 1;
                        w += 1;
                    }
                }
                ix = ex;
                iy = ey;
            }
        }
        while ix < nx {
            out[w] = x[ix].1;
            ix += 1;
            w += 1;
        }
        while iy < ny {
            out[w] = y[iy].1;
            iy += 1;
            w += 1;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tie_break_medium_chunk_index(
        arena: &[MarkPairNode],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let len = dst.len();
        let mut s = 0_usize;
        while s < len {
            let k = dst[s].0;
            let mut e = s + 1;
            while e < len && dst[e].0 == k {
                e += 1;
            }
            let grp_len = e - s;
            if grp_len == 2 {
                let i0 = dst[s].1;
                let i1 = dst[s + 1].1;
                if arena[(i0 as usize).min(max_node)].index
                    > arena[(i1 as usize).min(max_node)].index
                {
                    dst.swap(s, s + 1);
                }
            } else if grp_len > 2 && grp_len <= 512 {
                if idx_span <= u64::MAX as u128 && tmp.len() >= grp_len {
                    for j in 0..grp_len {
                        let idx = dst[s + j].1;
                        let x = (arena[(idx as usize).min(max_node)].index - min_idx) as u64;
                        tmp[j] = (x, idx);
                    }
                    tmp[..grp_len].sort_unstable_by_key(|&(x, _)| x);
                    for j in 0..grp_len {
                        dst[s + j].1 = tmp[j].1;
                    }
                } else {
                    dst[s..e].sort_unstable_by(|a, b| {
                        arena[(a.1 as usize).min(max_node)]
                            .index
                            .cmp(&arena[(b.1 as usize).min(max_node)].index)
                    });
                }
            } else if grp_len > 512 {
                Self::tie_break_leaf_u64_index_radix_group(
                    arena,
                    &mut dst[s..e],
                    tmp,
                    radix_hist,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                for item in &mut dst[s..e] {
                    item.0 = k;
                }
            }
            s = e;
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_medium_3way_chunk_exact(
        arena: &[MarkPairNode],
        src_indices: &[u32],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        shift: u32,
        mut key_of: impl FnMut(&MarkPairNode) -> u64,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (d_slot, &idx) in dst.iter_mut().zip(src_indices.iter()) {
            let k = key_of(&arena[(idx as usize).min(max_node)]);
            *d_slot = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst,
            tmp,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            dst.copy_from_slice(tmp);
        }
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                dst,
                tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_medium_3way_chunk_wide_idx(
        arena: &[MarkPairNode],
        src_indices: &[u32],
        dst: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        shift64: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let max_node = arena.len().saturating_sub(1);
        let mut or_keys = 0_u64;
        for (d_slot, &idx) in dst.iter_mut().zip(src_indices.iter()) {
            let k = ((arena[(idx as usize).min(max_node)].index - min_idx) >> shift64) as u64;
            *d_slot = (k, idx);
            or_keys |= k;
        }
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            dst,
            tmp,
            radix_hist,
            or_keys,
            32,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !in_src {
            dst.copy_from_slice(tmp);
        }
        if !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                dst,
                tmp,
                radix_hist,
                32,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if shift64 > 0 && dst.windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_index(
                arena,
                dst,
                tmp,
                radix_hist,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_medium_3way_single_mark(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        mark_span: u128,
        min_idx: u128,
        idx_span: u128,
        mark_only: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        assert!(
            mark_span <= u64::MAX as u128,
            "sort_medium_3way_single_mark requires mark_span <= u64::MAX"
        );
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift = (64 - (mark_span as u64).leading_zeros()).saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| (node.mark - min_mark) as u64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if !mark_only && leaf[..m0].windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_index(
                arena,
                &mut leaf[..m0],
                &mut leaf_tmp[..m0],
                radix_hist,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| (node.mark - min_mark) as u64,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            if !mark_only && c1_dst.windows(2).any(|w| w[0].0 == w[1].0) {
                Self::tie_break_medium_chunk_index(
                    arena,
                    c1_dst,
                    &mut c1_rest[..m1],
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        if mark_only {
            Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
        } else {
            Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
        }
    }

    #[inline(never)]
    pub(super) fn sort_medium_3way_packed_u64(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        bounds: &(u128, u128, u128, u128, bool),
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let &(min_mark, max_mark, min_idx, max_idx, _) = bounds;
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let mark_bits = 128 - mark_span.leading_zeros();
        let idx_bits = 128 - idx_span.leading_zeros();
        let rem_bits = 64 - mark_bits;
        let (mark_shift, idx_shift) = if idx_bits <= rem_bits {
            (idx_bits, 0)
        } else {
            (rem_bits, idx_bits - rem_bits)
        };
        let packed_bits = mark_bits + idx_bits.min(rem_bits);
        let shift = packed_bits.saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| {
                (((node.mark - min_mark) as u64) << mark_shift)
                    | (((node.index - min_idx) >> idx_shift) as u64)
            },
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        if idx_shift > 0 && leaf[..m0].windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_medium_chunk_index(
                arena,
                &mut leaf[..m0],
                &mut leaf_tmp[..m0],
                radix_hist,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| {
                    (((node.mark - min_mark) as u64) << mark_shift)
                        | (((node.index - min_idx) >> idx_shift) as u64)
                },
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            if idx_shift > 0 && c1_dst.windows(2).any(|w| w[0].0 == w[1].0) {
                Self::tie_break_medium_chunk_index(
                    arena,
                    c1_dst,
                    &mut c1_rest[..m1],
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        if idx_shift == 0 {
            Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
        } else {
            Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
        }
    }

    #[inline(never)]
    pub(super) fn sort_medium_3way_single_idx(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift = (64 - (idx_span as u64).leading_zeros()).saturating_sub(32);
        Self::sort_medium_3way_chunk_exact(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            shift,
            |node| (node.index - min_idx) as u64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_exact(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                shift,
                |node| (node.index - min_idx) as u64,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_exact(&leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    pub(super) fn sort_medium_3way_wide_idx(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let leaf = &mut scratch.leaf_u64[..SAMPLE_SORT_LEAF_U64_CAP];
        let leaf_tmp = &mut scratch.leaf_u64_tmp[..SAMPLE_SORT_LEAF_U64_CAP];
        let radix_hist = &mut scratch.radix_hist[..SAMPLE_SORT_RADIX_HIST_LEN];
        let n = sub.len();
        let m1 = SAMPLE_SORT_LEAF_U64_CAP / 2;
        let m0 = n - m1;
        let shift64 = (128 - idx_span.leading_zeros()).saturating_sub(64);
        Self::sort_medium_3way_chunk_wide_idx(
            arena,
            &sub[..m0],
            &mut leaf[..m0],
            &mut leaf_tmp[..m0],
            radix_hist,
            min_idx,
            idx_span,
            shift64,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        {
            let (c1_dst, c1_rest) = leaf_tmp.split_at_mut(m1);
            Self::sort_medium_3way_chunk_wide_idx(
                arena,
                &sub[m0..],
                c1_dst,
                &mut c1_rest[..m1],
                radix_hist,
                min_idx,
                idx_span,
                shift64,
                #[cfg(test)]
                stats,
            );
        }
        Self::merge_2way_u64_tiebreak(arena, &leaf[..m0], &leaf_tmp[..m1], sub);
    }

    #[inline(never)]
    pub(super) fn sort_medium_3way_leaf(
        arena: &[MarkPairNode],
        sub: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        bounds: &(u128, u128, u128, u128, bool),
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let &(min_mark, max_mark, min_idx, max_idx, all_index_eq_mark) = bounds;
        let mark_span = max_mark - min_mark;
        assert!(
            mark_span <= u64::MAX as u128,
            "sort_medium_3way_leaf requires mark_span <= u64::MAX"
        );
        let idx_span = max_idx - min_idx;
        if mark_span == 0 && idx_span <= u64::MAX as u128 {
            Self::sort_medium_3way_single_idx(
                arena,
                sub,
                scratch,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        } else if mark_span == 0 {
            Self::sort_medium_3way_wide_idx(
                arena,
                sub,
                scratch,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            );
        } else if !all_index_eq_mark && idx_span > 0 && (mark_span >> 63) == 0 {
            Self::sort_medium_3way_packed_u64(
                arena,
                sub,
                scratch,
                bounds,
                #[cfg(test)]
                stats,
            );
        } else {
            Self::sort_medium_3way_single_mark(
                arena,
                sub,
                scratch,
                min_mark,
                mark_span,
                min_idx,
                idx_span,
                idx_span == 0 || all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
        }
    }

    pub(super) fn build_eytzinger_pow2_with<K: Copy>(
        sorted: &[(u128, u128)],
        eytz: &mut [K],
        h: u32,
        sentinel: K,
        mut key_of: impl FnMut((u128, u128)) -> K,
    ) {
        let buckets = 1_usize << h;
        debug_assert!(sorted.len() < buckets);
        debug_assert!(eytz.len() >= buckets);
        for (p, dst) in eytz.iter_mut().enumerate().take(buckets).skip(1) {
            let lvl = p.ilog2();
            let d = (h - 1) - lvl;
            let pos = p - (1_usize << lvl);
            let idx = ((2 * pos + 1) << d) - 1;
            *dst = if idx < sorted.len() {
                key_of(sorted[idx])
            } else {
                sentinel
            };
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn eytzinger_classify_pow2<K: PartialOrd + Copy>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz: &[K],
        counts: &mut [u32],
        heads_16: &mut [u32],
        h: u32,
        key_of: impl FnMut(&MarkPairNode) -> K,
    ) {
        match h {
            1 => Self::eytzinger_classify_core::<_, 1>(arena, sub, eytz, counts, heads_16, key_of),
            2 => Self::eytzinger_classify_core::<_, 2>(arena, sub, eytz, counts, heads_16, key_of),
            3 => Self::eytzinger_classify_core::<_, 3>(arena, sub, eytz, counts, heads_16, key_of),
            4 => Self::eytzinger_classify_core::<_, 4>(arena, sub, eytz, counts, heads_16, key_of),
            5 => Self::eytzinger_classify_core::<_, 5>(arena, sub, eytz, counts, heads_16, key_of),
            6 => Self::eytzinger_classify_core::<_, 6>(arena, sub, eytz, counts, heads_16, key_of),
            7 => Self::eytzinger_classify_core::<_, 7>(arena, sub, eytz, counts, heads_16, key_of),
            _ => Self::eytzinger_classify_core::<_, 8>(arena, sub, eytz, counts, heads_16, key_of),
        }
    }

    #[inline(never)]
    pub(super) fn eytzinger_classify_core<K: PartialOrd + Copy, const STEPS: u32>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz: &[K],
        counts: &mut [u32],
        heads_16: &mut [u32],
        mut key_of: impl FnMut(&MarkPairNode) -> K,
    ) {
        let buckets = 1_usize << STEPS;
        let mask = buckets - 1;
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let key = key_of(node);
            let mut i = 1_usize;
            let mut step = 0_u32;
            while step < STEPS {
                i = (i << 1) + usize::from(key >= eytz[i & mask]);
                step += 1;
            }
            let b = (i - buckets) & mask;
            let c = counts[b];
            counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = heads_16[lane];
            heads_16[lane] = idx;
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn eytzinger_classify_u128_u64_pow2(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz_pair: &[(u128, u128)],
        base_i: u128,
        counts: &mut [u32],
        heads_16: &mut [u32],
        h: u32,
    ) {
        match h {
            1 => Self::eytzinger_classify_u128_u64_core::<1>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            2 => Self::eytzinger_classify_u128_u64_core::<2>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            3 => Self::eytzinger_classify_u128_u64_core::<3>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            4 => Self::eytzinger_classify_u128_u64_core::<4>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            5 => Self::eytzinger_classify_u128_u64_core::<5>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            6 => Self::eytzinger_classify_u128_u64_core::<6>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            7 => Self::eytzinger_classify_u128_u64_core::<7>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
            _ => Self::eytzinger_classify_u128_u64_core::<8>(
                arena, sub, eytz_pair, base_i, counts, heads_16,
            ),
        }
    }

    #[inline(never)]
    pub(super) fn eytzinger_classify_u128_u64_core<const STEPS: u32>(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        eytz_pair: &[(u128, u128)],
        base_i: u128,
        counts: &mut [u32],
        heads_16: &mut [u32],
    ) {
        let buckets = 1_usize << STEPS;
        let mask = buckets - 1;
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let m = node.mark;
            let x = (node.index - base_i) as u64;
            let mut i = 1_usize;
            let mut step = 0_u32;
            while step < STEPS {
                let (sm, si) = eytz_pair[i & mask];
                let ge = (m > sm) | ((m == sm) & (x >= si as u64));
                i = (i << 1) + usize::from(ge);
                step += 1;
            }
            let b = (i - buckets) & mask;
            let c = counts[b];
            counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = heads_16[lane];
            heads_16[lane] = idx;
        }
    }

    #[inline]
    pub(super) fn drain_lanes_into_slice(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        out: &mut [u32],
    ) {
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut w = 0_usize;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            for k in 0..16 {
                nexts[k] = arena[c[k] as usize].avl_left;
            }
            out[w..w + 16].copy_from_slice(&c);
            w += 16;
            c = nexts;
        }
        if rem > 0 {
            out[w..w + rem].copy_from_slice(&c[..rem]);
        }
    }

    #[inline(never)]
    pub(super) fn radix_top_byte_dominant_check(
        src: &[(u64, u32)],
        eff_shift: u32,
        passes: usize,
    ) -> bool {
        let len = src.len();
        let top_shift = eff_shift + ((passes as u32) - 1) * 8;
        let t0 = (src[0].0 >> top_shift) & 255;
        let t1 = (src[len >> 1].0 >> top_shift) & 255;
        let t2 = (src[len - 1].0 >> top_shift) & 255;
        let cand_top = if t0 == t1 || t0 == t2 {
            Some(t0)
        } else if t1 == t2 {
            Some(t1)
        } else {
            None
        };
        if let Some(cand) = cand_top {
            let step = (len >> 5).max(1);
            let mut same = 0_usize;
            let mut idx = 0_usize;
            let mut probes = 0_usize;
            while idx < len && probes < 32 {
                if ((src[idx].0 >> top_shift) & 255) == cand {
                    same += 1;
                }
                idx += step;
                probes += 1;
            }
            if same + 2 >= probes {
                let mut exact_same = 0_usize;
                for &(k, _) in src.iter() {
                    if ((k >> top_shift) & 255) == cand {
                        exact_same += 1;
                    }
                }
                if exact_same >= len - (len >> 4) {
                    return true;
                }
            }
        }
        false
    }

    #[inline(never)]
    pub(super) fn radix_sort_u64_pair_slice_shifted(
        src: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        or_keys: u64,
        base_shift: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> (bool, bool) {
        let len = src.len();
        if base_shift >= 64 {
            return (true, false);
        }
        let shifted_or = or_keys >> base_shift;
        if len <= 1 || shifted_or == 0 {
            return (true, false);
        }
        if len <= 64 {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        let tz = shifted_or.trailing_zeros();
        let eff_shift = base_shift + tz;
        let eff_or = shifted_or >> tz;
        let active_bits = 64 - eff_or.leading_zeros();
        let passes = ((active_bits + 7) >> 3) as usize;
        if passes >= 6
            || (passes >= 3 && len <= 256)
            || (passes >= 4 && len <= 512)
            || (passes >= 5 && len <= 512)
        {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        if passes >= 2 && Self::radix_top_byte_dominant_check(src, eff_shift, passes) {
            src.sort_unstable_by_key(|&(k, _)| k);
            return (true, true);
        }
        hist[..(passes * 256)].fill(0);
        for &(k, _) in src.iter() {
            for p in 0..passes {
                let b = ((k >> (eff_shift + (p as u32) * 8)) & 255) as usize;
                hist[p * 256 + b] += 1;
            }
        }
        let mut active_passes = 0_usize;
        let mut first_active = None;
        for p in 0..passes {
            if ((eff_or >> (p * 8)) & 255) != 0 {
                let h = &hist[(p * 256)..((p + 1) * 256)];
                let first_b = ((src[0].0 >> (eff_shift + (p as u32) * 8)) & 255) as usize;
                if usize::from(h[first_b]) != len {
                    if first_active.is_none() {
                        first_active = Some(p);
                    }
                    active_passes += 1;
                }
            }
        }
        if active_passes >= 2 {
            let sparse_first = first_active.is_some_and(|p| {
                let h = &hist[(p * 256)..((p + 1) * 256)];
                let non_empty = h.iter().filter(|&&c| c != 0).count();
                non_empty < (len >> 5).min(192)
            });
            if sparse_first {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.sparse_first_hits += 1;
                }
                src.sort_unstable_by_key(|&(k, _)| k);
                return (true, true);
            }
        }
        let (hist_passes, offsets_scratch) = hist.split_at_mut(7 * 256);
        let offsets = &mut offsets_scratch[..256];
        let mut in_src = true;
        for p in 0..passes {
            let h = &hist_passes[(p * 256)..((p + 1) * 256)];
            let shift = eff_shift + (p as u32) * 8;
            let first_k = if in_src { src[0].0 } else { tmp[0].0 };
            let first_b = ((first_k >> shift) & 255) as usize;
            if usize::from(h[first_b]) == len {
                continue;
            }
            let mut acc = 0_u16;
            for b in 0..256 {
                offsets[b] = acc;
                acc += h[b];
            }
            if in_src {
                for &item in src.iter() {
                    let b = ((item.0 >> shift) & 255) as usize;
                    let pos = offsets[b] as usize;
                    offsets[b] += 1;
                    tmp[pos] = item;
                }
            } else {
                for &item in tmp.iter() {
                    let b = ((item.0 >> shift) & 255) as usize;
                    let pos = offsets[b] as usize;
                    offsets[b] += 1;
                    src[pos] = item;
                }
            }
            in_src = !in_src;
        }
        let low_bits_zero = base_shift == 0 || (or_keys & ((1_u64 << base_shift) - 1)) == 0;
        #[cfg(test)]
        if base_shift > 0
            && low_bits_zero
            && let Some(st) = stats
        {
            st.low_bits_zero_hits += 1;
        }
        (in_src, low_bits_zero)
    }

    pub(super) fn radix_sort_u64_pair_slice_flag(
        src: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        or_keys: u64,
    ) -> bool {
        Self::radix_sort_u64_pair_slice_shifted(
            src,
            tmp,
            hist,
            or_keys,
            0,
            #[cfg(test)]
            None,
        )
        .0
    }

    pub(super) fn tie_break_leaf_u64_in_register(
        slice: &mut [(u64, u32)],
        tmp: &mut [(u64, u32)],
        hist: &mut [u16],
        shift: u32,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        if shift == 0 || shift >= 64 || slice.len() <= 1 {
            return;
        }
        let len = slice.len();
        let mut s = 0_usize;
        while s < len {
            let hi = slice[s].0 >> shift;
            let mut e = s + 1;
            while e < len && (slice[e].0 >> shift) == hi {
                e += 1;
            }
            let grp_len = e - s;
            if grp_len == 2 {
                if slice[s].0 > slice[s + 1].0 {
                    slice.swap(s, s + 1);
                }
            } else if grp_len > 2 {
                if grp_len <= 512 || tmp.len() < grp_len || hist.len() < SAMPLE_SORT_RADIX_HIST_LEN
                {
                    slice[s..e].sort_unstable_by_key(|&(k, _)| k);
                } else {
                    let first_k = slice[s].0;
                    let mut or_diff = 0_u64;
                    for &(k, _) in &slice[s + 1..e] {
                        or_diff |= k ^ first_k;
                    }
                    if or_diff != 0 {
                        let (in_src, _fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
                            &mut slice[s..e],
                            &mut tmp[..grp_len],
                            hist,
                            or_diff,
                            0,
                            #[cfg(test)]
                            stats.as_deref_mut(),
                        );
                        if !in_src {
                            slice[s..e].copy_from_slice(&tmp[..grp_len]);
                        }
                    }
                }
            }
            s = e;
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn gather_16lanes_into_leaf(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        mut key_of: impl FnMut(&MarkPairNode) -> u64,
    ) -> u64 {
        let max_node = arena.len().saturating_sub(1);
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut w = 0_usize;
        let mut or_keys = 0_u64;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            let mut keys = [0_u64; 16];
            for k in 0..16 {
                let node = &arena[(c[k] as usize).min(max_node)];
                nexts[k] = node.avl_left;
                let key = key_of(node);
                keys[k] = key;
                or_keys |= key;
            }
            let dst = &mut slice[w..w + 16];
            for k in 0..16 {
                dst[k] = (keys[k], c[k]);
            }
            w += 16;
            c = nexts;
        }
        for &cur in &c[..rem] {
            let key = key_of(&arena[(cur as usize).min(max_node)]);
            or_keys |= key;
            slice[w] = (key, cur);
            w += 1;
        }
        debug_assert_eq!(w, cnt);
        or_keys
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_16lanes_wide_pair_packed(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        base_hi: u64,
        hi_shift: u32,
        min_idx: u128,
        idx_bits: u32,
    ) -> (u64, bool) {
        let max_node = arena.len().saturating_sub(1);
        let q = cnt >> 4;
        let rem = cnt & 15;
        let mut c: [u32; 16] = [
            lanes[0], lanes[1], lanes[2], lanes[3], lanes[4], lanes[5], lanes[6], lanes[7],
            lanes[8], lanes[9], lanes[10], lanes[11], lanes[12], lanes[13], lanes[14], lanes[15],
        ];
        let mut seen_mask = 0_u64;
        let mut seen_mark = [0_u128; 64];
        let mut mark_collision = false;
        let mut w = 0_usize;
        let mut or_keys = 0_u64;
        for _ in 0..q {
            let mut nexts = [0_u32; 16];
            let mut keys = [0_u64; 16];
            for k in 0..16 {
                let node = &arena[(c[k] as usize).min(max_node)];
                nexts[k] = node.avl_left;
                let top_k = ((((node.mark >> 64) as u64) - base_hi) >> hi_shift).min(63);
                let slot = top_k as usize;
                let bit = 1_u64 << slot;
                if (seen_mask & bit) == 0 {
                    seen_mask |= bit;
                    seen_mark[slot] = node.mark;
                } else if seen_mark[slot] != node.mark {
                    mark_collision = true;
                }
                let key = (top_k << idx_bits) | ((node.index - min_idx) as u64);
                keys[k] = key;
                or_keys |= key;
            }
            let dst = &mut slice[w..w + 16];
            for k in 0..16 {
                dst[k] = (keys[k], c[k]);
            }
            w += 16;
            c = nexts;
        }
        for &cur in &c[..rem] {
            let node = &arena[(cur as usize).min(max_node)];
            let top_k = ((((node.mark >> 64) as u64) - base_hi) >> hi_shift).min(63);
            let slot = top_k as usize;
            let bit = 1_u64 << slot;
            if (seen_mask & bit) == 0 {
                seen_mask |= bit;
                seen_mark[slot] = node.mark;
            } else if seen_mark[slot] != node.mark {
                mark_collision = true;
            }
            let key = (top_k << idx_bits) | ((node.index - min_idx) as u64);
            or_keys |= key;
            slice[w] = (key, cur);
            w += 1;
        }
        debug_assert_eq!(w, cnt);
        (or_keys, mark_collision)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_single_u64<const BY_MARK: bool>(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        base: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            let raw = if BY_MARK { node.mark } else { node.index };
            (raw - base) as u64
        });
        let shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_wide_idx(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let shift = (128 - idx_span.leading_zeros()).saturating_sub(40);
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.index - min_idx) >> shift) as u64
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if shift > 0 && sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            Self::tie_break_leaf_u64_index(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_hi64_mark_only(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let base_hi = (min_mark >> 64) as u64;
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.mark >> 64) as u64) - base_hi
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            let tie_min = (min_mark >> 64) << 64;
            let tie_span = max_mark - tie_min;
            Self::tie_break_leaf_u64_full(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                tie_min,
                tie_span,
                64,
                true,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_packed_u8_u32(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        min_idx: u128,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            (((node.mark - min_mark) as u64) << 32) | ((node.index - min_idx) as u64)
        });
        Self::radix_sort_u64_pair_slice_flag(slice, tmp_slice, radix_hist, or_keys)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_mark_u64_tie_idx(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            (node.mark - min_mark) as u64
        });
        let shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        Self::tie_break_leaf_u64_index(
            arena,
            sorted,
            scratch_tmp,
            radix_hist,
            min_idx,
            idx_span,
            0,
            #[cfg(test)]
            stats,
        );
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_hi64_pair(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let base_hi = (min_mark >> 64) as u64;
        let hi_span = ((max_mark >> 64) as u64).saturating_sub(base_hi);
        let hi_bits = 64 - hi_span.leading_zeros();
        let hi_shift = hi_bits.saturating_sub(6);
        let (packed_ok, or_keys) = if idx_span <= ((1_u128 << 56) - 1) {
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            let (packed_or, mark_collision) = Self::gather_16lanes_wide_pair_packed(
                arena, lanes, cnt, slice, base_hi, hi_shift, min_idx, idx_bits,
            );
            if !mark_collision {
                (true, packed_or)
            } else {
                let max_node = arena.len().saturating_sub(1);
                let mut mark_or = 0_u64;
                for slot in slice.iter_mut() {
                    let k = ((arena[(slot.1 as usize).min(max_node)].mark >> 64) as u64) - base_hi;
                    slot.0 = k;
                    mark_or |= k;
                }
                (false, mark_or)
            }
        } else {
            let mark_or = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
                ((node.mark >> 64) as u64) - base_hi
            });
            (false, mark_or)
        };
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if !packed_ok && sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            let tie_min = (min_mark >> 64) << 64;
            let tie_span = max_mark - tie_min;
            Self::tie_break_leaf_u64_full(
                arena,
                sorted,
                scratch_tmp,
                radix_hist,
                tie_min,
                tie_span,
                64,
                false,
                min_idx,
                idx_span,
                0,
                #[cfg(test)]
                stats,
            );
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_shifted_mark(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        slice: &mut [(u64, u32)],
        tmp_slice: &mut [(u64, u32)],
        radix_hist: &mut [u16],
        min_mark: u128,
        mark_span: u128,
        mark_only: bool,
        min_idx: u128,
        idx_span: u128,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> bool {
        let shift = (128 - mark_span.leading_zeros()).saturating_sub(40);
        let or_keys = Self::gather_16lanes_into_leaf(arena, lanes, cnt, slice, |node| {
            ((node.mark - min_mark) >> shift) as u64
        });
        let radix_shift = (64 - or_keys.leading_zeros()).saturating_sub(32);
        let (in_src, fully_sorted) = Self::radix_sort_u64_pair_slice_shifted(
            slice,
            tmp_slice,
            radix_hist,
            or_keys,
            radix_shift,
            #[cfg(test)]
            stats.as_deref_mut(),
        );
        let (sorted, scratch_tmp) = if in_src {
            (slice, tmp_slice)
        } else {
            (tmp_slice, slice)
        };
        if radix_shift > 0 && !fully_sorted {
            Self::tie_break_leaf_u64_in_register(
                sorted,
                scratch_tmp,
                radix_hist,
                radix_shift,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
        if sorted.windows(2).any(|w| w[0].0 == w[1].0) {
            if !mark_only && shift == 0 {
                Self::tie_break_leaf_u64_index(
                    arena,
                    sorted,
                    scratch_tmp,
                    radix_hist,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            } else if shift > 0 {
                Self::tie_break_leaf_u64_full(
                    arena,
                    sorted,
                    scratch_tmp,
                    radix_hist,
                    min_mark,
                    mark_span,
                    shift,
                    mark_only,
                    min_idx,
                    idx_span,
                    0,
                    #[cfg(test)]
                    stats,
                );
            }
        }
        in_src
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn gather_lanes_leaf_u64(
        arena: &[MarkPairNode],
        lanes: &[u32],
        cnt: usize,
        out: &mut [u32],
        leaf: &mut Vec<(u64, u32)>,
        leaf_tmp: &mut Vec<(u64, u32)>,
        radix_hist: &mut [u16],
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = out.len();
        if leaf.len() < len {
            leaf.resize(len, (0, 0));
        }
        if leaf_tmp.len() < len {
            leaf_tmp.resize(len, (0, 0));
        }
        let slice = &mut leaf[..len];
        let tmp_slice = &mut leaf_tmp[..len];
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;

        let in_src = if mark_span == 0 {
            if idx_span <= u64::MAX as u128 {
                Self::gather_lanes_leaf_single_u64::<false>(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_idx,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::gather_lanes_leaf_wide_idx(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            }
        } else if idx_span == 0 || all_index_eq_mark {
            if mark_span <= u64::MAX as u128 {
                Self::gather_lanes_leaf_single_u64::<true>(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    #[cfg(test)]
                    stats,
                )
            } else if (mark_span >> 96) != 0 {
                Self::gather_lanes_leaf_hi64_mark_only(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    max_mark,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            } else {
                Self::gather_lanes_leaf_shifted_mark(
                    arena,
                    lanes,
                    cnt,
                    slice,
                    tmp_slice,
                    radix_hist,
                    min_mark,
                    mark_span,
                    true,
                    min_idx,
                    idx_span,
                    #[cfg(test)]
                    stats,
                )
            }
        } else if mark_span <= 255 && idx_span <= u32::MAX as u128 {
            Self::gather_lanes_leaf_packed_u8_u32(
                arena, lanes, cnt, slice, tmp_slice, radix_hist, min_mark, min_idx,
            )
        } else if mark_span <= u64::MAX as u128 {
            Self::gather_lanes_leaf_mark_u64_tie_idx(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else if (mark_span >> 96) != 0 {
            Self::gather_lanes_leaf_hi64_pair(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                max_mark,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        } else {
            Self::gather_lanes_leaf_shifted_mark(
                arena,
                lanes,
                cnt,
                slice,
                tmp_slice,
                radix_hist,
                min_mark,
                mark_span,
                false,
                min_idx,
                idx_span,
                #[cfg(test)]
                stats,
            )
        };
        let final_slice: &[(u64, u32)] = if in_src { slice } else { tmp_slice };
        for (dst, &(_, idx)) in out.iter_mut().zip(final_slice.iter()) {
            *dst = idx;
        }
    }

    #[inline]
    pub(super) fn sample_sort_mix64(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_sample_sort_bucket(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        can_push_pending: bool,
        b: usize,
        b_lo: usize,
        b_hi: usize,
        n: usize,
        lo_m: u128,
        hi_m: u128,
        b_min_idx: u128,
        b_max_idx: u128,
        next_depth: u8,
        max_depth: u8,
        range_retried: bool,
        range_force_msd: bool,
        all_index_eq_mark: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) -> Option<SampleSortPendingRange> {
        let len = b_hi - b_lo;
        let out = &mut buf[b_lo..b_hi];
        let lane_base = b << 4;

        if len == 1 {
            out[0] = scratch.heads_16[lane_base];
            return None;
        }
        if len == 2 {
            let i0 = scratch.heads_16[lane_base];
            let i1 = scratch.heads_16[lane_base + 1];
            let a = &arena[i0 as usize];
            let b_node = &arena[i1 as usize];
            if (a.mark, a.index) <= (b_node.mark, b_node.index) {
                out[0] = i0;
                out[1] = i1;
            } else {
                out[0] = i1;
                out[1] = i0;
            }
            return None;
        }
        if len <= 32 {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            Self::sort_small_mark_pairs_slice(arena, out);
            return None;
        }
        if lo_m == hi_m && b_min_idx == b_max_idx {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            return None;
        }
        if len <= SAMPLE_SORT_LEAF_U64_CAP {
            Self::gather_lanes_leaf_u64(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
                &mut scratch.leaf_u64,
                &mut scratch.leaf_u64_tmp,
                &mut scratch.radix_hist,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                all_index_eq_mark,
                #[cfg(test)]
                stats,
            );
            None
        } else {
            Self::drain_lanes_into_slice(
                arena,
                &scratch.heads_16[lane_base..lane_base + 16],
                len,
                out,
            );
            let skewed = len > (n >> 1);
            if (skewed && range_retried) || next_depth >= max_depth || !can_push_pending {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.guard_triggers += 1;
                    st.max_depth_seen = st.max_depth_seen.max(next_depth);
                }
                if !range_force_msd && next_depth < max_depth && can_push_pending {
                    Some(SampleSortPendingRange {
                        lo: b_lo,
                        hi: b_hi,
                        min_mark: lo_m,
                        max_mark: hi_m,
                        min_idx: b_min_idx,
                        max_idx: b_max_idx,
                        depth: next_depth,
                        retried: false,
                        force_msd: true,
                    })
                } else {
                    Self::sort_small_mark_pairs_slice(arena, out);
                    None
                }
            } else {
                Some(SampleSortPendingRange {
                    lo: b_lo,
                    hi: b_hi,
                    min_mark: lo_m,
                    max_mark: hi_m,
                    min_idx: b_min_idx,
                    max_idx: b_max_idx,
                    depth: next_depth,
                    retried: skewed,
                    force_msd: false,
                })
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_mark_pairs(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) {
        Self::sample_sort_mark_pairs_entry(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            #[cfg(test)]
            None,
        );
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_mark_pairs_with_stats(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> SampleSortTestStats {
        let mut stats = SampleSortTestStats::default();
        Self::sample_sort_mark_pairs_entry(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            Some(&mut stats),
        );
        stats
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_mark_pairs_entry(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let d = buf.len();
        if d <= 1 {
            return;
        }
        if d == 2 {
            Self::sort_2_mark_pairs_slice(arena, buf);
            return;
        }
        if d <= 64 {
            Self::sort_small_mark_pairs_slice(arena, buf);
            return;
        }
        if min_mark == max_mark && min_index == max_index {
            return;
        }
        if d <= SAMPLE_SORT_LEAF_U64_CAP {
            scratch.ensure_leaf_u64(d);
            Self::sort_leaf_u64_with_tmp(
                arena,
                buf,
                &mut scratch.leaf_u64,
                &mut scratch.leaf_u64_tmp,
                &mut scratch.radix_hist,
                min_mark,
                max_mark,
                min_index,
                max_index,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
            return;
        }
        let mark_span = max_mark - min_mark;
        let dense_shift_fast = mark_span > 0
            && mark_span <= (d as u128).saturating_mul(4)
            && mark_span <= u64::MAX as u128;
        if d <= 12_288 && !dense_shift_fast && mark_span <= u64::MAX as u128 {
            scratch.ensure_full_reserved();
            if scratch.leaf_u64.len() < SAMPLE_SORT_LEAF_U64_CAP {
                scratch.leaf_u64.resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
            }
            if scratch.leaf_u64_tmp.len() < SAMPLE_SORT_LEAF_U64_CAP {
                scratch
                    .leaf_u64_tmp
                    .resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
            }
            if scratch.radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
                scratch.radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
            }
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.medium_3way_leaf_hits += 1;
            }
            Self::sort_medium_3way_leaf(
                arena,
                buf,
                scratch,
                &(min_mark, max_mark, min_index, max_index, all_index_eq_mark),
                #[cfg(test)]
                stats,
            );
            return;
        }

        Self::sample_sort_mark_pairs_multibucket(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
            #[cfg(test)]
            stats,
        );
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_dense_shift_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let span = range.max_mark - range.min_mark;
        let span_u64 = span as u64;
        let shift = (64 - span_u64.leading_zeros()).saturating_sub(8);
        let num_buckets = ((span_u64 >> shift) as usize) + 1;
        #[cfg(test)]
        if range.depth == 0
            && let Some(st) = stats.as_deref_mut()
            && st.first_pass_buckets == 0
        {
            st.first_pass_buckets = num_buckets;
        }
        let base = range.min_mark;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let sub = &mut buf[sub_lo..sub_hi];
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let b = (((node.mark - base) as u64) >> shift) as usize;
            let c = scratch.counts[b];
            scratch.counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = scratch.heads_16[lane];
            scratch.heads_16[lane] = idx;
        }

        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let lo_off = (b as u128) << shift;
            let hi_off = if shift == 0 {
                lo_off
            } else {
                lo_off | ((1_u128 << shift) - 1)
            };
            let lo_m = base + lo_off;
            let hi_m = base + hi_off.min(span);
            let (b_min_idx, b_max_idx) = if all_index_eq_mark {
                (lo_m, hi_m)
            } else {
                (range.min_idx, range.max_idx)
            };
            if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                range.retried,
                range.force_msd,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_msd_drain_skewed(
        arena: &[MarkPairNode],
        out: &mut [u32],
        lanes: &[u32],
        b_lo: usize,
        b_hi: usize,
        next_depth: u8,
        max_depth: u8,
        pending: &mut Vec<SampleSortPendingRange>,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let len = out.len();
        Self::drain_lanes_into_slice(arena, lanes, len, out);
        if next_depth < max_depth && pending.len() < SAMPLE_SORT_PENDING_CAP {
            let first = &arena[out[0] as usize];
            let (mut mm, mut xm, mut mi, mut xi) =
                (first.mark, first.mark, first.index, first.index);
            for &idx in out.iter().skip(1) {
                let node = &arena[idx as usize];
                mm = mm.min(node.mark);
                xm = xm.max(node.mark);
                mi = mi.min(node.index);
                xi = xi.max(node.index);
            }
            if mm != xm || mi != xi {
                pending.push(SampleSortPendingRange {
                    lo: b_lo,
                    hi: b_hi,
                    min_mark: mm,
                    max_mark: xm,
                    min_idx: mi,
                    max_idx: xi,
                    depth: next_depth,
                    retried: false,
                    force_msd: false,
                });
            }
        } else {
            #[cfg(test)]
            if let Some(st) = stats {
                st.guard_triggers += 1;
                st.max_depth_seen = st.max_depth_seen.max(next_depth);
            }
            Self::sort_small_mark_pairs_slice(arena, out);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_msd_shift_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let mark_span = range.max_mark - range.min_mark;
        let use_mark = mark_span > 0;
        let (base, span) = if use_mark {
            (range.min_mark, mark_span)
        } else {
            (range.min_idx, range.max_idx - range.min_idx)
        };
        if span == 0 {
            return;
        }
        let shift = (128 - span.leading_zeros()).saturating_sub(8);
        let num_buckets = ((span >> shift) as usize) + 1;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let sub = &mut buf[sub_lo..sub_hi];
        for &idx in sub.iter() {
            let node = &mut arena[idx as usize];
            let val = if use_mark { node.mark } else { node.index };
            let b = ((val - base) >> shift) as usize;
            let c = scratch.counts[b];
            scratch.counts[b] = c + 1;
            let lane = (b << 4) | ((c as usize) & 15);
            node.avl_left = scratch.heads_16[lane];
            scratch.heads_16[lane] = idx;
        }

        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let lo_off = (b as u128) << shift;
            let hi_off = if shift == 0 {
                lo_off
            } else {
                lo_off | ((1_u128 << shift) - 1)
            };
            let lo_val = base + lo_off;
            let hi_val = base + hi_off.min(span);
            let (lo_m, hi_m, b_min_idx, b_max_idx) = if use_mark {
                let (mi, xi) = if all_index_eq_mark {
                    (lo_val, hi_val)
                } else {
                    (range.min_idx, range.max_idx)
                };
                (lo_val, hi_val, mi, xi)
            } else {
                (range.min_mark, range.max_mark, lo_val, hi_val)
            };

            if len > SAMPLE_SORT_LEAF_U64_CAP && len > (n >> 1) {
                let lane_base = b << 4;
                Self::sample_sort_msd_drain_skewed(
                    arena,
                    &mut buf[b_lo..b_hi],
                    &scratch.heads_16[lane_base..lane_base + 16],
                    b_lo,
                    b_hi,
                    next_depth,
                    max_depth,
                    &mut scratch.pending,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
            } else if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                false,
                true,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    pub(super) const fn sample_sort_target_buckets(
        n: usize,
        _mark_span: u128,
        _idx_span: u128,
    ) -> usize {
        if n <= 12_288 {
            2
        } else if n <= 16_384 {
            4
        } else {
            let b = n.div_ceil(2_048).div_ceil(8).saturating_mul(8);
            if b < 8 {
                8
            } else if b > SAMPLE_SORT_BUCKETS {
                SAMPLE_SORT_BUCKETS
            } else {
                b
            }
        }
    }

    #[cfg(test)]
    #[inline(never)]
    pub(super) fn sample_sort_choose_splitters(
        arena: &[MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        sub_lo: usize,
        range: &SampleSortPendingRange,
    ) -> usize {
        Self::sample_sort_choose_splitters_impl(
            arena,
            sub,
            scratch,
            sub_lo,
            range,
            range.min_idx != range.max_idx,
            None,
        )
    }

    #[inline(never)]
    pub(super) fn sample_sort_choose_splitters_impl(
        arena: &[MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        sub_lo: usize,
        range: &SampleSortPendingRange,
        index_varies: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) -> usize {
        let n = sub.len();
        let target_buckets = Self::sample_sort_target_buckets(
            n,
            range.max_mark.saturating_sub(range.min_mark),
            range.max_idx.saturating_sub(range.min_idx),
        );
        let mut s = n.min(target_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
        scratch.samples.clear();
        let retry_salt = if range.retried {
            0x9E37_79B9_7F4A_7C15_u64
        } else {
            0
        };
        let seed: u64 = (n as u64)
            ^ (sub_lo as u64).rotate_left(17)
            ^ (range.depth as u64).rotate_left(33)
            ^ (range.min_mark as u64).rotate_left(7)
            ^ (range.max_mark as u64).rotate_left(41)
            ^ scratch.seed_counter.rotate_left(23)
            ^ scratch.seed_salt.rotate_left(13)
            ^ retry_salt;
        for i in 0..s {
            let pos = (((Self::sample_sort_mix64(seed.wrapping_add(i as u64)) as u128)
                * (n as u128))
                >> 64) as usize;
            let node = &arena[sub[pos] as usize];
            scratch.samples.push((node.mark, node.index));
        }
        scratch.samples.sort_unstable();

        let distinct_marks = if scratch.samples.is_empty() {
            0
        } else {
            1 + scratch
                .samples
                .windows(2)
                .filter(|w| w[0].0 < w[1].0)
                .count()
        };
        // For wide-mark (`> u64::MAX`) inputs in `8,193..=12,288` (`target_buckets == 2`) whose
        // samples all fall within a `<= u64::MAX` cluster (outlier shapes such as outl20/outl30),
        // routing via 4 Eytzinger buckets matches `12,289..=16,384` and isolates the outlier to 1/4
        // of the input without perturbing wide-uniform `wide_u128` 8,192->8,193 parity (#226 / R27-03).
        let mut effective_buckets = target_buckets;
        let mark_span = range.max_mark.saturating_sub(range.min_mark);
        let sample_mark_span = if s >= 2 {
            scratch.samples[s - 1].0 - scratch.samples[0].0
        } else {
            0
        };
        if target_buckets == 2
            && mark_span > u64::MAX as u128
            && distinct_marks >= 2
            && sample_mark_span <= u64::MAX as u128
        {
            effective_buckets = 4;
        } else if index_varies
            && distinct_marks <= target_buckets
            && target_buckets < SAMPLE_SORT_BUCKETS
        {
            let idx_span = range.max_idx.saturating_sub(range.min_idx);
            let mark_bits = if mark_span == 0 {
                0
            } else {
                128 - mark_span.leading_zeros()
            };
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            if mark_bits + idx_bits <= 64 {
                effective_buckets = n
                    .div_ceil(512)
                    .next_power_of_two()
                    .clamp(target_buckets, SAMPLE_SORT_BUCKETS);
            }
        }
        let s2 = n.min(effective_buckets.saturating_mul(8).min(SAMPLE_SORT_SAMPLES));
        if s2 > s {
            for i in s..s2 {
                let pos = (((Self::sample_sort_mix64(seed.wrapping_add(i as u64)) as u128)
                    * (n as u128))
                    >> 64) as usize;
                let node = &arena[sub[pos] as usize];
                scratch.samples.push((node.mark, node.index));
            }
            s = s2;
            scratch.samples.sort_unstable();
        }

        scratch.sorted_splitters.clear();
        let nudge_mark_ties = index_varies
            && effective_buckets >= 4
            && distinct_marks >= effective_buckets + (effective_buckets >> 1);
        let max_nudge = (s / effective_buckets).max(1);
        for j in 1..effective_buckets {
            let orig_pos = (j * s) / effective_buckets;
            let mut pos = orig_pos;
            if nudge_mark_ties && let Some(&prev) = scratch.sorted_splitters.last() {
                while pos + 1 < s
                    && (pos - orig_pos) < max_nudge
                    && scratch.samples[pos].0 == prev.0
                {
                    pos += 1;
                }
                #[cfg(test)]
                if pos != orig_pos
                    && let Some(st) = stats.as_deref_mut()
                {
                    st.mark_tie_nudge_hits += 1;
                }
            }
            let cand = scratch.samples[pos];
            if scratch
                .sorted_splitters
                .last()
                .is_none_or(|&prev| cand > prev)
            {
                scratch.sorted_splitters.push(cand);
            }
        }
        scratch.sorted_splitters.len()
    }

    #[inline(never)]
    pub(super) fn sample_sort_classify_partition_point(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        splitters: &[(u128, u128)],
        counts: &mut [u32],
        heads_16: &mut [u32],
        index_varies: bool,
    ) {
        if !index_varies {
            for &idx in sub.iter() {
                let node = &mut arena[idx as usize];
                let key = node.mark;
                let b = splitters.partition_point(|s| s.0 <= key);
                let c = counts[b];
                counts[b] = c + 1;
                let lane = (b << 4) | ((c as usize) & 15);
                node.avl_left = heads_16[lane];
                heads_16[lane] = idx;
            }
        } else {
            for &idx in sub.iter() {
                let node = &mut arena[idx as usize];
                let key = (node.mark, node.index);
                let b = splitters.partition_point(|&s| s <= key);
                let c = counts[b];
                counts[b] = c + 1;
                let lane = (b << 4) | ((c as usize) & 15);
                node.avl_left = heads_16[lane];
                heads_16[lane] = idx;
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_classify_pass(
        arena: &mut [MarkPairNode],
        sub: &[u32],
        scratch: &mut MaterializeSortScratch,
        k: usize,
        min_mark: u128,
        max_mark: u128,
        min_idx: u128,
        max_idx: u128,
        index_varies: bool,
        classify_mark_only: bool,
        use_hi64_splitters: bool,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let num_buckets = k + 1;
        scratch.counts[..num_buckets].fill(0);
        scratch.heads_16[..(num_buckets * SAMPLE_SORT_LANES)].fill(EMPTY_NODE);

        let splitters = &scratch.sorted_splitters[..k];
        let pow2_buckets = num_buckets.next_power_of_two();
        let h = pow2_buckets.trailing_zeros();
        let is_padded = k < pow2_buckets - 1;
        let mark_span = max_mark - min_mark;
        let idx_span = max_idx - min_idx;
        if classify_mark_only {
            if use_hi64_splitters {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (s.0 >> 64) as u64,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark >> 64) as u64,
                );
            } else if mark_span <= u64::MAX as u128 && (!is_padded || mark_span < u64::MAX as u128)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                let base = min_mark;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (s.0 - base) as u64,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark - base) as u64,
                );
            } else if !is_padded || max_mark < u128::MAX {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u128,
                    h,
                    u128::MAX,
                    |s| s.0,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u128,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| node.mark,
                );
            } else {
                Self::sample_sort_classify_partition_point(
                    arena,
                    sub,
                    splitters,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    false,
                );
            }
        } else if mark_span == 0
            && idx_span <= u64::MAX as u128
            && (!is_padded || idx_span < u64::MAX as u128)
        {
            #[cfg(test)]
            if let Some(st) = stats {
                st.eytzinger_u64_hits += 1;
            }
            let base_i = min_idx;
            Self::build_eytzinger_pow2_with(
                splitters,
                &mut scratch.eytzinger_u64,
                h,
                u64::MAX,
                |s| (s.1 - base_i) as u64,
            );
            Self::eytzinger_classify_pow2(
                arena,
                sub,
                &scratch.eytzinger_u64,
                &mut scratch.counts,
                &mut scratch.heads_16,
                h,
                |node| (node.index - base_i) as u64,
            );
        } else {
            let mark_bits = if mark_span == 0 {
                0
            } else {
                128 - mark_span.leading_zeros()
            };
            let idx_bits = if idx_span == 0 {
                0
            } else {
                128 - idx_span.leading_zeros()
            };
            if mark_span > 0
                && mark_bits + idx_bits <= 64
                && (!is_padded
                    || mark_bits + idx_bits < 64
                    || (((mark_span as u64) << idx_bits) | (idx_span as u64)) < u64::MAX)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u64_hits += 1;
                }
                let base_m = min_mark;
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u64,
                    h,
                    u64::MAX,
                    |s| (((s.0 - base_m) as u64) << idx_bits) | ((s.1 - base_i) as u64),
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u64,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| {
                        (((node.mark - base_m) as u64) << idx_bits) | ((node.index - base_i) as u64)
                    },
                );
            } else if mark_span > 0
                && mark_bits + idx_bits <= 128
                && (!is_padded
                    || mark_bits + idx_bits < 128
                    || ((mark_span << idx_bits) | idx_span) < u128::MAX)
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_hits += 1;
                }
                let base_m = min_mark;
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_u128,
                    h,
                    u128::MAX,
                    |s| ((s.0 - base_m) << idx_bits) | (s.1 - base_i),
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_u128,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| ((node.mark - base_m) << idx_bits) | (node.index - base_i),
                );
            } else if idx_span <= u64::MAX as u128 && (!is_padded || idx_span < u64::MAX as u128) {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_pair_hits += 1;
                }
                let base_i = min_idx;
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_pair,
                    h,
                    (u128::MAX, u64::MAX as u128),
                    |s| (s.0, s.1 - base_i),
                );
                Self::eytzinger_classify_u128_u64_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_pair,
                    base_i,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                );
            } else if !is_padded || max_mark < u128::MAX || max_idx < u128::MAX {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.eytzinger_u128_pair_hits += 1;
                }
                Self::build_eytzinger_pow2_with(
                    splitters,
                    &mut scratch.eytzinger_pair,
                    h,
                    (u128::MAX, u128::MAX),
                    |s| s,
                );
                Self::eytzinger_classify_pow2(
                    arena,
                    sub,
                    &scratch.eytzinger_pair,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    h,
                    |node| (node.mark, node.index),
                );
            } else {
                Self::sample_sort_classify_partition_point(
                    arena,
                    sub,
                    splitters,
                    &mut scratch.counts,
                    &mut scratch.heads_16,
                    index_varies,
                );
            }
        }
    }

    #[inline(never)]
    pub(super) fn prepare_multibucket_scratch(
        scratch: &mut MaterializeSortScratch,
        d: usize,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
    ) -> u8 {
        scratch.ensure_full_reserved();
        scratch.seed_counter = scratch.seed_counter.wrapping_add(1);

        if scratch.leaf_u64.len() < SAMPLE_SORT_LEAF_U64_CAP {
            scratch.leaf_u64.resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
        }
        if scratch.leaf_u64_tmp.len() < SAMPLE_SORT_LEAF_U64_CAP {
            scratch
                .leaf_u64_tmp
                .resize(SAMPLE_SORT_LEAF_U64_CAP, (0, 0));
        }
        if scratch.radix_hist.len() < SAMPLE_SORT_RADIX_HIST_LEN {
            scratch.radix_hist.resize(SAMPLE_SORT_RADIX_HIST_LEN, 0);
        }
        scratch.counts.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.heads_16.resize(SAMPLE_SORT_HEADS_LEN, EMPTY_NODE);
        scratch.eytzinger_u64.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.eytzinger_u128.resize(SAMPLE_SORT_BUCKETS, 0);
        scratch.eytzinger_pair.resize(SAMPLE_SORT_BUCKETS, (0, 0));

        let max_depth: u8 = ((usize::BITS - d.leading_zeros()).div_ceil(4) + 2) as u8;
        scratch.pending.clear();
        scratch.pending.push(SampleSortPendingRange {
            lo: 0,
            hi: d,
            min_mark,
            max_mark,
            min_idx: min_index,
            max_idx: max_index,
            depth: 0,
            retried: false,
            force_msd: false,
        });
        max_depth
    }

    #[inline(never)]
    pub(super) fn sample_sort_pivot_partition_range(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        max_depth: u8,
        #[cfg(test)] stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let pivot = scratch.sorted_splitters[0];
        let sub = &mut buf[sub_lo..sub_hi];
        let mut eq_end = 0_usize;
        for i in 0..n {
            let node = &arena[sub[i] as usize];
            if (node.mark, node.index) <= pivot {
                sub.swap(i, eq_end);
                eq_end += 1;
            }
        }
        let rem = n - eq_end;
        if rem > 1 {
            let rem_lo = sub_lo + eq_end;
            let next_depth = range.depth.saturating_add(1);
            let rem_skewed = rem > n - (n >> 2);
            if (rem_skewed && range.retried)
                || next_depth >= max_depth
                || scratch.pending.len() >= SAMPLE_SORT_PENDING_CAP
            {
                #[cfg(test)]
                if let Some(st) = stats {
                    st.guard_triggers += 1;
                    st.max_depth_seen = st.max_depth_seen.max(next_depth);
                }
                if !range.force_msd
                    && next_depth < max_depth
                    && scratch.pending.len() < SAMPLE_SORT_PENDING_CAP
                {
                    scratch.pending.push(SampleSortPendingRange {
                        lo: rem_lo,
                        hi: sub_hi,
                        min_mark: range.min_mark,
                        max_mark: range.max_mark,
                        min_idx: range.min_idx,
                        max_idx: range.max_idx,
                        depth: next_depth,
                        retried: false,
                        force_msd: true,
                    });
                } else {
                    Self::sort_small_mark_pairs_slice(arena, &mut buf[rem_lo..sub_hi]);
                }
            } else {
                scratch.pending.push(SampleSortPendingRange {
                    lo: rem_lo,
                    hi: sub_hi,
                    min_mark: range.min_mark,
                    max_mark: range.max_mark,
                    min_idx: range.min_idx,
                    max_idx: range.max_idx,
                    depth: next_depth,
                    retried: rem_skewed,
                    force_msd: false,
                });
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_splitter_partition_pass(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        range: SampleSortPendingRange,
        k: usize,
        index_varies: bool,
        max_depth: u8,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let sub_lo = range.lo;
        let sub_hi = range.hi;
        let n = sub_hi - sub_lo;
        let mark_span = range.max_mark - range.min_mark;
        let num_buckets = k + 1;
        #[cfg(test)]
        if range.depth == 0
            && let Some(st) = stats.as_deref_mut()
            && st.first_pass_buckets == 0
        {
            st.first_pass_buckets = num_buckets;
        }
        let classify_mark_only = !index_varies
            || (k >= 2 && scratch.sorted_splitters.windows(2).all(|w| w[0].0 < w[1].0));
        let pow2_buckets = num_buckets.next_power_of_two();
        let is_padded = k < pow2_buckets - 1;
        let use_hi64_splitters = classify_mark_only
            && mark_span > u64::MAX as u128
            && (!is_padded || (range.max_mark >> 64) < u64::MAX as u128)
            && (scratch.sorted_splitters[0].0 >> 64) > (range.min_mark >> 64)
            && scratch.sorted_splitters[..k]
                .windows(2)
                .all(|w| (w[0].0 >> 64) < (w[1].0 >> 64));
        if use_hi64_splitters {
            for s in &mut scratch.sorted_splitters[..k] {
                s.0 = (s.0 >> 64) << 64;
                s.1 = range.min_idx;
            }
        }

        Self::sample_sort_classify_pass(
            arena,
            &buf[sub_lo..sub_hi],
            scratch,
            k,
            range.min_mark,
            range.max_mark,
            range.min_idx,
            range.max_idx,
            index_varies,
            classify_mark_only,
            use_hi64_splitters,
            #[cfg(test)]
            stats.as_deref_mut(),
        );

        // Pass 2: 16-way parallel gather directly into L2-local leaf buffers or drain to buf.
        let next_depth = range.depth.saturating_add(1);
        let mut write_pos = sub_lo;
        for b in 0..num_buckets {
            let len = scratch.counts[b] as usize;
            if len == 0 {
                continue;
            }
            let b_lo = write_pos;
            let b_hi = write_pos + len;
            write_pos = b_hi;
            let (lo_m, lo_i) = if b == 0 {
                (range.min_mark, range.min_idx)
            } else {
                scratch.sorted_splitters[b - 1]
            };
            let (hi_m, hi_i) = if b + 1 == num_buckets {
                (range.max_mark, range.max_idx)
            } else {
                scratch.sorted_splitters[b]
            };
            let (b_min_idx, b_max_idx) = if !classify_mark_only && lo_m == hi_m {
                (lo_i, hi_i)
            } else if all_index_eq_mark {
                (lo_m, hi_m)
            } else {
                (range.min_idx, range.max_idx)
            };
            if let Some(next_range) = Self::dispatch_sample_sort_bucket(
                arena,
                buf,
                scratch,
                scratch.pending.len() < SAMPLE_SORT_PENDING_CAP,
                b,
                b_lo,
                b_hi,
                n,
                lo_m,
                hi_m,
                b_min_idx,
                b_max_idx,
                next_depth,
                max_depth,
                range.retried,
                range.force_msd,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            ) {
                scratch.pending.push(next_range);
            }
        }
        debug_assert_eq!(write_pos, sub_hi);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_sort_mark_pairs_multibucket(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
        #[cfg(test)] mut stats: Option<&mut SampleSortTestStats>,
    ) {
        let d = buf.len();
        let max_depth =
            Self::prepare_multibucket_scratch(scratch, d, min_mark, max_mark, min_index, max_index);

        while let Some(range) = scratch.pending.pop() {
            #[cfg(test)]
            if let Some(st) = stats.as_deref_mut() {
                st.max_depth_seen = st.max_depth_seen.max(range.depth);
            }
            let sub_lo = range.lo;
            let sub_hi = range.hi;
            let n = sub_hi - sub_lo;
            if n <= 1 {
                continue;
            }
            if n == 2 {
                Self::sort_2_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if n <= 64 {
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if range.min_mark == range.max_mark && range.min_idx == range.max_idx {
                continue;
            }
            if range.depth >= max_depth {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.guard_triggers += 1;
                }
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if n <= SAMPLE_SORT_LEAF_U64_CAP {
                Self::sort_leaf_u64_with_tmp(
                    arena,
                    &mut buf[sub_lo..sub_hi],
                    &mut scratch.leaf_u64,
                    &mut scratch.leaf_u64_tmp,
                    &mut scratch.radix_hist,
                    range.min_mark,
                    range.max_mark,
                    range.min_idx,
                    range.max_idx,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }
            let mark_span = range.max_mark - range.min_mark;
            let index_varies = !all_index_eq_mark && range.min_idx != range.max_idx;
            let dense_shift_fast = mark_span > 0
                && mark_span <= (n as u128).saturating_mul(4)
                && mark_span <= u64::MAX as u128;
            if n <= 12_288 && !dense_shift_fast && mark_span <= u64::MAX as u128 {
                #[cfg(test)]
                if let Some(st) = stats.as_deref_mut() {
                    st.medium_3way_leaf_hits += 1;
                }
                Self::sort_medium_3way_leaf(
                    arena,
                    &mut buf[sub_lo..sub_hi],
                    scratch,
                    &(
                        range.min_mark,
                        range.max_mark,
                        range.min_idx,
                        range.max_idx,
                        all_index_eq_mark,
                    ),
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }
            if range.force_msd {
                Self::sample_sort_msd_shift_pass(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            if mark_span > 0
                && ((!index_varies || n <= 12_288)
                    && mark_span <= (n as u128).saturating_mul(4)
                    && mark_span <= u64::MAX as u128
                    || (index_varies && mark_span < SAMPLE_SORT_BUCKETS as u128))
            {
                Self::sample_sort_dense_shift_pass(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    all_index_eq_mark,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            let k = Self::sample_sort_choose_splitters_impl(
                arena,
                &buf[sub_lo..sub_hi],
                scratch,
                sub_lo,
                &range,
                index_varies,
                #[cfg(test)]
                stats.as_deref_mut(),
            );

            if k == 0 {
                Self::sort_small_mark_pairs_slice(arena, &mut buf[sub_lo..sub_hi]);
                continue;
            }
            if k == 1 && scratch.sorted_splitters[0] == (range.min_mark, range.min_idx) {
                Self::sample_sort_pivot_partition_range(
                    arena,
                    buf,
                    scratch,
                    range,
                    max_depth,
                    #[cfg(test)]
                    stats.as_deref_mut(),
                );
                continue;
            }

            Self::sample_sort_splitter_partition_pass(
                arena,
                buf,
                scratch,
                range,
                k,
                index_varies,
                max_depth,
                all_index_eq_mark,
                #[cfg(test)]
                stats.as_deref_mut(),
            );
        }
    }
}
