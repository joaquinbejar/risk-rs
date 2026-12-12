//! Intrusive 64 B balanced AVL mark-pair tree and streaming bottom-up builder.

use super::cache::{IncrementalAccountCache, mix_u64, mix_u128};
use super::kway::KWayMergeOutcome;
use super::line_table::{
    BUCKET_HEAD_TAG, EMPTY_NODE, INITIAL_RESTING_BUCKETS, LINE_IDX_MASK, LineAggregate,
    LineSyncedMark, MAX_RESERVABLE_NODES, MarkPairNode, splitmix64,
};
use super::sample_sort::{MaterializeOrderState, MaterializeSortScratch};

#[derive(Debug, Clone, Copy)]
pub(super) struct StreamAvlFrame {
    pub(super) node_idx: u32,
    pub(super) right_n: u32,
    pub(super) bf: i8,
}

#[derive(Debug, Clone)]
pub(super) struct StreamAvlBuilder {
    pub(super) stack: [StreamAvlFrame; 36],
    pub(super) sp: usize,
    pub(super) cur_child: u32,
    pub(super) last_idx: u32,
}

impl StreamAvlBuilder {
    #[inline]
    pub(super) const fn empty() -> Self {
        Self {
            stack: [StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: 0,
                bf: 0,
            }; 36],
            sp: 0,
            cur_child: EMPTY_NODE,
            last_idx: EMPTY_NODE,
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn init_raw(total: usize, stack: &mut [StreamAvlFrame; 36]) -> (usize, u32, u32) {
        let mut sp = 0_usize;
        let mut cur_n = total as u32;
        while cur_n > 0 {
            let nl = cur_n >> 1;
            let nr = cur_n - 1 - nl;
            let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                - IncrementalAccountCache::complete_avl_height(nl as usize);
            debug_assert!(sp < stack.len());
            stack[sp] = StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: nr,
                bf,
            };
            sp += 1;
            cur_n = nl;
        }
        (sp, EMPTY_NODE, EMPTY_NODE)
    }

    #[inline(always)]
    pub(super) fn reset(&mut self, total: usize) {
        self.sp = 0;
        self.cur_child = EMPTY_NODE;
        self.last_idx = EMPTY_NODE;
        self.descend_left(total as u32);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[cfg_attr(debug_assertions, inline(never))]
    pub(super) fn push_raw(
        stack: &mut [StreamAvlFrame; 36],
        sp: &mut usize,
        cur_child: &mut u32,
        last_idx: &mut u32,
        arena: &mut [MarkPairNode],
        node_idx: u32,
    ) {
        *last_idx = node_idx;
        let top = &mut stack[*sp - 1];
        debug_assert_eq!(top.node_idx, EMPTY_NODE);
        top.node_idx = node_idx;
        let left = *cur_child;
        {
            let slot = &mut arena[node_idx as usize];
            slot.avl_left = left;
            slot.set_bf(top.bf);
        }
        if left != EMPTY_NODE {
            arena[left as usize].avl_parent = node_idx;
        }
        let right_n = top.right_n;
        if right_n > 0 {
            *cur_child = EMPTY_NODE;
            let mut cur_n = right_n;
            while cur_n > 0 {
                let nl = cur_n >> 1;
                let nr = cur_n - 1 - nl;
                let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                    - IncrementalAccountCache::complete_avl_height(nl as usize);
                debug_assert!(*sp < stack.len());
                stack[*sp] = StreamAvlFrame {
                    node_idx: EMPTY_NODE,
                    right_n: nr,
                    bf,
                };
                *sp += 1;
                cur_n = nl;
            }
        } else {
            arena[node_idx as usize].avl_right = EMPTY_NODE;
            *sp -= 1;
            let mut child_cur = node_idx;
            while *sp > 0 && stack[*sp - 1].node_idx != EMPTY_NODE {
                *sp -= 1;
                let parent = stack[*sp].node_idx;
                arena[parent as usize].avl_right = child_cur;
                if child_cur != EMPTY_NODE {
                    arena[child_cur as usize].avl_parent = parent;
                }
                child_cur = parent;
            }
            *cur_child = child_cur;
        }
    }

    #[inline(always)]
    pub(super) fn descend_left(&mut self, mut cur_n: u32) {
        while cur_n > 0 {
            let nl = cur_n >> 1;
            let nr = cur_n - 1 - nl;
            let bf = IncrementalAccountCache::complete_avl_height(nr as usize)
                - IncrementalAccountCache::complete_avl_height(nl as usize);
            debug_assert!(self.sp < self.stack.len());
            self.stack[self.sp] = StreamAvlFrame {
                node_idx: EMPTY_NODE,
                right_n: nr,
                bf,
            };
            self.sp += 1;
            cur_n = nl;
        }
    }

    #[inline]
    pub(super) fn finish(&mut self, arena: &mut [MarkPairNode]) -> (u32, u32) {
        debug_assert_eq!(self.sp, 0);
        let root = self.cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, self.last_idx)
    }

    #[inline(always)]
    pub(super) fn save_suffix_state(
        &mut self,
        stack: &[StreamAvlFrame; 36],
        sp: usize,
        cur_child: u32,
        last_idx: u32,
    ) {
        self.stack = *stack;
        self.sp = sp;
        self.cur_child = cur_child;
        self.last_idx = last_idx;
    }

    #[inline(never)]
    pub(super) fn finish_slice_raw(
        &mut self,
        arena: &mut [MarkPairNode],
        slice: &[u32],
    ) -> (u32, u32) {
        let mut local_stack = self.stack;
        let mut sp = self.sp;
        let mut cur_child = self.cur_child;
        let mut last_idx = self.last_idx;
        for &idx in slice {
            Self::push_raw(
                &mut local_stack,
                &mut sp,
                &mut cur_child,
                &mut last_idx,
                arena,
                idx,
            );
        }
        debug_assert_eq!(sp, 0);
        let root = cur_child;
        if root != EMPTY_NODE {
            arena[root as usize].avl_parent = EMPTY_NODE;
        }
        (root, last_idx)
    }
}

impl IncrementalAccountCache {
    #[inline]
    pub(super) fn mark_pair_hash(line_idx: u32, mark: u128, index: u128) -> u64 {
        let mut h = 0x517C_C1B7_2722_0A95_u64;
        h = mix_u64(h, u64::from(line_idx));
        h = mix_u128(h, mark);
        h = mix_u128(h, index);
        splitmix64(h)
    }

