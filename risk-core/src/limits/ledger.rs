//! Admission-owned per-scope open-order, OTR, and resting exposure ledger.

use super::slot_map::SlotMap;
use crate::rate_limit::{OtrConfig, check_otr};
use crate::types::{InstrumentId, RejectReason, RiskError, ScopeKey, Side};

const SCOPE_DENSE_LIMIT: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct ScopeOrderStats {
    open_orders: u32,
    order_messages: u64,
    fills: u64,
    resting_buy_notional: u128,
    resting_sell_notional: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct ScopeInstrumentExposure {
    buy_lots: u64,
    sell_lots: u64,
    buy_notional: u128,
    sell_notional: u128,
}

impl ScopeInstrumentExposure {
    #[inline]
    const fn is_zero(&self) -> bool {
        self.buy_lots == 0
            && self.sell_lots == 0
            && self.buy_notional == 0
            && self.sell_notional == 0
    }

    #[inline]
    fn apply_add(&mut self, side: Side, lots: u64, notional: u128) {
        match side {
            Side::Buy => {
                self.buy_lots = self.buy_lots.saturating_add(lots);
                self.buy_notional = self.buy_notional.saturating_add(notional);
            }
            Side::Sell => {
                self.sell_lots = self.sell_lots.saturating_add(lots);
                self.sell_notional = self.sell_notional.saturating_add(notional);
            }
        }
    }

    #[inline]
    fn apply_sub(&mut self, side: Side, lots: u64, notional: u128) {
        match side {
            Side::Buy => {
                self.buy_lots = self.buy_lots.saturating_sub(lots);
                self.buy_notional = self.buy_notional.saturating_sub(notional);
            }
            Side::Sell => {
                self.sell_lots = self.sell_lots.saturating_sub(lots);
                self.sell_notional = self.sell_notional.saturating_sub(notional);
            }
        }
    }
}

/// Admission-owned per-scope counter of live open orders, OTR telemetry, and
/// resting order lot/notional exposure (**I11**).
///
/// Uses `O(1)` dense contiguous storage for IDs `< 4_096` across all 6 scope tiers
/// and deterministic SplitMix64 open-addressing hash tables backed by slabs for
/// sparse IDs. Zeroed `(ScopeKey, InstrumentId)` resting entries are reclaimed via
/// backward-shift deletion and slab free-list reuse with zero hot-path allocations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeOrderLedger {
    global: ScopeOrderStats,
    venues: Vec<ScopeOrderStats>,
    accounts: Vec<ScopeOrderStats>,
    strategies: Vec<ScopeOrderStats>,
    underlyings: Vec<ScopeOrderStats>,
    instruments: Vec<ScopeOrderStats>,
    sparse_venues: SlotMap<u64, ScopeOrderStats>,
    sparse_accounts: SlotMap<u64, ScopeOrderStats>,
    sparse_strategies: SlotMap<u64, ScopeOrderStats>,
    sparse_underlyings: SlotMap<u64, ScopeOrderStats>,
    sparse_instruments: SlotMap<u64, ScopeOrderStats>,
    global_inst: Vec<ScopeInstrumentExposure>,
    instruments_inst: Vec<ScopeInstrumentExposure>,
    inst_exposures: SlotMap<(ScopeKey, InstrumentId), ScopeInstrumentExposure>,
}

