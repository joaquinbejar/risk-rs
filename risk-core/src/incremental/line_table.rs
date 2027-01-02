//! Per-instrument line aggregates, slab arenas, and open-addressing lookup tables.

use super::cache::IncrementalAccountCache;
use super::rate::Leverage;
use crate::traits::{FeeScheduleIdentity, RestingOrderExposure};
use crate::types::{
    FeeTreatment, InstrumentId, InstrumentKind, NewOrderInput, PositionEntry, RiskError,
    SellFeeBound, Side,
};

/// Cached per-instrument aggregate state for O(1) incremental additive evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct LineAggregate {
    pub(super) instrument_id: InstrumentId,
    pub(super) kind: InstrumentKind,
    pub(super) q_lots: i64,
    pub(super) basis_quanta: i128,
    pub(super) mark_price_ticks: u128,
    pub(super) index_price_ticks: u128,
    pub(super) lot_size: u128,
    pub(super) contract_num: u128,
    pub(super) contract_den: u128,
    pub(super) tick_size: u128,
    pub(super) buys_lots: u64,
    pub(super) sells_lots: u64,
    pub(super) reducing_buys: u64,
    pub(super) reducing_sells: u64,
    pub(super) res_quanta: i128,
    pub(super) frag_loss_sum: i128,
    pub(super) raw_loss_pos_sum: i128,
    pub(super) cash_buy_net: i128,
    pub(super) cash_sell_net: i128,
    pub(super) value_old: i128,
    pub(super) value_new: i128,
    pub(super) dv_quanta: i128,
    pub(super) im0: i128,
    pub(super) mm0: i128,
    pub(super) im_b: i128,
    pub(super) im_s: i128,
    pub(super) im_req: i128,
    pub(super) mm_req: i128,
    pub(super) req_line: i128,
    pub(super) line_abs: u128,
    pub(super) pos_entry_hash: u64,
    pub(super) rest_entry_hash: u64,
    pub(super) rev: u64,
    pub(super) pos_count: u32,
    pub(super) orders_stale: bool,
    pub(super) pos_mark_unknown: bool,
    pub(super) accum_bad: bool,
    pub(super) bad_line: bool,
    pub(super) leverage: Option<Leverage>,
}

impl LineAggregate {
    #[inline]
    pub(super) fn from_position(pos: &PositionEntry, pos_hash: u64) -> Self {
        Self {
            instrument_id: pos.instrument_id,
            kind: pos.kind,
            q_lots: pos.position_lots,
            basis_quanta: pos.basis_quanta,
            mark_price_ticks: pos.mark_price_ticks,
            index_price_ticks: pos.index_price_ticks,
            lot_size: pos.lot_size,
            contract_num: pos.contract_num,
            contract_den: pos.contract_den,
            tick_size: pos.tick_size,
            pos_entry_hash: pos_hash,
            pos_count: 1,
            ..Self::default()
        }
    }

    #[inline]
    pub(super) fn from_resting(ord: &RestingOrderExposure) -> Self {
        Self {
            instrument_id: ord.instrument_id,
            kind: ord.kind,
            q_lots: 0,
            mark_price_ticks: ord.mark_price_ticks,
            index_price_ticks: ord.index_price_ticks,
            lot_size: ord.lot_size,
            contract_num: ord.contract_num,
            contract_den: ord.contract_den,
            tick_size: ord.tick_size,
            ..Self::default()
        }
    }

    #[inline]
    pub(super) fn from_candidate(cand: &NewOrderInput) -> Self {
        Self {
            instrument_id: cand.instrument_id,
            kind: cand.kind,
            q_lots: 0,
            mark_price_ticks: cand.mark_price_ticks,
            index_price_ticks: cand.index_price_ticks,
            lot_size: cand.lot_size,
            contract_num: cand.contract_num,
            contract_den: cand.contract_den,
            tick_size: cand.tick_size,
            ..Self::default()
        }
    }