    #[inline]
    pub(super) fn alloc_mark_pair_node(&mut self, node: MarkPairNode) -> Option<u32> {
        if self.mark_pair_free_head != EMPTY_NODE {
            let idx = self.mark_pair_free_head;
            self.mark_pair_free_head = self.mark_pair_arena[idx as usize].bucket_next;
            self.mark_pair_arena[idx as usize] = node;
            Some(idx)
        } else {
            let idx = u32::try_from(self.mark_pair_arena.len()).ok()?;
            if (idx as usize) >= MAX_RESERVABLE_NODES {
                return None;
            }
            self.mark_pair_arena.push(node);
            Some(idx)
        }
    }

    #[inline]
    pub(super) fn free_mark_pair_node(&mut self, idx: u32) {
        let next_free = self.mark_pair_free_head;
        let slot = &mut self.mark_pair_arena[idx as usize];
        slot.count = 0;
        slot.line_idx_and_bf &= LINE_IDX_MASK;
        slot.avl_left = EMPTY_NODE;
        slot.avl_right = EMPTY_NODE;
        slot.avl_parent = EMPTY_NODE;
        slot.bucket_prev = EMPTY_NODE;
        slot.bucket_next = next_free;
        self.mark_pair_free_head = idx;
    }

    #[cold]
    pub(super) fn rehash_mark_pair_buckets_into(&mut self, mut new_buckets: Vec<u32>) {
        debug_assert!(new_buckets.len().is_power_of_two());
        debug_assert!(new_buckets.len() <= (1_usize << 30));
        if new_buckets.len() <= self.mark_pair_buckets.len() {
            return;
        }
        let mask = new_buckets.len() - 1;
        for &head in &self.mark_pair_buckets {
            let mut cur = head;
            while cur != EMPTY_NODE {
                let node = self.mark_pair_arena[cur as usize];
                let next = node.bucket_next;
                let h = Self::mark_pair_hash(node.line_idx(), node.mark, node.index);
                let b = (h as usize) & mask;
                let old_head = new_buckets[b];
                self.mark_pair_arena[cur as usize].bucket_prev = BUCKET_HEAD_TAG | (b as u32);
                self.mark_pair_arena[cur as usize].bucket_next = old_head;
                if old_head != EMPTY_NODE {
                    self.mark_pair_arena[old_head as usize].bucket_prev = cur;
                }
                new_buckets[b] = cur;
                cur = next;
            }
        }
        self.mark_pair_buckets = new_buckets;
    }

    #[cold]
    pub(super) fn rehash_mark_pair_buckets(&mut self, new_cap: usize) {
        let new_cap = new_cap
            .max(INITIAL_RESTING_BUCKETS)
            .next_power_of_two()
            .min(1_usize << 30);
        if new_cap <= self.mark_pair_buckets.len() {
            return;
        }
        let new_buckets = vec![EMPTY_NODE; new_cap];
        self.rehash_mark_pair_buckets_into(new_buckets);
    }

    #[inline]
    pub(super) fn find_mark_pair_node(
        &self,
        line_idx: u32,
        mark: u128,
        index: u128,
        h: u64,
    ) -> Option<u32> {
        if self.mark_pair_buckets.is_empty() {
            return None;
        }
        let mask = self.mark_pair_buckets.len() - 1;
        let bucket_idx = (h as usize) & mask;
        let mut cur = self.mark_pair_buckets[bucket_idx];
        while cur != EMPTY_NODE {
            let node = &self.mark_pair_arena[cur as usize];
            if node.line_idx() == line_idx && node.mark == mark && node.index == index {
                return Some(cur);
            }
            cur = node.bucket_next;
        }
        None
    }

    #[inline]
    pub(super) fn insert_mark_pair_node_with_hash(
        &mut self,
        line_idx: u32,
        mark: u128,
        index: u128,
        count: u64,
        h: u64,
    ) -> Option<u32> {
        if line_idx > LINE_IDX_MASK {
            return None;
        }
        if self.mark_pair_buckets.is_empty() {
            self.mark_pair_buckets
                .resize(INITIAL_RESTING_BUCKETS, EMPTY_NODE);
        } else if self.mark_pair_distinct_len.saturating_mul(4)
            >= self.mark_pair_buckets.len().saturating_mul(3)
            && self.mark_pair_buckets.len() < (1_usize << 30)
        {
            let next_cap = self
                .mark_pair_buckets
                .len()
                .saturating_mul(2)
                .min(1_usize << 30);
            self.rehash_mark_pair_buckets(next_cap);
        }
        let mask = self.mark_pair_buckets.len() - 1;
        let bucket_idx = (h as usize) & mask;
        let old_head = self.mark_pair_buckets[bucket_idx];
        let node = MarkPairNode {
            mark,
            index,
            count,
            line_idx_and_bf: line_idx,
            avl_left: EMPTY_NODE,
            avl_right: EMPTY_NODE,
            avl_parent: EMPTY_NODE,
            bucket_prev: BUCKET_HEAD_TAG | (bucket_idx as u32),
            bucket_next: old_head,
        };
        let node_idx = self.alloc_mark_pair_node(node)?;
        if old_head != EMPTY_NODE {
            self.mark_pair_arena[old_head as usize].bucket_prev = node_idx;
        }
        self.mark_pair_buckets[bucket_idx] = node_idx;
        self.mark_pair_distinct_len = self.mark_pair_distinct_len.saturating_add(1);
        self.lines.posless_heap_nodes[line_idx as usize] =
            self.lines.posless_heap_nodes[line_idx as usize].saturating_add(1);
        Some(node_idx)
    }

    #[inline]
    pub(super) fn unlink_mark_pair_node_loaded(&mut self, node_idx: u32, node: MarkPairNode) {
        let b_prev = node.bucket_prev;
        let b_next = node.bucket_next;
        if (b_prev & BUCKET_HEAD_TAG) != 0 {
            debug_assert_ne!(b_prev, EMPTY_NODE);
            let bucket_idx = (b_prev & !BUCKET_HEAD_TAG) as usize;
            self.mark_pair_buckets[bucket_idx] = b_next;
        } else {
            self.mark_pair_arena[b_prev as usize].bucket_next = b_next;
        }
        if b_next != EMPTY_NODE {
            self.mark_pair_arena[b_next as usize].bucket_prev = b_prev;
        }
        let line_idx = node.line_idx() as usize;
        self.lines.posless_heap_nodes[line_idx] =
            self.lines.posless_heap_nodes[line_idx].saturating_sub(1);
        self.mark_pair_distinct_len = self.mark_pair_distinct_len.saturating_sub(1);
        self.free_mark_pair_node(node_idx);
    }

    #[inline]
    pub(super) fn unlink_mark_pair_node(&mut self, node_idx: u32) {
        let node = self.mark_pair_arena[node_idx as usize];
        self.unlink_mark_pair_node_loaded(node_idx, node);
    }

