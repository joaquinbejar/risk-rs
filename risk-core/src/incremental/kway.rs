//! Budgeted 2..=65-way streaming run merge and disjoint-run AVL linking.

use super::avl::{StreamAvlBuilder, StreamAvlFrame};
use super::cache::IncrementalAccountCache;
use super::line_table::{EMPTY_NODE, MarkPairNode};
use super::sample_sort::{MaterializeSortScratch, SAMPLE_SORT_KWAY_HEAP_CAP};

pub(super) enum KWayMergeOutcome {
    Completed { root: u32, top: u32 },
    EarlyAbort,
    SuffixAbort { rem: usize, sub_min_mark: u128 },
}

#[derive(Clone, Copy)]
pub(super) struct DisjointRunDesc {
    pub(super) start: u32,
    pub(super) end: u32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct KWayHeapEntry {
    pub(super) mark: u128,
    pub(super) index: u128,
    pub(super) node_idx: u32,
    pub(super) run_pos: u32,
    pub(super) run_end: u32,
}

impl IncrementalAccountCache {
    #[inline(never)]
    pub(super) fn link_2way_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        split: usize,
        kway_avl: &mut StreamAvlBuilder,
    ) -> (u32, u32) {
        let d = buf.len();
        kway_avl.reset(d);
        let stack = &mut kway_avl.stack;
        let mut sp = kway_avl.sp;
        let mut cur_child = kway_avl.cur_child;
        let mut last_idx = kway_avl.last_idx;
        let mut i = 0_usize;
        let mut j = split;
        let mut n0 = buf[0];
        let mut k0 = {
            let a = &arena[n0 as usize];
            (a.mark, a.index)
        };
        let mut n1 = buf[split];
        let mut k1 = {
            let b = &arena[n1 as usize];
            (b.mark, b.index)
        };
        loop {
            if k0 <= k1 {
                StreamAvlBuilder::push_raw(
                    stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    n0,
                );
                i += 1;
                if i == split {
                    break;
                }
                n0 = buf[i];
                let a = &arena[n0 as usize];
                k0 = (a.mark, a.index);
            } else {
                StreamAvlBuilder::push_raw(
                    stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    n1,
                );
                j += 1;
                if j == d {
                    break;
                }
                n1 = buf[j];
                let b = &arena[n1 as usize];
                k1 = (b.mark, b.index);
            }
        }
        for &idx in &buf[i..split] {
            StreamAvlBuilder::push_raw(stack, &mut sp, &mut cur_child, &mut last_idx, arena, idx);
        }
        for &idx in &buf[j..d] {
            StreamAvlBuilder::push_raw(stack, &mut sp, &mut cur_child, &mut last_idx, arena, idx);
        }
        kway_avl.sp = sp;
        kway_avl.cur_child = cur_child;
        kway_avl.last_idx = last_idx;
        kway_avl.finish(arena)
    }

    #[inline(always)]
    pub(super) fn kway_sift_down(heap: &mut [KWayHeapEntry], mut idx: usize) -> usize {
        let len = heap.len();
        let item = heap[idx];
        let item_key = (item.mark, item.index);
        let mut swaps = 0_usize;
        loop {
            let left = (idx << 1) + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let mut best = left;
            if right < len
                && (heap[right].mark, heap[right].index) < (heap[left].mark, heap[left].index)
            {
                best = right;
            }
            if (heap[best].mark, heap[best].index) >= item_key {
                break;
            }
            heap[idx] = heap[best];
            idx = best;
            swaps += 1;
        }
        heap[idx] = item;
        swaps
    }

