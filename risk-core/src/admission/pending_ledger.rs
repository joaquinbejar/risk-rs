//! O(1) indexed ledger of active unsettled `PendingHold` scope contributions.

use super::slot_table::{DENSE_LIMIT, SlotHashTable};
use crate::types::{InstrumentId, ScopeKey, Side};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct PendingScopeStats {
    pub(super) open_orders: u32,
    pub(super) buy_notional: u128,
    pub(super) sell_notional: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct PendingScopeInstLots {
    pub(super) buy_lots: u64,
    pub(super) sell_lots: u64,
}

#[inline]
pub(super) const fn scope_key_parts(scope: ScopeKey) -> (u8, u64) {
    match scope {
        ScopeKey::Global => (0, 0),
        ScopeKey::Venue(v) => (1, v.0),
        ScopeKey::Account(a) => (2, a.0),
        ScopeKey::Strategy(s) => (3, s.0),
        ScopeKey::Underlying(u) => (4, u.0),
        ScopeKey::Instrument(i) => (5, i.0),
    }
}

/// O(1) indexed ledger of active unsettled [`PendingHold`] contributions per scope and
/// `(scope, instrument)`, mirroring `ScopeOrderLedger` dense `< 4_096` tables + `SlotHashTable`
/// sparse slabs (zero `BTreeMap`, zero hot-path allocations once pre-registered).
#[derive(Debug, Clone)]
pub(super) struct PendingScopeLedger {
    pub(super) global: PendingScopeStats,
    pub(super) venues: Vec<PendingScopeStats>,
    pub(super) accounts: Vec<PendingScopeStats>,
    pub(super) strategies: Vec<PendingScopeStats>,
    pub(super) underlyings: Vec<PendingScopeStats>,
    pub(super) instruments: Vec<PendingScopeStats>,
    pub(super) sparse_stats: Vec<PendingScopeStats>,
    pub(super) sparse_stats_map: SlotHashTable<(u64, u64)>,
    pub(super) global_inst: Vec<PendingScopeInstLots>,
    pub(super) instruments_inst: Vec<PendingScopeInstLots>,
    pub(super) inst_lots_vec: Vec<PendingScopeInstLots>,
    pub(super) inst_lots_map: SlotHashTable<(u8, u64, u64)>,
}

impl PendingScopeLedger {
    pub(super) fn with_capacity(sparse_scopes: usize, inst_lots_cap: usize) -> Self {
        Self {
            global: PendingScopeStats::default(),
            venues: Vec::new(),
            accounts: Vec::new(),
            strategies: Vec::new(),
            underlyings: Vec::new(),
            instruments: Vec::new(),
            sparse_stats: Vec::with_capacity(sparse_scopes),
            sparse_stats_map: SlotHashTable::with_capacity(sparse_scopes),
            global_inst: Vec::new(),
            instruments_inst: Vec::new(),
            inst_lots_vec: Vec::with_capacity(inst_lots_cap),
            inst_lots_map: SlotHashTable::with_capacity(inst_lots_cap),
        }
    }

    pub(super) fn reserve(&mut self, additional_sparse_scopes: usize, additional_inst_lots: usize) {
        self.sparse_stats.reserve(additional_sparse_scopes);
        self.sparse_stats_map.reserve(
            self.sparse_stats_map
                .len
                .saturating_add(additional_sparse_scopes),
        );
        self.inst_lots_vec.reserve(additional_inst_lots);
        self.inst_lots_map
            .reserve(self.inst_lots_map.len.saturating_add(additional_inst_lots));
    }

    #[inline]
    pub(super) fn get_stats(&self, scope: ScopeKey) -> Option<&PendingScopeStats> {
        let (vec_ref, raw_id) = match scope {
            ScopeKey::Global => return Some(&self.global),
            ScopeKey::Venue(v) => (&self.venues, v.0),
            ScopeKey::Account(a) => (&self.accounts, a.0),
            ScopeKey::Strategy(s) => (&self.strategies, s.0),
            ScopeKey::Underlying(u) => (&self.underlyings, u.0),
            ScopeKey::Instrument(i) => (&self.instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id)
            && idx < DENSE_LIMIT
        {
            return vec_ref.get(idx);
        }
        let (tag, id) = scope_key_parts(scope);
        self.sparse_stats_map
            .get((u64::from(tag), id))
            .map(|slot| &self.sparse_stats[slot])
    }

    #[inline]
    pub(super) fn stats_mut(&mut self, scope: ScopeKey) -> &mut PendingScopeStats {
        let (vec_ref, raw_id) = match scope {
            ScopeKey::Global => return &mut self.global,
            ScopeKey::Venue(v) => (&mut self.venues, v.0),
            ScopeKey::Account(a) => (&mut self.accounts, a.0),
            ScopeKey::Strategy(s) => (&mut self.strategies, s.0),
            ScopeKey::Underlying(u) => (&mut self.underlyings, u.0),
            ScopeKey::Instrument(i) => (&mut self.instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id)
            && idx < DENSE_LIMIT
        {
            if idx >= vec_ref.len() {
                vec_ref.resize(idx + 1, PendingScopeStats::default());
            }
            return &mut vec_ref[idx];
        }
        let (tag, id) = scope_key_parts(scope);
        let key = (u64::from(tag), id);
        let slot = if let Some(s) = self.sparse_stats_map.get(key) {
            s
        } else {
            let s = self.sparse_stats.len();
            self.sparse_stats.push(PendingScopeStats::default());
            self.sparse_stats_map.insert(key, s);
            s
        };
        &mut self.sparse_stats[slot]
    }

    #[inline]
    pub(super) fn get_inst_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Option<&PendingScopeInstLots> {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < DENSE_LIMIT
                {
                    return self.global_inst.get(idx);
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < DENSE_LIMIT
                {
                    return self.instruments_inst.get(idx);
                }
            }
            _ => {}
        }
        let (tag, id) = scope_key_parts(scope);
        self.inst_lots_map
            .get((tag, id, instrument.0))
            .map(|slot| &self.inst_lots_vec[slot])
    }

    #[inline]
    pub(super) fn inst_lots_mut(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> &mut PendingScopeInstLots {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < DENSE_LIMIT
                {
                    if idx >= self.global_inst.len() {
                        self.global_inst
                            .resize(idx + 1, PendingScopeInstLots::default());
                    }
                    return &mut self.global_inst[idx];
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < DENSE_LIMIT
                {
                    if idx >= self.instruments_inst.len() {
                        self.instruments_inst
                            .resize(idx + 1, PendingScopeInstLots::default());
                    }
                    return &mut self.instruments_inst[idx];
                }
            }
            _ => {}
        }
        let (tag, id) = scope_key_parts(scope);
        let key = (tag, id, instrument.0);
        let slot = if let Some(s) = self.inst_lots_map.get(key) {
            s
        } else {
            let s = self.inst_lots_vec.len();
            self.inst_lots_vec.push(PendingScopeInstLots::default());
            self.inst_lots_map.insert(key, s);
            s
        };
        &mut self.inst_lots_vec[slot]
    }

    pub(super) fn register_scope(&mut self, scope: ScopeKey) {
        let _ = self.stats_mut(scope);
        if let ScopeKey::Instrument(id) = scope {
            let _ = self.inst_lots_mut(scope, id);
        }
    }

    pub(super) fn register_scope_instrument(&mut self, scope: ScopeKey, instrument: InstrumentId) {
        let _ = self.stats_mut(scope);
        let _ = self.inst_lots_mut(scope, instrument);
    }

    pub(super) fn register_scope_chain(&mut self, chain: &[ScopeKey; 6], instrument: InstrumentId) {
        for &scope in chain {
            self.register_scope_instrument(scope, instrument);
        }
    }

    #[inline]
    pub(super) fn scope_totals(&self, scope: ScopeKey) -> (u32, u128, u128) {
        self.get_stats(scope).map_or((0, 0, 0), |s| {
            (s.open_orders, s.buy_notional, s.sell_notional)
        })
    }

    #[inline]
    pub(super) fn inst_lots(&self, scope: ScopeKey, instrument: InstrumentId) -> (u64, u64) {
        self.get_inst_lots(scope, instrument)
            .map_or((0, 0), |e| (e.buy_lots, e.sell_lots))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn add_pending(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        delta_open: u32,
        delta_buys: u64,
        delta_sells: u64,
        extra_notional: u128,
    ) -> [usize; 6] {
        let mut slots = [usize::MAX; 6];
        let update_stats = delta_open > 0 || extra_notional > 0;
        let update_lots = delta_buys > 0 || delta_sells > 0;
        for (i, &scope) in chain.iter().enumerate() {
            if update_stats {
                let s = self.stats_mut(scope);
                s.open_orders = s.open_orders.saturating_add(delta_open);
                match side {
                    Side::Buy => s.buy_notional = s.buy_notional.saturating_add(extra_notional),
                    Side::Sell => s.sell_notional = s.sell_notional.saturating_add(extra_notional),
                }
            }
            if update_lots {
                match scope {
                    ScopeKey::Global => {
                        if let Ok(idx) = usize::try_from(instrument.0)
                            && idx < DENSE_LIMIT
                        {
                            if idx >= self.global_inst.len() {
                                self.global_inst
                                    .resize(idx + 1, PendingScopeInstLots::default());
                            }
                            let e = &mut self.global_inst[idx];
                            e.buy_lots = e.buy_lots.saturating_add(delta_buys);
                            e.sell_lots = e.sell_lots.saturating_add(delta_sells);
                            continue;
                        }
                    }
                    ScopeKey::Instrument(id) if id == instrument => {
                        if let Ok(idx) = usize::try_from(id.0)
                            && idx < DENSE_LIMIT
                        {
                            if idx >= self.instruments_inst.len() {
                                self.instruments_inst
                                    .resize(idx + 1, PendingScopeInstLots::default());
                            }
                            let e = &mut self.instruments_inst[idx];
                            e.buy_lots = e.buy_lots.saturating_add(delta_buys);
                            e.sell_lots = e.sell_lots.saturating_add(delta_sells);
                            continue;
                        }
                    }
                    _ => {}
                }
                let (tag, id) = scope_key_parts(scope);
                let key = (tag, id, instrument.0);
                let slot = if let Some(s) = self.inst_lots_map.get(key) {
                    s
                } else {
                    let s = self.inst_lots_vec.len();
                    self.inst_lots_vec.push(PendingScopeInstLots::default());
                    self.inst_lots_map.insert(key, s);
                    s
                };
                slots[i] = slot;
                let e = &mut self.inst_lots_vec[slot];
                e.buy_lots = e.buy_lots.saturating_add(delta_buys);
                e.sell_lots = e.sell_lots.saturating_add(delta_sells);
            }
        }
        slots
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sub_pending(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        delta_open: u32,
        delta_buys: u64,
        delta_sells: u64,
        extra_notional: u128,
        inst_lots_slots: &[usize; 6],
    ) {
        let update_stats = delta_open > 0 || extra_notional > 0;
        let update_lots = delta_buys > 0 || delta_sells > 0;
        for (i, &scope) in chain.iter().enumerate() {
            if update_stats {
                let s = self.stats_mut(scope);
                s.open_orders = s.open_orders.saturating_sub(delta_open);
                match side {
                    Side::Buy => s.buy_notional = s.buy_notional.saturating_sub(extra_notional),
                    Side::Sell => s.sell_notional = s.sell_notional.saturating_sub(extra_notional),
                }
            }
            if update_lots {
                let cached_slot = inst_lots_slots[i];
                if cached_slot != usize::MAX {
                    let e = &mut self.inst_lots_vec[cached_slot];
                    e.buy_lots = e.buy_lots.saturating_sub(delta_buys);
                    e.sell_lots = e.sell_lots.saturating_sub(delta_sells);
                } else {
                    let e = self.inst_lots_mut(scope, instrument);
                    e.buy_lots = e.buy_lots.saturating_sub(delta_buys);
                    e.sell_lots = e.sell_lots.saturating_sub(delta_sells);
                }
            }
        }
    }

    pub(super) fn add_notional(&mut self, chain: &[ScopeKey; 6], side: Side, delta_notional: u128) {
        if delta_notional == 0 {
            return;
        }
        for &scope in chain {
            let s = self.stats_mut(scope);
            match side {
                Side::Buy => s.buy_notional = s.buy_notional.saturating_add(delta_notional),
                Side::Sell => s.sell_notional = s.sell_notional.saturating_add(delta_notional),
            }
        }
    }

    pub(super) fn sub_notional(&mut self, chain: &[ScopeKey; 6], side: Side, delta_notional: u128) {
        if delta_notional == 0 {
            return;
        }
        for &scope in chain {
            let s = self.stats_mut(scope);
            match side {
                Side::Buy => s.buy_notional = s.buy_notional.saturating_sub(delta_notional),
                Side::Sell => s.sell_notional = s.sell_notional.saturating_sub(delta_notional),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn adjust_inst_lots(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        old_buys: u64,
        old_sells: u64,
        new_buys: u64,
        new_sells: u64,
        inst_lots_slots: &mut [usize; 6],
    ) {
        if old_buys == new_buys && old_sells == new_sells {
            return;
        }
        for (i, &scope) in chain.iter().enumerate() {
            let cached_slot = inst_lots_slots[i];
            if cached_slot != usize::MAX {
                let e = &mut self.inst_lots_vec[cached_slot];
                e.buy_lots = e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
                e.sell_lots = e
                    .sell_lots
                    .saturating_sub(old_sells)
                    .saturating_add(new_sells);
                continue;
            }
            match scope {
                ScopeKey::Global => {
                    if let Ok(idx) = usize::try_from(instrument.0)
                        && idx < DENSE_LIMIT
                    {
                        if idx >= self.global_inst.len() {
                            self.global_inst
                                .resize(idx + 1, PendingScopeInstLots::default());
                        }
                        let e = &mut self.global_inst[idx];
                        e.buy_lots = e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
                        e.sell_lots = e
                            .sell_lots
                            .saturating_sub(old_sells)
                            .saturating_add(new_sells);
                        continue;
                    }
                }
                ScopeKey::Instrument(id) if id == instrument => {
                    if let Ok(idx) = usize::try_from(id.0)
                        && idx < DENSE_LIMIT
                    {
                        if idx >= self.instruments_inst.len() {
                            self.instruments_inst
                                .resize(idx + 1, PendingScopeInstLots::default());
                        }
                        let e = &mut self.instruments_inst[idx];
                        e.buy_lots = e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
                        e.sell_lots = e
                            .sell_lots
                            .saturating_sub(old_sells)
                            .saturating_add(new_sells);
                        continue;
                    }
                }
                _ => {}
            }
            let (tag, id) = scope_key_parts(scope);
            let key = (tag, id, instrument.0);
            let slot = if let Some(s) = self.inst_lots_map.get(key) {
                s
            } else {
                let s = self.inst_lots_vec.len();
                self.inst_lots_vec.push(PendingScopeInstLots::default());
                self.inst_lots_map.insert(key, s);
                s
            };
            inst_lots_slots[i] = slot;
            let e = &mut self.inst_lots_vec[slot];
            e.buy_lots = e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
            e.sell_lots = e
                .sell_lots
                .saturating_sub(old_sells)
                .saturating_add(new_sells);
        }
    }
}