    #[inline]
    pub(super) fn avl_rotate_left(&mut self, root: &mut u32, x: u32) -> u32 {
        let y = self.mark_pair_arena[x as usize].avl_right;
        debug_assert_ne!(y, EMPTY_NODE);
        let p = self.mark_pair_arena[x as usize].avl_parent;
        let b = self.mark_pair_arena[y as usize].avl_left;

        self.mark_pair_arena[x as usize].avl_right = b;
        if b != EMPTY_NODE {
            self.mark_pair_arena[b as usize].avl_parent = x;
        }
        self.mark_pair_arena[y as usize].avl_left = x;
        self.mark_pair_arena[x as usize].avl_parent = y;
        self.mark_pair_arena[y as usize].avl_parent = p;
        if p == EMPTY_NODE {
            *root = y;
        } else if self.mark_pair_arena[p as usize].avl_left == x {
            self.mark_pair_arena[p as usize].avl_left = y;
        } else {
            self.mark_pair_arena[p as usize].avl_right = y;
        }
        y
    }

    #[inline]
    pub(super) fn avl_rotate_right(&mut self, root: &mut u32, y: u32) -> u32 {
        let x = self.mark_pair_arena[y as usize].avl_left;
        debug_assert_ne!(x, EMPTY_NODE);
        let p = self.mark_pair_arena[y as usize].avl_parent;
        let b = self.mark_pair_arena[x as usize].avl_right;

        self.mark_pair_arena[y as usize].avl_left = b;
        if b != EMPTY_NODE {
            self.mark_pair_arena[b as usize].avl_parent = y;
        }
        self.mark_pair_arena[x as usize].avl_right = y;
        self.mark_pair_arena[y as usize].avl_parent = x;
        self.mark_pair_arena[x as usize].avl_parent = p;
        if p == EMPTY_NODE {
            *root = x;
        } else if self.mark_pair_arena[p as usize].avl_left == y {
            self.mark_pair_arena[p as usize].avl_left = x;
        } else {
            self.mark_pair_arena[p as usize].avl_right = x;
        }
        x
    }

    #[inline]
    pub(super) fn avl_max(&self, mut cur: u32) -> u32 {
        if cur == EMPTY_NODE {
            return EMPTY_NODE;
        }
        while self.mark_pair_arena[cur as usize].avl_right != EMPTY_NODE {
            cur = self.mark_pair_arena[cur as usize].avl_right;
        }
        cur
    }

    #[inline]
    pub(super) fn avl_insert(&mut self, root: &mut u32, node: u32) {
        let key = {
            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);
            (slot.mark, slot.index)
        };
        if *root == EMPTY_NODE {
            *root = node;
            return;
        }

        let mut cur = *root;
        let mut parent = EMPTY_NODE;
        let mut went_left = false;
        while cur != EMPTY_NODE {
            parent = cur;
            let c = &self.mark_pair_arena[cur as usize];
            if key < (c.mark, c.index) {
                cur = c.avl_left;
                went_left = true;
            } else {
                cur = c.avl_right;
                went_left = false;
            }
        }
        self.mark_pair_arena[node as usize].avl_parent = parent;
        if went_left {
            self.mark_pair_arena[parent as usize].avl_left = node;
        } else {
            self.mark_pair_arena[parent as usize].avl_right = node;
        }