    #[cfg(test)]
    #[inline(never)]
    pub(super) fn link_kway_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
    ) -> (u32, u32) {
        let mut scratch = MaterializeSortScratch::default();
        match Self::try_link_kway_merge_into_avl(
            arena,
            buf,
            split_pos,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            false,
            false,
        ) {
            KWayMergeOutcome::Completed { root, top } => (root, top),
            KWayMergeOutcome::EarlyAbort | KWayMergeOutcome::SuffixAbort { .. } => {
                (EMPTY_NODE, EMPTY_NODE)
            }
        }
    }

    #[inline(never)]
    pub(super) fn kway_compact_remaining_runs(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        next_top_pos: u32,
        top_end: u32,
        rem: usize,
    ) -> u128 {
        let mut sub_min_mark = u128::MAX;
        if next_top_pos < top_end {
            sub_min_mark = sub_min_mark.min(arena[buf[next_top_pos as usize] as usize].mark);
        }
        for entry in heap {
            sub_min_mark = sub_min_mark.min(entry.mark);
        }
        let mut rem_runs = [(0_u32, 0_u32); SAMPLE_SORT_KWAY_HEAP_CAP];
        let mut run_count = 0_usize;
        if next_top_pos < top_end {
            rem_runs[run_count] = (next_top_pos, top_end);
            run_count += 1;
        }
        for entry in heap {
            if entry.run_pos < entry.run_end {
                rem_runs[run_count] = (entry.run_pos, entry.run_end);
                run_count += 1;
            }
        }
        for i in 1..run_count {
            let key = rem_runs[i];
            let mut j = i;
            while j > 0 && rem_runs[j - 1].0 > key.0 {
                rem_runs[j] = rem_runs[j - 1];
                j -= 1;
            }
            rem_runs[j] = key;
        }
        let mut write_pos = 0_usize;
        for &(start_u32, end_u32) in &rem_runs[..run_count] {
            let start = start_u32 as usize;
            let end = end_u32 as usize;
            let len = end - start;
            if write_pos != start {
                buf.copy_within(start..end, write_pos);
            }
            write_pos += len;
        }
        debug_assert_eq!(write_pos, rem);
        sub_min_mark
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn kway_check_window_abort(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        top_pos: u32,
        top_end: u32,
        d: usize,
        emitted: usize,
        short_total: usize,
        window: usize,
        min_abort_rem: usize,
        window_sift_swaps: usize,
        window_run_switches: usize,
        is_sparse: bool,
    ) -> Option<KWayMergeOutcome> {
        if short_total <= 512 && emitted < 1_024 {
            return None;
        }
        let rem = d - emitted;
        let heap_len = heap.len();
        if heap_len < 3 || rem <= min_abort_rem {
            return None;
        }
        let active = heap_len + 1;
        // Burst-shaped inputs (<= 16 active runs remaining with <= 12.5% of d left) finish
        // faster via k-way merge than compact + sample-sort + re-push.
        if active <= 16 && rem <= (d >> 3) {
            return None;
        }
        let max_swaps = if window_run_switches.saturating_mul(8) <= window.saturating_mul(5)
            || (active <= 8 && rem.saturating_mul(3) <= d)
        {
            // Low/moderate measured top-run switching (<= 62.5% of emits) or <= 1/3 suffix
            // remaining with <= 8 active runs beats compaction + sample-sort, except when
            // > 16 dense active runs already accumulate heavy sift work across a transition window.
            if active > 16 && !is_sparse {
                window
            } else {
                (window * 5) >> 1
            }
        } else {
            let target_x16 = if active <= 10 {
                40_usize
            } else {
                40_usize
                    .saturating_sub((active - 10).saturating_mul(3))
                    .max(12)
            };
            // On sparse lines (mark_span > 4 * d), sample sort cannot use dense_shift_fast,
            // so low-k regular interleaved runs (active <= 10 with >= 96.875% run switching,
            // e.g. teeth_5_1..teeth_9_1) keep target_x16 across all d, while unpredictable
            // randruns_5..10 keep the d-ramped allowance so R24-07 aborts still fire.
            let allow_x16 = if is_sparse
                && active <= 10
                && window_run_switches.saturating_mul(32) >= window.saturating_mul(31)
            {
                target_x16
            } else if d <= 131_072 {
                6_usize
            } else if d >= 262_144 {
                target_x16
            } else {
                let num = (d - 131_072).saturating_mul(target_x16 - 6);
                6 + (num >> 17)
            };
            (window * allow_x16) >> 4
        };
        if window_sift_swaps < max_swaps {
            return None;
        }
        let mut max_rem_run = (top_end - (top_pos + 1)) as usize;
        for entry in heap {
            max_rem_run = max_rem_run.max((entry.run_end - entry.run_pos) as usize);
        }
        if max_rem_run * 3 <= rem.saturating_mul(2) {
            if emitted <= (d >> 3) {
                return Some(KWayMergeOutcome::EarlyAbort);
            }
            let sub_min_mark =
                Self::kway_compact_remaining_runs(arena, buf, heap, top_pos + 1, top_end, rem);
            return Some(KWayMergeOutcome::SuffixAbort { rem, sub_min_mark });
        }
        None
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_link_kway_merge_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
        kway_avl: &mut StreamAvlBuilder,
        abort_enabled: bool,
        is_sparse: bool,
    ) -> KWayMergeOutcome {
        if abort_enabled {
            Self::try_link_kway_merge_into_avl_impl::<true>(
                arena, buf, split_pos, kway_heap, kway_avl, is_sparse,
            )
        } else {
            Self::try_link_kway_merge_into_avl_impl::<false>(
                arena, buf, split_pos, kway_heap, kway_avl, is_sparse,
            )
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn init_kway_merge_heap(
        arena: &[MarkPairNode],
        buf: &[u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
    ) -> (usize, usize, usize) {
        let d = buf.len();
        let k = split_pos.len() + 1;
        debug_assert!((3..=SAMPLE_SORT_KWAY_HEAP_CAP).contains(&k));
        if kway_heap.capacity() < SAMPLE_SORT_KWAY_HEAP_CAP {
            let _ =
                MaterializeSortScratch::try_reserve_exact_vec(kway_heap, SAMPLE_SORT_KWAY_HEAP_CAP);
        }
        kway_heap.clear();
        let mut prev = 0_usize;
        let mut max1 = 0_usize;
        let mut max2 = 0_usize;
        for &end_u32 in split_pos {
            let end = end_u32 as usize;
            let run_len = end - prev;
            if run_len >= max1 {
                max2 = max1;
                max1 = run_len;
            } else if run_len > max2 {
                max2 = run_len;
            }
            let node_idx = buf[prev];
            let n = &arena[node_idx as usize];
            kway_heap.push(KWayHeapEntry {
                mark: n.mark,
                index: n.index,
                node_idx,
                run_pos: prev as u32,
                run_end: end_u32,
            });
            prev = end;
        }
        {
            let run_len = d - prev;
            if run_len >= max1 {
                max2 = max1;
                max1 = run_len;
            } else if run_len > max2 {
                max2 = run_len;
            }
            let node_idx = buf[prev];
            let n = &arena[node_idx as usize];
            kway_heap.push(KWayHeapEntry {
                mark: n.mark,
                index: n.index,
                node_idx,
                run_pos: prev as u32,
                run_end: d as u32,
            });
        }
        let short_total = d - max1 - max2;
        let window: usize = if d <= 4_096 {
            if k > 16 { 32 } else { 64 }
        } else if d <= 8_192 {
            128
        } else if d <= 32_768 {
            256
        } else {
            1_024
        };
        let min_abort_rem = (d >> 3).clamp(256, 8_192);

        let heap = &mut kway_heap[..k];
        for i in (0..(k >> 1)).rev() {
            let _ = Self::kway_sift_down(heap, i);
        }
        (short_total, window, min_abort_rem)
    }

    #[cfg(debug_assertions)]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn kway_check_and_save_abort(
        arena: &[MarkPairNode],
        buf: &mut [u32],
        heap: &[KWayHeapEntry],
        top_pos: u32,
        top_end: u32,
        d: usize,
        emitted: usize,
        short_total: usize,
        window: usize,
        min_abort_rem: usize,
        window_sift_swaps: usize,
        window_run_switches: usize,
        is_sparse: bool,
        kway_avl: &mut StreamAvlBuilder,
        local_stack: &[StreamAvlFrame; 36],
        sp: usize,
        cur_child: u32,
        last_idx: u32,
    ) -> Option<KWayMergeOutcome> {
        let outcome = Self::kway_check_window_abort(
            arena,
            buf,
            heap,
            top_pos,
            top_end,
            d,
            emitted,
            short_total,
            window,
            min_abort_rem,
            window_sift_swaps,
            window_run_switches,
            is_sparse,
        )?;
        if matches!(outcome, KWayMergeOutcome::SuffixAbort { .. }) {
            kway_avl.save_suffix_state(local_stack, sp, cur_child, last_idx);
        }
        Some(outcome)
    }

    #[inline(never)]
    pub(super) fn try_link_kway_merge_into_avl_impl<const ABORT_ENABLED: bool>(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        kway_heap: &mut Vec<KWayHeapEntry>,
        kway_avl: &mut StreamAvlBuilder,
        is_sparse: bool,
    ) -> KWayMergeOutcome {
        let d = buf.len();
        let k = split_pos.len() + 1;
        let (short_total, window, min_abort_rem) =
            Self::init_kway_merge_heap(arena, buf, split_pos, kway_heap);

        let heap = &mut kway_heap[..k];

        let first = heap[0];
        let mut heap_len = k - 1;
        heap[0] = heap[heap_len];
        let _ = Self::kway_sift_down(&mut heap[..heap_len], 0);

        let mut top_node = first.node_idx;
        let mut top_pos = first.run_pos;
        let mut top_end = first.run_end;
        let mut local_stack = [StreamAvlFrame {
            node_idx: EMPTY_NODE,
            right_n: 0,
            bf: 0,
        }; 36];
        let (mut sp, mut cur_child, mut last_idx) = StreamAvlBuilder::init_raw(d, &mut local_stack);
        let mut emitted = 0_usize;
        let mut window_rem = window;
        let mut window_sift_swaps = 0_usize;
        let mut window_run_switches = 0_usize;

        loop {
            StreamAvlBuilder::push_raw(
                &mut local_stack,
                &mut sp,
                &mut cur_child,
                &mut last_idx,
                arena,
                top_node,
            );
            if ABORT_ENABLED {
                window_rem -= 1;
                if window_rem == 0 {
                    emitted += window;
                    window_rem = window;
                    #[cfg(debug_assertions)]
                    if let Some(outcome) = Self::kway_check_and_save_abort(
                        arena,
                        buf,
                        &heap[..heap_len],
                        top_pos,
                        top_end,
                        d,
                        emitted,
                        short_total,
                        window,
                        min_abort_rem,
                        window_sift_swaps,
                        window_run_switches,
                        is_sparse,
                        kway_avl,
                        &local_stack,
                        sp,
                        cur_child,
                        last_idx,
                    ) {
                        return outcome;
                    }
                    #[cfg(not(debug_assertions))]
                    if let Some(outcome) = Self::kway_check_window_abort(
                        arena,
                        buf,
                        &heap[..heap_len],
                        top_pos,
                        top_end,
                        d,
                        emitted,
                        short_total,
                        window,
                        min_abort_rem,
                        window_sift_swaps,
                        window_run_switches,
                        is_sparse,
                    ) {
                        if matches!(outcome, KWayMergeOutcome::SuffixAbort { .. }) {
                            kway_avl.save_suffix_state(&local_stack, sp, cur_child, last_idx);
                        }
                        return outcome;
                    }
                    window_sift_swaps = 0;
                    window_run_switches = 0;
                }
            }
            top_pos += 1;
            if top_pos < top_end {
                let next_node = buf[top_pos as usize];
                let n = &arena[next_node as usize];
                let (nm, ni) = (n.mark, n.index);
                if heap_len == 0 || (nm, ni) <= (heap[0].mark, heap[0].index) {
                    top_node = next_node;
                    continue;
                }
                let old = heap[0];
                heap[0] = KWayHeapEntry {
                    mark: nm,
                    index: ni,
                    node_idx: next_node,
                    run_pos: top_pos,
                    run_end: top_end,
                };
                let swaps = Self::kway_sift_down(&mut heap[..heap_len], 0);
                if ABORT_ENABLED {
                    window_sift_swaps += swaps;
                    window_run_switches += 1;
                }
                top_node = old.node_idx;
                top_pos = old.run_pos;
                top_end = old.run_end;
            } else if heap_len > 0 {
                let next = heap[0];
                heap_len -= 1;
                if heap_len > 0 {
                    heap[0] = heap[heap_len];
                    let swaps = Self::kway_sift_down(&mut heap[..heap_len], 0);
                    if ABORT_ENABLED {
                        window_sift_swaps += swaps;
                    }
                }
                if ABORT_ENABLED {
                    window_run_switches += 1;
                }
                top_node = next.node_idx;
                top_pos = next.run_pos;
                top_end = next.run_end;
            } else {
                break;
            }
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        KWayMergeOutcome::Completed {
            root,
            top: last_idx,
        }
    }

    #[inline(never)]
    pub(super) fn link_disjoint_runs_raw_loop(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        runs: &[DisjointRunDesc],
    ) -> (u32, u32) {
        let d = buf.len();
        let mut local_stack = [StreamAvlFrame {
            node_idx: EMPTY_NODE,
            right_n: 0,
            bf: 0,
        }; 36];
        let (mut sp, mut cur_child, mut last_idx) = StreamAvlBuilder::init_raw(d, &mut local_stack);
        for r in runs {
            for &node_idx in &buf[r.start as usize..r.end as usize] {
                StreamAvlBuilder::push_raw(
                    &mut local_stack,
                    &mut sp,
                    &mut cur_child,
                    &mut last_idx,
                    arena,
                    node_idx,
                );
            }
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, last_idx)
    }

    #[inline(never)]
    pub(super) fn try_link_disjoint_runs_into_avl(
        arena: &mut [MarkPairNode],
        buf: &[u32],
        split_pos: &[u32],
    ) -> Option<(u32, u32)> {
        let d = buf.len();
        let k = split_pos.len() + 1;
        debug_assert!((3..=65).contains(&k));
        let mut runs = [DisjointRunDesc { start: 0, end: 0 }; 65];
        let mut prev = 0_usize;
        let mut rev_disjoint = true;
        let mut prev_first = (0_u128, 0_u128);
        let mut prev_last = (0_u128, 0_u128);
        for r in 0..k {
            let end = if r + 1 < k { split_pos[r] as usize } else { d };
            let first_node = &arena[buf[prev] as usize];
            let last_node = &arena[buf[end - 1] as usize];
            let cur_first = (first_node.mark, first_node.index);
            let cur_last = (last_node.mark, last_node.index);
            if r > 0 {
                if (cur_first < prev_first && cur_last > prev_first)
                    || (prev_first < cur_first && prev_last > cur_first)
                {
                    return None;
                }
                rev_disjoint &= cur_last <= prev_first;
            }
            runs[r] = DisjointRunDesc {
                start: prev as u32,
                end: end as u32,
            };
            prev_first = cur_first;
            prev_last = cur_last;
            prev = end;
        }
        if rev_disjoint {
            runs[..k].reverse();
        } else {
            runs[..k].sort_unstable_by_key(|r| {
                let first = &arena[buf[r.start as usize] as usize];
                (first.mark, first.index)
            });
            for w in runs[..k].windows(2) {
                let prev_last = &arena[buf[w[0].end as usize - 1] as usize];
                let next_first = &arena[buf[w[1].start as usize] as usize];
                if (prev_last.mark, prev_last.index) > (next_first.mark, next_first.index) {
                    return None;
                }
            }
        }
        Some(Self::link_disjoint_runs_raw_loop(arena, buf, &runs[..k]))
    }
}