impl ScopeOrderLedger {
    /// Creates an empty ledger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            global: ScopeOrderStats {
                open_orders: 0,
                order_messages: 0,
                fills: 0,
                resting_buy_notional: 0,
                resting_sell_notional: 0,
            },
            venues: Vec::new(),
            accounts: Vec::new(),
            strategies: Vec::new(),
            underlyings: Vec::new(),
            instruments: Vec::new(),
            sparse_venues: SlotMap::new(),
            sparse_accounts: SlotMap::new(),
            sparse_strategies: SlotMap::new(),
            sparse_underlyings: SlotMap::new(),
            sparse_instruments: SlotMap::new(),
            global_inst: Vec::new(),
            instruments_inst: Vec::new(),
            inst_exposures: SlotMap::new(),
        }
    }

    /// Creates a ledger with pre-allocated capacity for sparse scope counters and
    /// `(ScopeKey, InstrumentId)` resting exposure entries.
    #[must_use]
    pub fn with_capacity(sparse_scopes: usize, inst_exposures: usize) -> Self {
        let mut ledger = Self::new();
        ledger.sparse_accounts.reserve(sparse_scopes);
        ledger.inst_exposures.reserve(inst_exposures);
        ledger
    }

    /// Pre-sizes sparse scope hash tables per hierarchy tier to avoid hot-path growth allocations.
    pub fn reserve_sparse_scopes(
        &mut self,
        venues: usize,
        accounts: usize,
        strategies: usize,
        underlyings: usize,
        instruments: usize,
    ) {
        self.sparse_venues.reserve(venues);
        self.sparse_accounts.reserve(accounts);
        self.sparse_strategies.reserve(strategies);
        self.sparse_underlyings.reserve(underlyings);
        self.sparse_instruments.reserve(instruments);
    }

    /// Pre-sizes the `(ScopeKey, InstrumentId)` resting exposure table for `additional` concurrent pairs.
    pub fn reserve_inst_exposures(&mut self, additional: usize) {
        self.inst_exposures.reserve(additional);
    }

    /// Returns total number of sparse scope counter entries across all tiers.
    #[must_use]
    pub const fn sparse_scope_count(&self) -> usize {
        self.sparse_venues.len()
            + self.sparse_accounts.len()
            + self.sparse_strategies.len()
            + self.sparse_underlyings.len()
            + self.sparse_instruments.len()
    }

    /// Returns the number of currently active sparse `(ScopeKey, InstrumentId)` entries.
    #[must_use]
    pub fn active_inst_exposure_count(&self) -> usize {
        self.inst_exposures.len()
    }

    /// Returns the allocated slab length for sparse `(ScopeKey, InstrumentId)` entries.
    #[must_use]
    pub fn inst_exposure_slab_len(&self) -> usize {
        self.inst_exposures.slab_len()
    }

    #[inline]
    fn get_stats(&self, scope: ScopeKey) -> Option<&ScopeOrderStats> {
        let (vec_ref, sparse_ref, raw_id) = match scope {
            ScopeKey::Global => return Some(&self.global),
            ScopeKey::Venue(v) => (&self.venues, &self.sparse_venues, v.0),
            ScopeKey::Account(a) => (&self.accounts, &self.sparse_accounts, a.0),
            ScopeKey::Strategy(s) => (&self.strategies, &self.sparse_strategies, s.0),
            ScopeKey::Underlying(u) => (&self.underlyings, &self.sparse_underlyings, u.0),
            ScopeKey::Instrument(i) => (&self.instruments, &self.sparse_instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id)
            && idx < SCOPE_DENSE_LIMIT
        {
            return vec_ref.get(idx);
        }
        sparse_ref.get(raw_id)
    }

    #[inline]
    fn stats_mut(&mut self, scope: ScopeKey) -> &mut ScopeOrderStats {
        let (vec_ref, sparse_ref, raw_id) = match scope {
            ScopeKey::Global => return &mut self.global,
            ScopeKey::Venue(v) => (&mut self.venues, &mut self.sparse_venues, v.0),
            ScopeKey::Account(a) => (&mut self.accounts, &mut self.sparse_accounts, a.0),
            ScopeKey::Strategy(s) => (&mut self.strategies, &mut self.sparse_strategies, s.0),
            ScopeKey::Underlying(u) => (&mut self.underlyings, &mut self.sparse_underlyings, u.0),
            ScopeKey::Instrument(i) => (&mut self.instruments, &mut self.sparse_instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id)
            && idx < SCOPE_DENSE_LIMIT
        {
            if idx >= vec_ref.len() {
                vec_ref.resize(idx + 1, ScopeOrderStats::default());
            }
            return &mut vec_ref[idx];
        }
        sparse_ref.get_or_insert_with(raw_id, ScopeOrderStats::default)
    }

    #[inline]
    fn get_inst_exposure(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Option<&ScopeInstrumentExposure> {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    return self.global_inst.get(idx);
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    return self.instruments_inst.get(idx);
                }
            }
            _ => {}
        }
        self.inst_exposures.get((scope, instrument))
    }

    #[inline]
    fn inst_exposure_mut(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> &mut ScopeInstrumentExposure {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if idx >= self.global_inst.len() {
                        self.global_inst
                            .resize(idx + 1, ScopeInstrumentExposure::default());
                    }
                    return &mut self.global_inst[idx];
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if idx >= self.instruments_inst.len() {
                        self.instruments_inst
                            .resize(idx + 1, ScopeInstrumentExposure::default());
                    }
                    return &mut self.instruments_inst[idx];
                }
            }
            _ => {}
        }
        self.inst_exposures
            .get_or_insert_with((scope, instrument), ScopeInstrumentExposure::default)
    }

    #[inline]
    fn add_inst_exposure(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
        side: Side,
        lots: u64,
        notional: u128,
    ) {
        if lots == 0 && notional == 0 {
            return;
        }
        self.inst_exposure_mut(scope, instrument)
            .apply_add(side, lots, notional);
    }

    #[inline]
    fn sub_inst_exposure(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
        side: Side,
        lots: u64,
        notional: u128,
    ) {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if let Some(exp) = self.global_inst.get_mut(idx) {
                        exp.apply_sub(side, lots, notional);
                    }
                    return;
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if let Some(exp) = self.instruments_inst.get_mut(idx) {
                        exp.apply_sub(side, lots, notional);
                    }
                    return;
                }
            }
            _ => {}
        }
        if let Some(exp) = self.inst_exposures.get_mut((scope, instrument)) {
            exp.apply_sub(side, lots, notional);
            if exp.is_zero() {
                self.inst_exposures.remove((scope, instrument));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn replace_inst_exposure(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
        old_side: Side,
        old_lots: u64,
        old_notional: u128,
        new_side: Side,
        new_lots: u64,
        new_notional: u128,
    ) {
        if new_lots == 0 && new_notional == 0 {
            self.sub_inst_exposure(scope, instrument, old_side, old_lots, old_notional);
            return;
        }
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if idx >= self.global_inst.len() {
                        self.global_inst
                            .resize(idx + 1, ScopeInstrumentExposure::default());
                    }
                    let exp = &mut self.global_inst[idx];
                    exp.apply_sub(old_side, old_lots, old_notional);
                    exp.apply_add(new_side, new_lots, new_notional);
                    return;
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0)
                    && idx < SCOPE_DENSE_LIMIT
                {
                    if idx >= self.instruments_inst.len() {
                        self.instruments_inst
                            .resize(idx + 1, ScopeInstrumentExposure::default());
                    }
                    let exp = &mut self.instruments_inst[idx];
                    exp.apply_sub(old_side, old_lots, old_notional);
                    exp.apply_add(new_side, new_lots, new_notional);
                    return;
                }
            }
            _ => {}
        }
        let exp = self
            .inst_exposures
            .get_or_insert_with((scope, instrument), ScopeInstrumentExposure::default);
        exp.apply_sub(old_side, old_lots, old_notional);
        exp.apply_add(new_side, new_lots, new_notional);
        if exp.is_zero() {
            self.inst_exposures.remove((scope, instrument));
        }
    }

    /// Pre-registers a scope entry so subsequent commits/fills perform zero heap allocations.
    pub fn register_scope(&mut self, scope: ScopeKey) {
        let _ = self.stats_mut(scope);
        if let ScopeKey::Instrument(id) = scope {
            let _ = self.inst_exposure_mut(scope, id);
        }
    }

    /// Bulk-pre-sizes sparse tables and pre-registers all `scopes` with minimal allocations.
    pub fn pre_register_scopes(&mut self, scopes: &[ScopeKey]) {
        let (mut v, mut a, mut s, mut u, mut i) = (0_usize, 0_usize, 0_usize, 0_usize, 0_usize);
        let mut sparse_inst = 0_usize;
        for &scope in scopes {
            match scope {
                ScopeKey::Global => {}
                ScopeKey::Venue(id) if id.0 as usize >= SCOPE_DENSE_LIMIT => v += 1,
                ScopeKey::Account(id) if id.0 as usize >= SCOPE_DENSE_LIMIT => a += 1,
                ScopeKey::Strategy(id) if id.0 as usize >= SCOPE_DENSE_LIMIT => s += 1,
                ScopeKey::Underlying(id) if id.0 as usize >= SCOPE_DENSE_LIMIT => u += 1,
                ScopeKey::Instrument(id) if id.0 as usize >= SCOPE_DENSE_LIMIT => {
                    i += 1;
                    sparse_inst += 1;
                }
                _ => {}
            }
        }
        self.reserve_sparse_scopes(v, a, s, u, i);
        self.reserve_inst_exposures(sparse_inst);
        for &scope in scopes {
            self.register_scope(scope);
        }
    }

    /// Pre-registers a `(scope, instrument)` resting exposure entry so order-aware
    /// commits/fills/releases perform zero heap allocations on hot paths.
    pub fn register_scope_instrument(&mut self, scope: ScopeKey, instrument: InstrumentId) {
        let _ = self.stats_mut(scope);
        let _ = self.inst_exposure_mut(scope, instrument);
    }

    /// Bulk-pre-sizes and pre-registers `(ScopeKey, InstrumentId)` pairs for zero-alloc churn.
    pub fn pre_register_scope_instruments(&mut self, pairs: &[(ScopeKey, InstrumentId)]) {
        self.inst_exposures.reserve(pairs.len());
        for &(scope, instrument) in pairs {
            self.register_scope_instrument(scope, instrument);
        }
    }

    /// Pre-registers all 6 `(scope, instrument)` entries for a context chain.
    pub fn register_scope_chain(&mut self, chain: &[ScopeKey; 6], instrument: InstrumentId) {
        for &scope in chain {
            self.register_scope_instrument(scope, instrument);
        }
    }

    #[inline]
    pub(crate) fn scope_stats_snapshot(&self, scope: ScopeKey) -> (u32, u64, u64, u128, u128) {
        self.get_stats(scope).map_or((0, 0, 0, 0, 0), |s| {
            (
                s.open_orders,
                s.order_messages,
                s.fills,
                s.resting_buy_notional,
                s.resting_sell_notional,
            )
        })
    }

    #[inline]
    pub(crate) fn resting_lots_if_open(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
        open_orders: u32,
    ) -> (u64, u64) {
        if open_orders == 0 {
            return (0, 0);
        }
        self.get_inst_exposure(scope, instrument)
            .map_or((0, 0), |e| (e.buy_lots, e.sell_lots))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn check_counts_with_replace(
        open_orders: u32,
        order_messages: u64,
        fills: u64,
        max_open_orders: Option<u32>,
        otr: Option<&OtrConfig>,
        is_cancel: bool,
        is_reduce_only: bool,
        replaces_existing: bool,
    ) -> Result<(), RejectReason> {
        if !is_cancel && !replaces_existing && max_open_orders.is_some_and(|max| open_orders >= max)
        {
            return Err(RejectReason::MaxOpenOrdersExceeded);
        }
        if let Some(otr_cfg) = otr
            && !check_otr(order_messages, fills, otr_cfg, is_cancel, is_reduce_only)
        {
            return Err(RejectReason::OtrLimitExceeded);
        }
        Ok(())
    }

    /// Returns current open order count in `scope`.
    #[inline]
    #[must_use]
    pub fn open_orders(&self, scope: ScopeKey) -> u32 {
        self.get_stats(scope).map_or(0, |s| s.open_orders)
    }

    /// Returns `(order_messages, fills)` in `scope` for OTR checks.
    #[inline]
    #[must_use]
    pub fn otr_stats(&self, scope: ScopeKey) -> (u64, u64) {
        self.get_stats(scope)
            .map_or((0, 0), |s| (s.order_messages, s.fills))
    }

    /// Returns `(resting_buy_lots, resting_sell_lots)` for `(scope, instrument)`.
    #[inline]
    #[must_use]
    pub fn resting_lots(&self, scope: ScopeKey, instrument: InstrumentId) -> (u64, u64) {
        let Some(stats) = self.get_stats(scope) else {
            return (0, 0);
        };
        self.resting_lots_if_open(scope, instrument, stats.open_orders)
    }

    /// Returns `(resting_buy_notional, resting_sell_notional)` for `(scope, instrument)`.
    #[inline]
    #[must_use]
    pub fn resting_notionals(&self, scope: ScopeKey, instrument: InstrumentId) -> (u128, u128) {
        let Some(stats) = self.get_stats(scope) else {
            return (0, 0);
        };
        if stats.open_orders == 0 {
            return (0, 0);
        }
        self.get_inst_exposure(scope, instrument)
            .map_or((0, 0), |e| (e.buy_notional, e.sell_notional))
    }

    /// Returns total `(resting_buy_notional, resting_sell_notional)` across `scope`.
    #[inline]
    #[must_use]
    pub fn scope_resting_notionals(&self, scope: ScopeKey) -> (u128, u128) {
        self.get_stats(scope).map_or((0, 0), |s| {
            (s.resting_buy_notional, s.resting_sell_notional)
        })
    }

    /// Returns total resting gross notional (`buy_notional + sell_notional`, saturating) in `scope`.
    #[inline]
    #[must_use]
    pub fn scope_resting_gross_notional(&self, scope: ScopeKey) -> u128 {
        self.get_stats(scope).map_or(0, |s| {
            s.resting_buy_notional
                .saturating_add(s.resting_sell_notional)
        })
    }

    /// Returns signed resting net notional (`buy_notional - sell_notional`, saturating) in `scope`.
    #[inline]
    #[must_use]
    pub fn scope_resting_net_notional(&self, scope: ScopeKey) -> i128 {
        self.get_stats(scope).map_or(0, |s| {
            let buys = i128::try_from(s.resting_buy_notional).unwrap_or(i128::MAX);
            let sells = i128::try_from(s.resting_sell_notional).unwrap_or(i128::MAX);
            buys.saturating_sub(sells)
        })
    }

    /// Evaluates whether adding a new open order violates `max_open_orders` or `otr` on `scope`.
    ///
    /// # Errors
    /// Returns [`RejectReason::MaxOpenOrdersExceeded`] or [`RejectReason::OtrLimitExceeded`].
    #[inline]
    pub fn check_scope(
        &self,
        scope: ScopeKey,
        max_open_orders: Option<u32>,
        otr: Option<&OtrConfig>,
        is_cancel: bool,
        is_reduce_only: bool,
    ) -> Result<(), RejectReason> {
        self.check_scope_with_replace(
            scope,
            max_open_orders,
            otr,
            is_cancel,
            is_reduce_only,
            false,
        )
    }

    /// Evaluates `max_open_orders` and `otr` on `scope`, skipping the open-order count
    /// threshold when `replaces_existing` is `true` (resize/replace of a live order).
    ///
    /// # Errors
    /// Returns [`RejectReason::MaxOpenOrdersExceeded`] or [`RejectReason::OtrLimitExceeded`].
    #[inline]
    pub fn check_scope_with_replace(
        &self,
        scope: ScopeKey,
        max_open_orders: Option<u32>,
        otr: Option<&OtrConfig>,
        is_cancel: bool,
        is_reduce_only: bool,
        replaces_existing: bool,
    ) -> Result<(), RejectReason> {
        let stats = self.get_stats(scope).copied().unwrap_or_default();
        Self::check_counts_with_replace(
            stats.open_orders,
            stats.order_messages,
            stats.fills,
            max_open_orders,
            otr,
            is_cancel,
            is_reduce_only,
            replaces_existing,
        )
    }

    /// Increments open orders and order messages across all scopes in `chain`.
    pub fn record_commit(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.stats_mut(scope);
            entry.open_orders = entry.open_orders.saturating_add(1);
            entry.order_messages = entry.order_messages.saturating_add(1);
        }
    }

    /// Increments open orders, order messages, and resting lot/notional exposure across `chain`.
    pub fn record_commit_order(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        qty_lots: u64,
        notional: u128,
    ) {
        for &scope in chain {
            {
                let entry = self.stats_mut(scope);
                entry.open_orders = entry.open_orders.saturating_add(1);
                entry.order_messages = entry.order_messages.saturating_add(1);
                match side {
                    Side::Buy => {
                        entry.resting_buy_notional =
                            entry.resting_buy_notional.saturating_add(notional);
                    }
                    Side::Sell => {
                        entry.resting_sell_notional =
                            entry.resting_sell_notional.saturating_add(notional);
                    }
                }
            }
            self.add_inst_exposure(scope, instrument, side, qty_lots, notional);
        }
    }

    /// Updates resting lot/notional exposure across `chain` for an in-place order replace/resize
    /// without changing `open_orders` or `order_messages`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_replace_order(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        old_side: Side,
        old_lots: u64,
        old_notional: u128,
        new_side: Side,
        new_lots: u64,
        new_notional: u128,
    ) {
        for &scope in chain {
            {
                let entry = self.stats_mut(scope);
                match old_side {
                    Side::Buy => {
                        entry.resting_buy_notional =
                            entry.resting_buy_notional.saturating_sub(old_notional);
                    }
                    Side::Sell => {
                        entry.resting_sell_notional =
                            entry.resting_sell_notional.saturating_sub(old_notional);
                    }
                }
                match new_side {
                    Side::Buy => {
                        entry.resting_buy_notional =
                            entry.resting_buy_notional.saturating_add(new_notional);
                    }
                    Side::Sell => {
                        entry.resting_sell_notional =
                            entry.resting_sell_notional.saturating_add(new_notional);
                    }
                }
            }
            self.replace_inst_exposure(
                scope,
                instrument,
                old_side,
                old_lots,
                old_notional,
                new_side,
                new_lots,
                new_notional,
            );
        }
    }

    /// Records a message (e.g., replace/resize) without changing open order count.
    pub fn record_message(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.stats_mut(scope);
            entry.order_messages = entry.order_messages.saturating_add(1);
        }
    }

    /// Records a fill against all scopes in `chain`.
    pub fn record_fill(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.stats_mut(scope);
            entry.fills = entry.fills.saturating_add(1);
        }
    }

    /// Records a fill across `chain` and reduces resting lot/notional exposure.
    pub fn record_fill_order(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        filled_lots: u64,
        filled_notional: u128,
    ) {
        for &scope in chain {
            {
                let entry = self.stats_mut(scope);
                entry.fills = entry.fills.saturating_add(1);
                match side {
                    Side::Buy => {
                        entry.resting_buy_notional =
                            entry.resting_buy_notional.saturating_sub(filled_notional);
                    }
                    Side::Sell => {
                        entry.resting_sell_notional =
                            entry.resting_sell_notional.saturating_sub(filled_notional);
                    }
                }
            }
            self.sub_inst_exposure(scope, instrument, side, filled_lots, filled_notional);
        }
    }

    /// Decrements open orders across all scopes in `chain` when an order reaches terminal state.
    pub fn record_release(&mut self, chain: &[ScopeKey; 6]) {
        for &scope in chain {
            let entry = self.stats_mut(scope);
            entry.open_orders = entry.open_orders.saturating_sub(1);
        }
    }

    /// Decrements open orders and releases remaining resting lot/notional exposure across `chain`.
    pub fn record_release_order(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        remaining_lots: u64,
        remaining_notional: u128,
    ) {
        for &scope in chain {
            {
                let entry = self.stats_mut(scope);
                entry.open_orders = entry.open_orders.saturating_sub(1);
                match side {
                    Side::Buy => {
                        entry.resting_buy_notional = entry
                            .resting_buy_notional
                            .saturating_sub(remaining_notional);
                    }
                    Side::Sell => {
                        entry.resting_sell_notional = entry
                            .resting_sell_notional
                            .saturating_sub(remaining_notional);
                    }
                }
            }
            self.sub_inst_exposure(scope, instrument, side, remaining_lots, remaining_notional);
        }
    }

    /// Verifies that `ScopeOrderLedger` open-order counts match host authoritative counts (**I11**).
    ///
    /// # Errors
    /// Returns [`RiskError::ReconciliationMismatch`] on the first scope mismatch.
    pub fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError> {
        for &(scope, host) in host_counts {
            let ledger = self.open_orders(scope);
            if ledger != host {
                return Err(RiskError::ReconciliationMismatch {
                    scope,
                    ledger,
                    host,
                });
            }
        }
        Ok(())
    }
}