        let mut child = node;
        let mut p = parent;
        while p != EMPTY_NODE {
            let came_from_left = self.mark_pair_arena[p as usize].avl_left == child;
            let old_bf = self.mark_pair_arena[p as usize].bf();
            let new_bf = if came_from_left {
                old_bf - 1
            } else {
                old_bf + 1
            };
            if new_bf == 0 {
                self.mark_pair_arena[p as usize].set_bf(0);
                break;
            }
            if new_bf == -1 || new_bf == 1 {
                self.mark_pair_arena[p as usize].set_bf(new_bf);
                child = p;
                p = self.mark_pair_arena[p as usize].avl_parent;
                continue;
            }
            if new_bf == -2 {
                let child_bf = self.mark_pair_arena[child as usize].bf();
                if child_bf <= 0 {
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[child as usize].set_bf(0);
                } else {
                    let g = self.mark_pair_arena[child as usize].avl_right;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_left(root, child);
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[child as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                }
                break;
            }
            // new_bf == 2
            let child_bf = self.mark_pair_arena[child as usize].bf();
            if child_bf >= 0 {
                self.avl_rotate_left(root, p);
                self.mark_pair_arena[p as usize].set_bf(0);
                self.mark_pair_arena[child as usize].set_bf(0);
            } else {
                let g = self.mark_pair_arena[child as usize].avl_left;
                let g_bf = self.mark_pair_arena[g as usize].bf();
                self.avl_rotate_right(root, child);
                self.avl_rotate_left(root, p);
                self.mark_pair_arena[p as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                self.mark_pair_arena[child as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                self.mark_pair_arena[g as usize].set_bf(0);
            }
            break;
        }
    }

    #[inline]
    pub(super) fn avl_delete(&mut self, root: &mut u32, node: u32) {
        let (node_left, node_right, node_parent, node_bf) = {
            let n = self.mark_pair_arena[node as usize];
            (n.avl_left, n.avl_right, n.avl_parent, n.bf())
        };

        let (mut p, mut came_from_left) = if node_left != EMPTY_NODE && node_right != EMPTY_NODE {
            let mut succ = node_right;
            while self.mark_pair_arena[succ as usize].avl_left != EMPTY_NODE {
                succ = self.mark_pair_arena[succ as usize].avl_left;
            }
            let succ_parent = self.mark_pair_arena[succ as usize].avl_parent;
            let succ_right = self.mark_pair_arena[succ as usize].avl_right;

            let (rebal_parent, rebal_from_left) = if succ == node_right {
                (succ, false)
            } else {
                self.mark_pair_arena[succ_parent as usize].avl_left = succ_right;
                if succ_right != EMPTY_NODE {
                    self.mark_pair_arena[succ_right as usize].avl_parent = succ_parent;
                }
                self.mark_pair_arena[succ as usize].avl_right = node_right;
                self.mark_pair_arena[node_right as usize].avl_parent = succ;
                (succ_parent, true)
            };

            self.mark_pair_arena[succ as usize].avl_left = node_left;
            self.mark_pair_arena[node_left as usize].avl_parent = succ;
            self.mark_pair_arena[succ as usize].avl_parent = node_parent;
            self.mark_pair_arena[succ as usize].set_bf(node_bf);
            if node_parent == EMPTY_NODE {
                *root = succ;
            } else if self.mark_pair_arena[node_parent as usize].avl_left == node {
                self.mark_pair_arena[node_parent as usize].avl_left = succ;
            } else {
                self.mark_pair_arena[node_parent as usize].avl_right = succ;
            }

            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);

            (rebal_parent, rebal_from_left)
        } else {
            let child = if node_left != EMPTY_NODE {
                node_left
            } else {
                node_right
            };
            let slot = &mut self.mark_pair_arena[node as usize];
            slot.avl_left = EMPTY_NODE;
            slot.avl_right = EMPTY_NODE;
            slot.avl_parent = EMPTY_NODE;
            slot.set_bf(0);

            if node_parent == EMPTY_NODE {
                *root = child;
                if child != EMPTY_NODE {
                    self.mark_pair_arena[child as usize].avl_parent = EMPTY_NODE;
                }
                return;
            }
            let from_left = self.mark_pair_arena[node_parent as usize].avl_left == node;
            if from_left {
                self.mark_pair_arena[node_parent as usize].avl_left = child;
            } else {
                self.mark_pair_arena[node_parent as usize].avl_right = child;
            }
            if child != EMPTY_NODE {
                self.mark_pair_arena[child as usize].avl_parent = node_parent;
            }
            (node_parent, from_left)
        };

        while p != EMPTY_NODE {
            let old_bf = self.mark_pair_arena[p as usize].bf();
            if came_from_left {
                let new_bf = old_bf + 1;
                if new_bf == 1 {
                    self.mark_pair_arena[p as usize].set_bf(1);
                    break;
                }
                if new_bf == 0 {
                    self.mark_pair_arena[p as usize].set_bf(0);
                    let grand = self.mark_pair_arena[p as usize].avl_parent;
                    if grand != EMPTY_NODE {
                        came_from_left = self.mark_pair_arena[grand as usize].avl_left == p;
                    }
                    p = grand;
                    continue;
                }
                // new_bf == 2
                let r = self.mark_pair_arena[p as usize].avl_right;
                let r_bf = self.mark_pair_arena[r as usize].bf();
                if r_bf == 0 {
                    self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(1);
                    self.mark_pair_arena[r as usize].set_bf(-1);
                    break;
                }
                let new_sub = if r_bf == 1 {
                    let sub = self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[r as usize].set_bf(0);
                    sub
                } else {
                    let g = self.mark_pair_arena[r as usize].avl_left;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_right(root, r);
                    let sub = self.avl_rotate_left(root, p);
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[r as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                    sub
                };
                let grand = self.mark_pair_arena[new_sub as usize].avl_parent;
                if grand != EMPTY_NODE {
                    came_from_left = self.mark_pair_arena[grand as usize].avl_left == new_sub;
                }
                p = grand;
            } else {
                let new_bf = old_bf - 1;
                if new_bf == -1 {
                    self.mark_pair_arena[p as usize].set_bf(-1);
                    break;
                }
                if new_bf == 0 {
                    self.mark_pair_arena[p as usize].set_bf(0);
                    let grand = self.mark_pair_arena[p as usize].avl_parent;
                    if grand != EMPTY_NODE {
                        came_from_left = self.mark_pair_arena[grand as usize].avl_left == p;
                    }
                    p = grand;
                    continue;
                }
                // new_bf == -2
                let l = self.mark_pair_arena[p as usize].avl_left;
                let l_bf = self.mark_pair_arena[l as usize].bf();
                if l_bf == 0 {
                    self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(-1);
                    self.mark_pair_arena[l as usize].set_bf(1);
                    break;
                }
                let new_sub = if l_bf == -1 {
                    let sub = self.avl_rotate_right(root, p);
                    self.mark_pair_arena[p as usize].set_bf(0);
                    self.mark_pair_arena[l as usize].set_bf(0);
                    sub
                } else {
                    let g = self.mark_pair_arena[l as usize].avl_right;
                    let g_bf = self.mark_pair_arena[g as usize].bf();
                    self.avl_rotate_left(root, l);
                    let sub = self.avl_rotate_right(root, p);
                    self.mark_pair_arena[l as usize].set_bf(if g_bf == 1 { -1 } else { 0 });
                    self.mark_pair_arena[p as usize].set_bf(if g_bf == -1 { 1 } else { 0 });
                    self.mark_pair_arena[g as usize].set_bf(0);
                    sub
                };
                let grand = self.mark_pair_arena[new_sub as usize].avl_parent;
                if grand != EMPTY_NODE {
                    came_from_left = self.mark_pair_arena[grand as usize].avl_left == new_sub;
                }
                p = grand;
            }
        }
    }

    #[inline]
    pub(super) fn free_line_mark_heap(&mut self, line_idx: usize) {
        let root = self.lines.posless_heap_root[line_idx];
        let line_nodes = self.lines.posless_heap_nodes[line_idx] as usize;
        if root == EMPTY_NODE {
            debug_assert_eq!(line_nodes, 0);
            return;
        }
        self.lines.posless_heap_root[line_idx] = EMPTY_NODE;

        // Tier 1: whole-arena bulk memset reset when this line owns all live mark-pair nodes
        // and the bucket table is sufficiently populated (`line_nodes * 16 >= buckets.len()`).
        if line_nodes == self.mark_pair_distinct_len
            && line_nodes.saturating_mul(16) >= self.mark_pair_buckets.len()
        {
            self.mark_pair_buckets.fill(EMPTY_NODE);
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
            self.lines.posless_heap_nodes[line_idx] = 0;
            return;
        }

        // Tier 2: dense sequential arena clear when this line owns all live mark-pair nodes
        // in a large pre-reserved bucket table and the arena has <= 2x live nodes (zero-hash
        // via `BUCKET_HEAD_TAG`).
        if line_nodes == self.mark_pair_distinct_len
            && self.mark_pair_arena.len() <= line_nodes.saturating_mul(2)
        {
            if !self.mark_pair_buckets.is_empty() {
                for node in &self.mark_pair_arena {
                    if node.count != 0 && (node.bucket_prev & BUCKET_HEAD_TAG) != 0 {
                        debug_assert_ne!(node.bucket_prev, EMPTY_NODE);
                        self.mark_pair_buckets[(node.bucket_prev & !BUCKET_HEAD_TAG) as usize] =
                            EMPTY_NODE;
                    }
                }
            }
            self.mark_pair_arena.clear();
            self.mark_pair_free_head = EMPTY_NODE;
            self.mark_pair_distinct_len = 0;
            self.lines.posless_heap_nodes[line_idx] = 0;
            return;
        }

        // Tier 2.5a: multi-line dense sequential arena scan when `arena.len() <= 4 * line_nodes`,
        // unlinking matching live nodes in linear arena order (zero hashing via `BUCKET_HEAD_TAG`).
        if line_nodes < self.mark_pair_distinct_len
            && self.mark_pair_arena.len() <= line_nodes.saturating_mul(4)
        {
            let line_u32 = line_idx as u32;
            let mut freed = 0_usize;
            for idx in 0..self.mark_pair_arena.len() {
                let node = self.mark_pair_arena[idx];
                if node.count != 0 && node.line_idx() == line_u32 {
                    self.unlink_mark_pair_node_loaded(idx as u32, node);
                    freed += 1;
                    if freed == line_nodes {
                        break;
                    }
                }
            }
            debug_assert_eq!(self.lines.posless_heap_nodes[line_idx], 0);
            return;
        }

        // Tier 3: general multi-line / sparse single-visit preorder unlink using `avl_parent`
        // as an intrusive stack pointer for deferred right subtrees.
        let mut stack_top = EMPTY_NODE;
        let mut cur = root;
        while cur != EMPTY_NODE {
            let node = self.mark_pair_arena[cur as usize];
            self.unlink_mark_pair_node_loaded(cur, node);
            let left = node.avl_left;
            let right = node.avl_right;
            if left != EMPTY_NODE {
                if right != EMPTY_NODE {
                    self.mark_pair_arena[right as usize].avl_parent = stack_top;
                    stack_top = right;
                }
                cur = left;
            } else if right != EMPTY_NODE {
                cur = right;
            } else if stack_top != EMPTY_NODE {
                cur = stack_top;
                stack_top = self.mark_pair_arena[cur as usize].avl_parent;
            } else {
                cur = EMPTY_NODE;
            }
        }
        debug_assert_eq!(self.lines.posless_heap_nodes[line_idx], 0);
    }

    #[inline]
    pub(super) fn avl_insert_or_inc(
        &mut self,
        line_u32: u32,
        root: &mut u32,
        pair: (u128, u128),
        count: u64,
    ) -> Option<u32> {
        let h = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        if let Some(existing) = self.find_mark_pair_node(line_u32, pair.0, pair.1, h) {
            self.mark_pair_arena[existing as usize].count = self.mark_pair_arena[existing as usize]
                .count
                .saturating_add(count);
            Some(existing)
        } else if let Some(new_node) =
            self.insert_mark_pair_node_with_hash(line_u32, pair.0, pair.1, count, h)
        {
            self.avl_insert(root, new_node);
            Some(new_node)
        } else {
            None
        }
    }

    #[inline]
    pub(super) const fn complete_avl_height(n: usize) -> i8 {
        (usize::BITS - n.leading_zeros()) as i8
    }

    pub(super) fn link_sorted_mark_pair_avl(
        arena: &mut [MarkPairNode],
        sorted: &[u32],
        lo: usize,
        hi: usize,
        parent: u32,
    ) -> u32 {
        let total = hi - lo;
        debug_assert!(total > 0);
        let root_idx = sorted[lo + (total >> 1)];
        let mut stack = [(0_usize, 0_usize, EMPTY_NODE); 36];
        let mut sp = 0_usize;
        let mut cur = (lo, hi, parent);
        loop {
            let (c_lo, c_hi, c_parent) = cur;
            let n = c_hi - c_lo;
            debug_assert!(n > 0);
            if n == 1 {
                let node_idx = sorted[c_lo];
                let slot = &mut arena[node_idx as usize];
                slot.avl_left = EMPTY_NODE;
                slot.avl_right = EMPTY_NODE;
                slot.avl_parent = c_parent;
                slot.set_bf(0);
            } else if n == 2 {
                let left_idx = sorted[c_lo];
                let r_idx = sorted[c_lo + 1];
                {
                    let left_slot = &mut arena[left_idx as usize];
                    left_slot.avl_left = EMPTY_NODE;
                    left_slot.avl_right = EMPTY_NODE;
                    left_slot.avl_parent = r_idx;
                    left_slot.set_bf(0);
                }
                {
                    let root_slot = &mut arena[r_idx as usize];
                    root_slot.avl_left = left_idx;
                    root_slot.avl_right = EMPTY_NODE;
                    root_slot.avl_parent = c_parent;
                    root_slot.set_bf(-1);
                }
            } else if n == 3 {
                let left_idx = sorted[c_lo];
                let r_idx = sorted[c_lo + 1];
                let right_idx = sorted[c_lo + 2];
                {
                    let left_slot = &mut arena[left_idx as usize];
                    left_slot.avl_left = EMPTY_NODE;
                    left_slot.avl_right = EMPTY_NODE;
                    left_slot.avl_parent = r_idx;
                    left_slot.set_bf(0);
                }
                {
                    let right_slot = &mut arena[right_idx as usize];
                    right_slot.avl_left = EMPTY_NODE;
                    right_slot.avl_right = EMPTY_NODE;
                    right_slot.avl_parent = r_idx;
                    right_slot.set_bf(0);
                }
                {
                    let root_slot = &mut arena[r_idx as usize];
                    root_slot.avl_left = left_idx;
                    root_slot.avl_right = right_idx;
                    root_slot.avl_parent = c_parent;
                    root_slot.set_bf(0);
                }
            } else {
                let mid = c_lo + (n >> 1);
                let nl = mid - c_lo;
                let nr = c_hi - (mid + 1);
                let node_idx = sorted[mid];
                let left = sorted[c_lo + (nl >> 1)];
                let right = sorted[mid + 1 + (nr >> 1)];
                let bf = Self::complete_avl_height(nr) - Self::complete_avl_height(nl);
                let slot = &mut arena[node_idx as usize];
                slot.avl_left = left;
                slot.avl_right = right;
                slot.avl_parent = c_parent;
                slot.set_bf(bf);

                if nl >= nr {
                    stack[sp] = (c_lo, mid, node_idx);
                    sp += 1;
                    cur = (mid + 1, c_hi, node_idx);
                } else {
                    stack[sp] = (mid + 1, c_hi, node_idx);
                    sp += 1;
                    cur = (c_lo, mid, node_idx);
                }
                continue;
            }
            if sp == 0 {
                break;
            }
            sp -= 1;
            cur = stack[sp];
        }
        root_idx
    }

    #[inline]
    pub(super) fn record_materialize_mark_pair(
        &mut self,
        line_u32: u32,
        pair: (u128, u128),
        count: u64,
        order_state: &mut MaterializeOrderState,
    ) {
        let h = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        if let Some(existing) = self.find_mark_pair_node(line_u32, pair.0, pair.1, h) {
            self.mark_pair_arena[existing as usize].count = self.mark_pair_arena[existing as usize]
                .count
                .saturating_add(count);
        } else if let Some(new_node) =
            self.insert_mark_pair_node_with_hash(line_u32, pair.0, pair.1, count, h)
        {
            if let Some(prev) = order_state.prev_pair {
                if pair < prev {
                    if order_state.descents < 64 {
                        self.materialize_scratch.descent_pos[order_state.descents] =
                            self.mark_pair_materialize_buf.len() as u32;
                    }
                    order_state.descents += 1;
                } else if pair > prev {
                    if order_state.ascents < 64 {
                        self.materialize_scratch.ascent_pos[order_state.ascents] =
                            self.mark_pair_materialize_buf.len() as u32;
                    }
                    order_state.ascents += 1;
                }
                order_state.min_mark = order_state.min_mark.min(pair.0);
                order_state.max_mark = order_state.max_mark.max(pair.0);
                order_state.min_index = order_state.min_index.min(pair.1);
                order_state.max_index = order_state.max_index.max(pair.1);
                if pair.0 != pair.1 {
                    order_state.all_index_eq_mark = false;
                }
            } else {
                order_state.min_mark = pair.0;
                order_state.max_mark = pair.0;
                order_state.min_index = pair.1;
                order_state.max_index = pair.1;
                order_state.all_index_eq_mark = pair.0 == pair.1;
            }
            order_state.prev_pair = Some(pair);
            self.mark_pair_materialize_buf.push(new_node);
        }
    }

    #[inline(never)]
    pub(super) fn materialize_link_sorted_avl(&mut self, reverse: bool) -> (u32, u32) {
        let d = self.mark_pair_materialize_buf.len();
        if reverse {
            self.mark_pair_materialize_buf.reverse();
        }
        let root = Self::link_sorted_mark_pair_avl(
            &mut self.mark_pair_arena,
            &self.mark_pair_materialize_buf,
            0,
            d,
            EMPTY_NODE,
        );
        (root, self.mark_pair_materialize_buf[d - 1])
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sort_and_link_avl_slice(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> (u32, u32) {
        let d = buf.len();
        Self::sample_sort_mark_pairs(
            arena,
            buf,
            scratch,
            min_mark,
            max_mark,
            min_index,
            max_index,
            all_index_eq_mark,
        );
        let root = Self::link_sorted_mark_pair_avl(arena, buf, 0, d, EMPTY_NODE);
        (root, buf[d - 1])
    }

    #[inline(never)]
    pub(super) fn materialize_sort_and_link_avl(
        &mut self,
        order_state: &MaterializeOrderState,
    ) -> (u32, u32) {
        Self::sort_and_link_avl_slice(
            &mut self.mark_pair_arena,
            &mut self.mark_pair_materialize_buf,
            &mut self.materialize_scratch,
            order_state.min_mark,
            order_state.max_mark,
            order_state.min_index,
            order_state.max_index,
            order_state.all_index_eq_mark,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn link_multi_runs_into_avl(
        arena: &mut [MarkPairNode],
        buf: &mut [u32],
        split_pos: &[u32],
        scratch: &mut MaterializeSortScratch,
        min_mark: u128,
        max_mark: u128,
        min_index: u128,
        max_index: u128,
        all_index_eq_mark: bool,
    ) -> (u32, u32) {
        if let Some((root, top)) = Self::try_link_disjoint_runs_into_avl(arena, buf, split_pos) {
            #[cfg(test)]
            {
                scratch.disjoint_runs_fast_path_hits += 1;
            }
            return (root, top);
        }
        let d = buf.len();
        let m = split_pos.len();
        let mark_span = max_mark - min_mark;
        let is_sparse = mark_span > (d as u128).saturating_mul(4);
        match Self::try_link_kway_merge_into_avl(
            arena,
            buf,
            split_pos,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            m >= 4,
            is_sparse,
        ) {
            KWayMergeOutcome::Completed { root, top } => {
                #[cfg(test)]
                {
                    scratch.kway_merge_hits += 1;
                }
                (root, top)
            }
            KWayMergeOutcome::EarlyAbort => {
                #[cfg(test)]
                {
                    scratch.kway_merge_aborts += 1;
                }
                Self::sort_and_link_avl_slice(
                    arena,
                    buf,
                    scratch,
                    min_mark,
                    max_mark,
                    min_index,
                    max_index,
                    all_index_eq_mark,
                )
            }
            KWayMergeOutcome::SuffixAbort { rem, sub_min_mark } => {
                #[cfg(test)]
                {
                    scratch.kway_merge_aborts += 1;
                }
                let (sub_min_i, sub_max_i) = if all_index_eq_mark {
                    (sub_min_mark, max_mark)
                } else {
                    (min_index, max_index)
                };
                Self::sample_sort_mark_pairs(
                    arena,
                    &mut buf[..rem],
                    scratch,
                    sub_min_mark,
                    max_mark,
                    sub_min_i,
                    sub_max_i,
                    all_index_eq_mark,
                );
                scratch.kway_avl.finish_slice_raw(arena, &buf[..rem])
            }
        }
    }

    #[inline(never)]
    pub(super) fn materialize_runs_into_avl(
        &mut self,
        order_state: &MaterializeOrderState,
    ) -> (u32, u32) {
        const MAX_RUN_SPLITS: usize = 64;
        let d = self.mark_pair_materialize_buf.len();
        let m = if order_state.descents <= MAX_RUN_SPLITS {
            order_state.descents
        } else {
            self.mark_pair_materialize_buf.reverse();
            let m = order_state.ascents;
            let d_u32 = d as u32;
            for i in 0..m {
                self.materialize_scratch.descent_pos[i] =
                    d_u32 - self.materialize_scratch.ascent_pos[m - 1 - i];
            }
            m
        };
        if m == 1 {
            let split = self.materialize_scratch.descent_pos[0] as usize;
            let last = &self.mark_pair_arena[self.mark_pair_materialize_buf[d - 1] as usize];
            let first = &self.mark_pair_arena[self.mark_pair_materialize_buf[0] as usize];
            if (last.mark, last.index) <= (first.mark, first.index) {
                #[cfg(test)]
                {
                    self.materialize_scratch.rotate_fast_path_hits += 1;
                }
                self.mark_pair_materialize_buf.rotate_left(split);
                self.materialize_link_sorted_avl(false)
            } else {
                Self::link_2way_merge_into_avl(
                    &mut self.mark_pair_arena,
                    &self.mark_pair_materialize_buf,
                    split,
                    &mut self.materialize_scratch.kway_avl,
                )
            }
        } else {
            let mut splits_local = [0_u32; MAX_RUN_SPLITS];
            splits_local[..m].copy_from_slice(&self.materialize_scratch.descent_pos[..m]);
            Self::link_multi_runs_into_avl(
                &mut self.mark_pair_arena,
                &mut self.mark_pair_materialize_buf,
                &splits_local[..m],
                &mut self.materialize_scratch,
                order_state.min_mark,
                order_state.max_mark,
                order_state.min_index,
                order_state.max_index,
                order_state.all_index_eq_mark,
            )
        }
    }

    #[inline(never)]
    pub(super) fn materialize_collect_mark_pairs(
        &mut self,
        line_idx: usize,
        line_u32: u32,
        order_state: &mut MaterializeOrderState,
    ) -> (u64, Option<(u128, u128)>, u64, bool) {
        let dirty_known = if self.lines.resting_marks_dirty[line_idx] {
            match self.lines.resting_synced_mark[line_idx] {
                LineSyncedMark::Known { mark, index } => Some((mark, index)),
                LineSyncedMark::Clean => None,
            }
        } else {
            None
        };
        let line_sync_epoch = self.lines.resting_sync_epoch[line_idx];

        let mut single_pair: Option<(u128, u128)> = None;
        let mut single_count: u64 = 0;
        let mut has_multiple_pairs = false;
        let mut total_orders: u64 = 0;

        let mut cur = self.lines.resting_heads[line_idx];
        while cur != EMPTY_NODE {
            let r_node = &self.resting_arena[cur as usize];
            let next_cur = r_node.line_next;
            let ord_pair = (r_node.ord.mark_price_ticks, r_node.ord.index_price_ticks);
            let pairs: [((u128, u128), u64); 2] = if let Some(synced) = dirty_known {
                let (stale_count, fresh_count) = if r_node.sync_epoch != line_sync_epoch {
                    (u64::from(r_node.total_mult()), 0_u64)
                } else {
                    (u64::from(r_node.stale_mult), u64::from(r_node.cur_mult))
                };
                [(synced, stale_count), (ord_pair, fresh_count)]
            } else {
                let count = u64::from(r_node.total_mult());
                [(ord_pair, count), ((0, 0), 0)]
            };

            for (pair, count) in pairs {
                if count == 0 {
                    continue;
                }
                total_orders = total_orders.saturating_add(count);
                if !has_multiple_pairs {
                    match single_pair {
                        None => {
                            single_pair = Some(pair);
                            single_count = count;
                            continue;
                        }
                        Some(sp) if sp == pair => {
                            single_count = single_count.saturating_add(count);
                            continue;
                        }
                        Some(sp) => {
                            has_multiple_pairs = true;
                            self.record_materialize_mark_pair(
                                line_u32,
                                sp,
                                single_count,
                                order_state,
                            );
                        }
                    }
                }
                self.record_materialize_mark_pair(line_u32, pair, count, order_state);
            }
            cur = next_cur;
        }
        (total_orders, single_pair, single_count, has_multiple_pairs)
    }

    #[inline(never)]
    pub(super) fn materialize_single_distinct_pair(&mut self, line_idx: usize) {
        let only_idx = self.mark_pair_materialize_buf[0];
        let only_node = self.mark_pair_arena[only_idx as usize];
        self.unlink_mark_pair_node(only_idx);
        self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
        self.lines.posless_top_pair[line_idx] = (only_node.mark, only_node.index);
        self.lines.posless_top_count[line_idx] = only_node.count;
    }

    #[inline(never)]
    pub(super) fn materialize_line_mark_heap(&mut self, line_idx: usize) {
        self.free_line_mark_heap(line_idx);
        self.mark_pair_materialize_buf.clear();
        self.lines.posless_top_pair[line_idx] = (0, 0);
        self.lines.posless_top_count[line_idx] = 0;
        self.lines.posless_total_orders[line_idx] = 0;

        let Ok(line_u32) = u32::try_from(line_idx) else {
            return;
        };
        let mut order_state = MaterializeOrderState {
            prev_pair: None,
            min_mark: 0,
            max_mark: 0,
            min_index: 0,
            max_index: 0,
            descents: 0,
            ascents: 0,
            all_index_eq_mark: true,
        };
        let (total_orders, single_pair, single_count, has_multiple_pairs) =
            self.materialize_collect_mark_pairs(line_idx, line_u32, &mut order_state);

        self.lines.posless_total_orders[line_idx] = total_orders;
        if has_multiple_pairs {
            let d = self.mark_pair_materialize_buf.len();
            if d >= 2 {
                const MAX_RUN_SPLITS: usize = 64;
                let (tree_root, top_idx) = if order_state.descents == 0 {
                    self.materialize_link_sorted_avl(false)
                } else if order_state.ascents == 0 {
                    self.materialize_link_sorted_avl(true)
                } else if d > 64
                    && (order_state.descents <= MAX_RUN_SPLITS
                        || order_state.ascents <= MAX_RUN_SPLITS)
                {
                    self.materialize_runs_into_avl(&order_state)
                } else {
                    self.materialize_sort_and_link_avl(&order_state)
                };
                self.lines.posless_heap_root[line_idx] = tree_root;
                let top_node = self.mark_pair_arena[top_idx as usize];
                self.lines.posless_top_pair[line_idx] = (top_node.mark, top_node.index);
                self.lines.posless_top_count[line_idx] = top_node.count;
            } else if d == 1 {
                self.materialize_single_distinct_pair(line_idx);
            }
            self.mark_pair_materialize_buf.clear();
        } else if let Some(sp) = single_pair {
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            self.lines.posless_top_pair[line_idx] = sp;
            self.lines.posless_top_count[line_idx] = single_count;
        }
    }

    #[inline]
    pub(super) fn posless_add_order_lazy(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        count: u64,
    ) -> (u128, u128) {
        if count == 0 {
            return self.lines.posless_top_pair[line_idx];
        }
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = count;
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            return pair;
        }
        let top_pair = self.lines.posless_top_pair[line_idx];
        if pair == top_pair {
            self.lines.posless_top_count[line_idx] =
                self.lines.posless_top_count[line_idx].saturating_add(count);
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return top_pair;
        }
        if pair > top_pair {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return pair;
        }
        self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
        top_pair
    }

    #[inline]
    pub(super) fn posless_add_order(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        count: u64,
    ) -> (u128, u128) {
        if count == 0 {
            return self.lines.posless_top_pair[line_idx];
        }
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            self.lines.posless_top_pair[line_idx] = pair;
            self.lines.posless_top_count[line_idx] = count;
            self.lines.posless_total_orders[line_idx] = count;
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            return pair;
        }
        let root = self.lines.posless_heap_root[line_idx];
        if root == EMPTY_NODE {
            let top_count = self.lines.posless_top_count[line_idx];
            let top_pair = self.lines.posless_top_pair[line_idx];
            if top_count == 0 {
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return top_pair;
            }
            if pair == top_pair {
                self.lines.posless_top_count[line_idx] = top_count.saturating_add(count);
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return top_pair;
            }
            if top_count == total
                && let Ok(line_u32) = u32::try_from(line_idx)
            {
                let mut cur_root = EMPTY_NODE;
                let first = self.avl_insert_or_inc(line_u32, &mut cur_root, top_pair, top_count);
                let second = self.avl_insert_or_inc(line_u32, &mut cur_root, pair, count);
                if cur_root != EMPTY_NODE && first.is_some() && second.is_some() {
                    self.lines.posless_heap_root[line_idx] = cur_root;
                    self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                    let new_top = if pair > top_pair {
                        self.lines.posless_top_pair[line_idx] = pair;
                        self.lines.posless_top_count[line_idx] = count;
                        pair
                    } else {
                        top_pair
                    };
                    return new_top;
                }
            }
            if pair > top_pair {
                self.lines.posless_top_pair[line_idx] = pair;
                self.lines.posless_top_count[line_idx] = count;
                self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
                return pair;
            }
            self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
            return top_pair;
        }

        let Ok(line_u32) = u32::try_from(line_idx) else {
            return self.lines.posless_top_pair[line_idx].max(pair);
        };
        let mut cur_root = root;
        let inserted = self.avl_insert_or_inc(line_u32, &mut cur_root, pair, count);
        self.lines.posless_heap_root[line_idx] = cur_root;
        self.lines.posless_total_orders[line_idx] = total.saturating_add(count);
        let old_top = self.lines.posless_top_pair[line_idx];
        if let Some(node_idx) = inserted {
            if pair > old_top {
                self.lines.posless_top_pair[line_idx] = pair;
                self.lines.posless_top_count[line_idx] =
                    self.mark_pair_arena[node_idx as usize].count;
                return pair;
            }
            if pair == old_top {
                self.lines.posless_top_count[line_idx] =
                    self.mark_pair_arena[node_idx as usize].count;
            }
        }
        old_top
    }

    #[inline(never)]
    pub(super) fn posless_remove_order_avl(
        &mut self,
        line_idx: usize,
        root: u32,
        pair: (u128, u128),
        next_total: u64,
    ) -> Option<(u128, u128)> {
        self.lines.posless_total_orders[line_idx] = next_total;
        let Ok(line_u32) = u32::try_from(line_idx) else {
            return None;
        };
        let old_top_pair = self.lines.posless_top_pair[line_idx];
        let hash = Self::mark_pair_hash(line_u32, pair.0, pair.1);
        let mut cur_root = root;
        let mut deleted_node = false;
        let mut decremented_count: Option<u64> = None;
        if let Some(pair_idx) = self.find_mark_pair_node(line_u32, pair.0, pair.1, hash) {
            let next_count = self.mark_pair_arena[pair_idx as usize]
                .count
                .saturating_sub(1);
            if next_count == 0 {
                self.avl_delete(&mut cur_root, pair_idx);
                self.lines.posless_heap_root[line_idx] = cur_root;
                self.unlink_mark_pair_node(pair_idx);
                deleted_node = true;
            } else {
                self.mark_pair_arena[pair_idx as usize].count = next_count;
                decremented_count = Some(next_count);
            }
        }
        if cur_root == EMPTY_NODE {
            self.lines.posless_top_pair[line_idx] = (0, 0);
            self.lines.posless_top_count[line_idx] = 0;
            self.lines.posless_total_orders[line_idx] = 0;
            return None;
        }
        let root_node = self.mark_pair_arena[cur_root as usize];
        if root_node.avl_left == EMPTY_NODE && root_node.avl_right == EMPTY_NODE {
            let last_pair = (root_node.mark, root_node.index);
            self.lines.posless_heap_root[line_idx] = EMPTY_NODE;
            self.unlink_mark_pair_node(cur_root);
            self.lines.posless_top_pair[line_idx] = last_pair;
            self.lines.posless_top_count[line_idx] = next_total;
            return Some(last_pair);
        }
        if pair == old_top_pair {
            if deleted_node {
                let top_idx = self.avl_max(cur_root);
                let top_node = self.mark_pair_arena[top_idx as usize];
                let top_pair = (top_node.mark, top_node.index);
                self.lines.posless_top_pair[line_idx] = top_pair;
                self.lines.posless_top_count[line_idx] = top_node.count;
                Some(top_pair)
            } else {
                if let Some(next_c) = decremented_count {
                    self.lines.posless_top_count[line_idx] = next_c;
                }
                Some(old_top_pair)
            }
        } else {
            Some(old_top_pair)
        }
    }

    #[inline]
    pub(super) fn posless_remove_order(
        &mut self,
        line_idx: usize,
        pair: (u128, u128),
        defer_materialize: bool,
    ) -> Option<(u128, u128)> {
        let total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            return None;
        }
        if total == 1 {
            self.free_line_mark_heap(line_idx);
            self.lines.posless_top_pair[line_idx] = (0, 0);
            self.lines.posless_top_count[line_idx] = 0;
            self.lines.posless_total_orders[line_idx] = 0;
            return None;
        }
        let next_total = total - 1;
        let root = self.lines.posless_heap_root[line_idx];
        if root == EMPTY_NODE {
            let top_count = self.lines.posless_top_count[line_idx];
            if top_count == 0 {
                self.lines.posless_total_orders[line_idx] = next_total;
                return None;
            }
            let top_pair = self.lines.posless_top_pair[line_idx];
            if pair != top_pair {
                self.lines.posless_total_orders[line_idx] = next_total;
                return Some(top_pair);
            }
            if top_count > 1 {
                self.lines.posless_top_count[line_idx] = top_count - 1;
                self.lines.posless_total_orders[line_idx] = next_total;
                return Some(top_pair);
            }
            if defer_materialize {
                self.lines.posless_top_count[line_idx] = 0;
                self.lines.posless_total_orders[line_idx] = next_total;
                return None;
            }
            self.materialize_line_mark_heap(line_idx);
            if self.lines.posless_total_orders[line_idx] == 0 {
                return None;
            }
            return Some(self.lines.posless_top_pair[line_idx]);
        }

        self.posless_remove_order_avl(line_idx, root, pair, next_total)
    }

    #[inline]
    pub(super) fn apply_positionless_transition_mark_or_stale(
        &mut self,
        line: &mut LineAggregate,
        line_idx: usize,
    ) -> bool {
        let mut total = self.lines.posless_total_orders[line_idx];
        if total == 0 {
            return false;
        }
        if self.lines.posless_top_count[line_idx] == 0 {
            self.materialize_line_mark_heap(line_idx);
            total = self.lines.posless_total_orders[line_idx];
            if total == 0 {
                return false;
            }
        }
        let top_pair = self.lines.posless_top_pair[line_idx];
        let top_count = self.lines.posless_top_count[line_idx];
        if self.lines.resting_marks_dirty[line_idx] {
            let synced_ok = matches!(
                self.lines.resting_synced_mark[line_idx],
                LineSyncedMark::Known { mark, index } if (mark, index) == top_pair
            );
            if top_count < total
                || top_pair != (line.mark_price_ticks, line.index_price_ticks)
                || !synced_ok
            {
                line.orders_stale = true;
                return true;
            }
            return false;
        }
        if !line.orders_stale {
            line.mark_price_ticks = top_pair.0;
            line.index_price_ticks = top_pair.1;
        }
        false
    }
}