    /// Attaches the leverage chosen for the instrument of a new line.
    #[inline]
    pub(super) const fn with_leverage(mut self, leverage: Option<Leverage>) -> Self {
        self.leverage = leverage;
        self
    }

    #[inline]
    pub(super) fn is_empty_line(&self) -> bool {
        self.pos_count == 0
            && self.q_lots == 0
            && self.buys_lots == 0
            && self.sells_lots == 0
            && self.res_quanta == 0
            && self.frag_loss_sum == 0
            && self.raw_loss_pos_sum == 0
    }

    #[inline]
    pub(super) const fn is_positionless(&self) -> bool {
        self.pos_count == 0 && self.q_lots == 0
    }

    #[inline]
    pub(super) const fn is_stale(&self) -> bool {
        self.orders_stale || self.pos_mark_unknown
    }

    #[inline]
    pub(super) fn terms_valid(&self) -> bool {
        self.lot_size > 0
            && self.contract_num > 0
            && self.contract_den > 0
            && self.tick_size > 0
            && (self.kind == InstrumentKind::Option || self.mark_price_ticks > 0)
    }

    pub(super) fn apply_resting_order(&mut self, cash_quantum: u128, ord: &RestingOrderExposure) {
        if ord.lot_size == 0
            || ord.contract_num == 0
            || ord.contract_den == 0
            || ord.tick_size == 0
            || (ord.kind != InstrumentKind::Option && ord.mark_price_ticks == 0)
        {
            self.accum_bad = true;
            return;
        }
        match ord.side {
            Side::Buy => {
                let Some(next_b) = self.buys_lots.checked_add(ord.qty_lots) else {
                    self.accum_bad = true;
                    return;
                };
                self.buys_lots = next_b;
                if self.q_lots < 0 {
                    let Some(next_rb) = self.reducing_buys.checked_add(ord.qty_lots) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.reducing_buys = next_rb;
                }
            }
            Side::Sell => {
                let Some(next_s) = self.sells_lots.checked_add(ord.qty_lots) else {
                    self.accum_bad = true;
                    return;
                };
                self.sells_lots = next_s;
                if self.q_lots > 0 {
                    let Some(next_rs) = self.reducing_sells.checked_add(ord.qty_lots) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.reducing_sells = next_rs;
                }
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            let Some(next_res) = self.res_quanta.checked_add(ord.res_quanta) else {
                self.accum_bad = true;
                return;
            };
            self.res_quanta = next_res;
        } else {
            let Some(next_frag) = self.frag_loss_sum.checked_add(ord.frag_loss_quanta) else {
                self.accum_bad = true;
                return;
            };
            self.frag_loss_sum = next_frag;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            let Some(next_raw) = self.raw_loss_pos_sum.checked_add(raw_pos) else {
                self.accum_bad = true;
                return;
            };
            self.raw_loss_pos_sum = next_raw;
            let Ok(cash_move) = IncrementalAccountCache::order_cash_signed_cq(
                cash_quantum,
                ord.side,
                ord.qty_lots,
                ord.limit_price_ticks,
                ord.lot_size,
                ord.contract_num,
                ord.contract_den,
            ) else {
                self.accum_bad = true;
                return;
            };
            match ord.side {
                Side::Buy => {
                    let Some(next_cb) = self.cash_buy_net.checked_add(cash_move) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.cash_buy_net = next_cb;
                }
                Side::Sell => {
                    let Some(next_cs) = self.cash_sell_net.checked_add(cash_move) else {
                        self.accum_bad = true;
                        return;
                    };
                    self.cash_sell_net = next_cs;
                }
            }
        }
    }

    pub(super) fn apply_resting_order_checked(
        &mut self,
        cash_quantum: u128,
        ord: &RestingOrderExposure,
    ) -> Result<(), RiskError> {
        let cash_move =
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                0
            } else {
                IncrementalAccountCache::order_cash_signed_cq(
                    cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?
            };
        match ord.side {
            Side::Buy => {
                self.buys_lots = self
                    .buys_lots
                    .checked_add(ord.qty_lots)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                if self.q_lots < 0 {
                    self.reducing_buys = self.reducing_buys.saturating_add(ord.qty_lots);
                }
            }
            Side::Sell => {
                self.sells_lots = self
                    .sells_lots
                    .checked_add(ord.qty_lots)
                    .ok_or(RiskError::ArithmeticOverflow)?;
                if self.q_lots > 0 {
                    self.reducing_sells = self.reducing_sells.saturating_add(ord.qty_lots);
                }
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            self.res_quanta = self
                .res_quanta
                .checked_add(ord.res_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
        } else {
            self.frag_loss_sum = self
                .frag_loss_sum
                .checked_add(ord.frag_loss_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            self.raw_loss_pos_sum = self
                .raw_loss_pos_sum
                .checked_add(raw_pos)
                .ok_or(RiskError::ArithmeticOverflow)?;
            match ord.side {
                Side::Buy => {
                    self.cash_buy_net = self
                        .cash_buy_net
                        .checked_add(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    self.cash_sell_net = self
                        .cash_sell_net
                        .checked_add(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn remove_resting_order_checked(
        &mut self,
        cash_quantum: u128,
        ord: &RestingOrderExposure,
    ) -> Result<(), RiskError> {
        let cash_move =
            if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
                0
            } else {
                IncrementalAccountCache::order_cash_signed_cq(
                    cash_quantum,
                    ord.side,
                    ord.qty_lots,
                    ord.limit_price_ticks,
                    ord.lot_size,
                    ord.contract_num,
                    ord.contract_den,
                )?
            };
        match ord.side {
            Side::Buy => {
                if self.buys_lots < ord.qty_lots {
                    return Err(RiskError::InvalidInput("remove_order exceeds buys_lots"));
                }
                self.buys_lots -= ord.qty_lots;
                self.reducing_buys = self.reducing_buys.saturating_sub(ord.qty_lots);
            }
            Side::Sell => {
                if self.sells_lots < ord.qty_lots {
                    return Err(RiskError::InvalidInput("remove_order exceeds sells_lots"));
                }
                self.sells_lots -= ord.qty_lots;
                self.reducing_sells = self.reducing_sells.saturating_sub(ord.qty_lots);
            }
        }
        if ord.res_excluded && ord.kind == InstrumentKind::Spot && ord.side == Side::Buy {
            self.res_quanta = self
                .res_quanta
                .checked_sub(ord.res_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
        } else {
            self.frag_loss_sum = self
                .frag_loss_sum
                .checked_sub(ord.frag_loss_quanta)
                .ok_or(RiskError::ArithmeticOverflow)?;
            let raw_pos = if ord.raw_loss_quanta > 0 {
                ord.raw_loss_quanta
            } else {
                0
            };
            self.raw_loss_pos_sum = self
                .raw_loss_pos_sum
                .checked_sub(raw_pos)
                .ok_or(RiskError::ArithmeticOverflow)?;
            match ord.side {
                Side::Buy => {
                    self.cash_buy_net = self
                        .cash_buy_net
                        .checked_sub(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    self.cash_sell_net = self
                        .cash_sell_net
                        .checked_sub(cash_move)
                        .ok_or(RiskError::ArithmeticOverflow)?;
                }
            }
        }
        if self.buys_lots == 0 && self.sells_lots == 0 {
            if self.frag_loss_sum != 0 || self.raw_loss_pos_sum != 0 {
                return Err(RiskError::InvalidInput(
                    "remaining non-zero resting loss sums on empty line",
                ));
            }
            self.orders_stale = false;
        }
        Ok(())
    }
}

#[inline]
pub(super) const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[derive(Debug, Clone)]
pub(super) struct InstSlotMap {
    pub(super) entries: Vec<Option<(u64, usize)>>,
    pub(super) len: usize,
}

impl InstSlotMap {
    pub(super) fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    pub(super) fn get(&self, key: u64) -> Option<usize> {
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, val)) if k == key => return Some(val),
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
    }

    #[cold]
    pub(super) fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut new_entries = vec![None; new_cap];
        for item in self.entries.iter().flatten() {
            let (k, v) = *item;
            let mut idx = (splitmix64(k) as usize) & mask;
            while new_entries[idx].is_some() {
                idx = (idx + 1) & mask;
            }
            new_entries[idx] = Some((k, v));
        }
        self.entries = new_entries;
    }

    #[inline]
    pub(super) fn insert(&mut self, key: u64, slot: usize) -> Option<usize> {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match &mut self.entries[idx] {
                Some((k, val)) if *k == key => {
                    let prev = *val;
                    *val = slot;
                    return Some(prev);
                }
                Some(_) => idx = (idx + 1) & mask,
                slot_ref @ None => {
                    *slot_ref = Some((key, slot));
                    self.len += 1;
                    return None;
                }
            }
        }
    }

    #[inline]
    pub(super) fn remove(&mut self, key: u64) -> Option<usize> {
        let cap = self.entries.len();
        let mask = cap - 1;
        let mut idx = (splitmix64(key) as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, _)) if k == key => break,
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
        let removed = self.entries[idx].take().map(|(_, v)| v);
        self.len -= 1;

        let mut hole = idx;
        let mut cur = (hole + 1) & mask;
        while let Some((k, v)) = self.entries[cur] {
            let natural = (splitmix64(k) as usize) & mask;
            let dist_hole = hole.wrapping_sub(natural) & mask;
            let dist_cur = cur.wrapping_sub(natural) & mask;
            if dist_hole < dist_cur {
                self.entries[hole] = Some((k, v));
                self.entries[cur] = None;
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }
        removed
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        if self.len > 0 {
            self.entries.fill(None);
            self.len = 0;
        }
    }
}

pub(super) const EMPTY_NODE: u32 = u32::MAX;
pub(super) const BUCKET_HEAD_TAG: u32 = 1_u32 << 31;
pub(super) const INITIAL_RESTING_BUCKETS: usize = 128;
pub(super) const MAX_RESERVABLE_NODES: usize = 1_usize << 29;

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReserveStep {
    RestingArena,
    ShapeArena,
    MarkPairArena,
    MarkPairMaterializeBuf,
    MarkPairMaterializeScratch,
    RestingBucketsReserve,
    ShapeBucketsReserve,
    MarkPairBucketsReserve,
    BucketsFillAndRehash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineSyncedMark {
    Clean,
    Known { mark: u128, index: u128 },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RestingNode {
    pub(super) ord: RestingOrderExposure,
    pub(super) entry_hash: u64,
    pub(super) sync_epoch: u32,
    pub(super) cur_mult: u32,
    pub(super) stale_mult: u32,
    pub(super) shape_node: u32,
    pub(super) line_prev: u32,
    pub(super) line_next: u32,
    pub(super) bucket_prev: u32,
    pub(super) bucket_next: u32,
    pub(super) shape_member_prev: u32,
    pub(super) shape_member_next: u32,
}

impl RestingNode {
    #[inline]
    pub(super) const fn total_mult(&self) -> u32 {
        self.cur_mult.saturating_add(self.stale_mult)
    }

    #[inline]
    pub(super) fn normalize(&mut self, line_epoch: u32) {
        if self.sync_epoch != line_epoch {
            self.stale_mult = self.stale_mult.saturating_add(self.cur_mult);
            self.cur_mult = 0;
            self.sync_epoch = line_epoch;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ShapeNode {
    pub(super) shape_hash: u64,
    pub(super) total_mult: u32,
    pub(super) tail_exact: u32,
    pub(super) line_idx: u32,
    pub(super) head_exact: u32,
    pub(super) bucket_prev: u32,
    pub(super) bucket_next: u32,
}

pub(super) const LINE_IDX_MASK: u32 = 0x3FFF_FFFF;
pub(super) const AVL_BF_SHIFT: u32 = 30;
pub(super) const AVL_BF_BALANCED: u32 = 0;
pub(super) const AVL_BF_LEFT_HEAVY: u32 = 1;
pub(super) const AVL_BF_RIGHT_HEAVY: u32 = 2;

#[derive(Debug, Clone, Copy)]
pub(super) struct MarkPairNode {
    pub(super) mark: u128,
    pub(super) index: u128,
    pub(super) count: u64,
    pub(super) line_idx_and_bf: u32,
    pub(super) avl_left: u32,
    pub(super) avl_right: u32,
    pub(super) avl_parent: u32,
    pub(super) bucket_prev: u32,
    pub(super) bucket_next: u32,
}

impl MarkPairNode {
    #[inline]
    pub(super) const fn line_idx(self) -> u32 {
        self.line_idx_and_bf & LINE_IDX_MASK
    }

    #[inline]
    pub(super) const fn bf(self) -> i8 {
        match self.line_idx_and_bf >> AVL_BF_SHIFT {
            AVL_BF_LEFT_HEAVY => -1,
            AVL_BF_RIGHT_HEAVY => 1,
            _ => 0,
        }
    }

    #[inline]
    pub(super) fn set_bf(&mut self, bf: i8) {
        let bits = match bf {
            -1 => AVL_BF_LEFT_HEAVY,
            1 => AVL_BF_RIGHT_HEAVY,
            _ => AVL_BF_BALANCED,
        };
        self.line_idx_and_bf = (self.line_idx_and_bf & LINE_IDX_MASK) | (bits << AVL_BF_SHIFT);
    }
}

const _: () = assert!(core::mem::size_of::<RestingNode>() == 240);
const _: () = assert!(core::mem::size_of::<ShapeNode>() == 32);
const _: () = assert!(core::mem::size_of::<MarkPairNode>() == 64);

#[derive(Debug, Clone, Copy)]
pub(super) struct LineSlot {
    pub(super) active: bool,
    pub(super) active_pos: u32,
    pub(super) line: LineAggregate,
}

#[derive(Debug, Clone)]
pub(super) struct LineTable {
    pub(super) slab: Vec<LineSlot>,
    pub(super) active_lines: Vec<u32>,
    pub(super) overlay_memos: Vec<Option<LineOverlayMemo>>,
    pub(super) resting_heads: Vec<u32>,
    pub(super) resting_marks_dirty: Vec<bool>,
    pub(super) resting_synced_mark: Vec<LineSyncedMark>,
    pub(super) resting_sync_epoch: Vec<u32>,
    pub(super) shape_indexed: Vec<bool>,
    pub(super) posless_top_pair: Vec<(u128, u128)>,
    pub(super) posless_top_count: Vec<u64>,
    pub(super) posless_total_orders: Vec<u64>,
    pub(super) posless_heap_root: Vec<u32>,
    pub(super) posless_heap_nodes: Vec<u32>,
    pub(super) free_slots: Vec<usize>,
    pub(super) map: InstSlotMap,
}

impl LineTable {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            slab: Vec::with_capacity(cap),
            active_lines: Vec::with_capacity(cap),
            overlay_memos: Vec::with_capacity(cap),
            resting_heads: Vec::with_capacity(cap),
            resting_marks_dirty: Vec::with_capacity(cap),
            resting_synced_mark: Vec::with_capacity(cap),
            resting_sync_epoch: Vec::with_capacity(cap),
            shape_indexed: Vec::with_capacity(cap),
            posless_top_pair: Vec::with_capacity(cap),
            posless_top_count: Vec::with_capacity(cap),
            posless_total_orders: Vec::with_capacity(cap),
            posless_heap_root: Vec::with_capacity(cap),
            posless_heap_nodes: Vec::with_capacity(cap),
            free_slots: Vec::with_capacity(cap.min(64)),
            map: InstSlotMap::with_capacity(cap),
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        if self.map.len != 0 {
            if self.map.len.saturating_mul(4) >= self.map.entries.len()
                || self.map.entries.len() <= 1024
            {
                self.map.clear();
            } else {
                for &idx in &self.active_lines {
                    let slot = &self.slab[idx as usize];
                    if slot.active {
                        self.map.remove(slot.line.instrument_id.0);
                    }
                }
            }
        }
        self.slab.clear();
        self.active_lines.clear();
        self.overlay_memos.clear();
        self.resting_heads.clear();
        self.resting_marks_dirty.clear();
        self.resting_synced_mark.clear();
        self.resting_sync_epoch.clear();
        self.shape_indexed.clear();
        self.posless_top_pair.clear();
        self.posless_top_count.clear();
        self.posless_total_orders.clear();
        self.posless_heap_root.clear();
        self.posless_heap_nodes.clear();
        self.free_slots.clear();
    }

    #[inline]
    pub(super) fn get(&self, inst: InstrumentId) -> Option<&LineAggregate> {
        let idx = self.map.get(inst.0)?;
        Some(&self.slab[idx].line)
    }

    #[inline]
    pub(super) fn get_idx(&self, inst: InstrumentId) -> Option<usize> {
        self.map.get(inst.0)
    }

    #[inline]
    pub(super) fn get_by_idx(&self, idx: usize) -> &LineAggregate {
        &self.slab[idx].line
    }

    #[inline]
    pub(super) fn get_mut(&mut self, inst: InstrumentId) -> Option<&mut LineAggregate> {
        let idx = self.map.get(inst.0)?;
        Some(&mut self.slab[idx].line)
    }

    #[inline]
    pub(super) fn get_idx_and_mut(
        &mut self,
        inst: InstrumentId,
    ) -> Option<(usize, &mut LineAggregate)> {
        let idx = self.map.get(inst.0)?;
        Some((idx, &mut self.slab[idx].line))
    }

    #[inline]
    pub(super) fn upsert_with_idx(
        &mut self,
        inst: InstrumentId,
        line: LineAggregate,
    ) -> (usize, &mut LineAggregate) {
        if let Some(idx) = self.map.get(inst.0) {
            self.slab[idx].line = line;
            return (idx, &mut self.slab[idx].line);
        }
        let active_pos = self.active_lines.len() as u32;
        let idx = if let Some(free) = self.free_slots.pop() {
            self.slab[free] = LineSlot {
                active: true,
                active_pos,
                line,
            };
            self.overlay_memos[free] = None;
            self.resting_heads[free] = EMPTY_NODE;
            self.resting_marks_dirty[free] = false;
            self.resting_synced_mark[free] = LineSyncedMark::Clean;
            self.resting_sync_epoch[free] = 0;
            self.shape_indexed[free] = false;
            self.posless_top_pair[free] = (0, 0);
            self.posless_top_count[free] = 0;
            self.posless_total_orders[free] = 0;
            self.posless_heap_root[free] = EMPTY_NODE;
            self.posless_heap_nodes[free] = 0;
            free
        } else {
            let idx = self.slab.len();
            self.slab.push(LineSlot {
                active: true,
                active_pos,
                line,
            });
            self.overlay_memos.push(None);
            self.resting_heads.push(EMPTY_NODE);
            self.resting_marks_dirty.push(false);
            self.resting_synced_mark.push(LineSyncedMark::Clean);
            self.resting_sync_epoch.push(0);
            self.shape_indexed.push(false);
            self.posless_top_pair.push((0, 0));
            self.posless_top_count.push(0);
            self.posless_total_orders.push(0);
            self.posless_heap_root.push(EMPTY_NODE);
            self.posless_heap_nodes.push(0);
            idx
        };
        self.active_lines.push(idx as u32);
        self.map.insert(inst.0, idx);
        (idx, &mut self.slab[idx].line)
    }

    #[inline]
    pub(super) fn upsert(&mut self, inst: InstrumentId, line: LineAggregate) -> &mut LineAggregate {
        self.upsert_with_idx(inst, line).1
    }

    #[inline]
    pub(super) fn remove(&mut self, inst: InstrumentId) {
        if let Some(idx) = self.map.remove(inst.0) {
            let pos = self.slab[idx].active_pos as usize;
            self.slab[idx].active = false;
            self.slab[idx].active_pos = EMPTY_NODE;
            self.active_lines.swap_remove(pos);
            if pos < self.active_lines.len() {
                let moved_idx = self.active_lines[pos] as usize;
                self.slab[moved_idx].active_pos = pos as u32;
            }
            self.overlay_memos[idx] = None;
            self.resting_heads[idx] = EMPTY_NODE;
            self.resting_marks_dirty[idx] = false;
            self.resting_synced_mark[idx] = LineSyncedMark::Clean;
            self.resting_sync_epoch[idx] = 0;
            self.shape_indexed[idx] = false;
            self.posless_top_pair[idx] = (0, 0);
            self.posless_top_count[idx] = 0;
            self.posless_total_orders[idx] = 0;
            self.posless_heap_root[idx] = EMPTY_NODE;
            self.posless_heap_nodes[idx] = 0;
            self.free_slots.push(idx);
        }
    }

    #[inline]
    pub(super) fn values(&self) -> impl Iterator<Item = &LineAggregate> {
        self.active_lines
            .iter()
            .map(|&idx| &self.slab[idx as usize].line)
    }
}

#[derive(Clone, Copy)]
pub(super) struct CachedPerLotTerms {
    pub(super) side: Side,
    pub(super) limit_price_ticks: u128,
    pub(super) d_lot: i128,
    pub(super) fee_ind: i128,
    pub(super) pos_per_lot: i128,
    pub(super) spot_buy_per_lot_res: i128,
}

pub(super) struct LineRestingScanCtx<'a> {
    pub(super) existing: &'a LineAggregate,
    pub(super) mark_ticks: u128,
    pub(super) index_ticks: u128,
    pub(super) cash_quantum: u128,
    pub(super) fee_treatment: FeeTreatment,
    pub(super) require_matching_order_marks: bool,
    pub(super) allow_stored_order_losses: bool,
    pub(super) compute_hash: bool,
}

#[derive(Default)]
pub(super) struct LineRestingAcc {
    pub(super) buys_lots: u64,
    pub(super) sells_lots: u64,
    pub(super) res_quanta: i128,
    pub(super) cash_buy_net: i128,
    pub(super) cash_sell_net: i128,
    pub(super) frag_loss_sum: i128,
    pub(super) raw_loss_pos_sum: i128,
    pub(super) rest_entry_hash: u64,
    pub(super) used_fee_model: bool,
    pub(super) cached_sell_bound: Option<SellFeeBound>,
    pub(super) last_terms: Option<CachedPerLotTerms>,
}

pub(super) struct LineRestingPatch {
    pub(super) frag_loss_sum: i128,
    pub(super) raw_loss_pos_sum: i128,
    pub(super) rest_entry_hash: u64,
    pub(super) used_fee_model: bool,
}

pub(super) enum LineRestingScan {
    Matched(LineRestingPatch),
    Mismatch,
    Overflow,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct LineOverlayMemo {
    pub(super) line_rev: u64,
    pub(super) mark_price_ticks: u128,
    pub(super) index_price_ticks: u128,
    pub(super) has_resting_orders: bool,
    pub(super) used_fee_model: bool,
    pub(super) fee_identity: Option<FeeScheduleIdentity>,
    pub(super) overlaid_line: LineAggregate,
}
