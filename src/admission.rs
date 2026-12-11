//! Transactional admission gate (`reserve / resize / commit / rollback / release`),
//! move-only [`AdmissionHold`], single-mint [`PrivilegedCap`], `PendingCancel` invariant,
//! and short-option buyback policies (ADR 0003 & ADR 0004).
//!
//! Uses `O(1)` open-addressing hash tables (zero `HashMap`, zero allocations for
//! arbitrary `OrderId`/`AccountId`/`InstrumentId` within capacity), intrusive
//! per-account order/pending/line lists, `free_slots` slab allocators, and cached
//! per-instrument line aggregates for `O(1)` incremental admission (**I10**).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::gate::{HierarchicalGate, is_per_instrument_reducing};
use crate::incremental::{
    LinearTierTable, compute_order_risk_terms, per_lot_mark_delta_and_principal,
};
use crate::limits::{ScopeOrderLedger, compute_order_notional_with_ref};
use crate::traits::{
    AccountExposureView, FeeModel, MarginOracle, MarginQuery, PriceSource, RestingOrderExposure,
    ScopeExposureView, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, KillSwitchMode,
    NewOrderInput, OptionBuybackPolicy, OrderId, OrderShape, PositionEntry, PrivilegedOrigin,
    ReferenceQuote, RejectReason, RiskContext, RiskError, ScopeKey, SellFeeBound, Side,
    StrictCashDefaultPolicy, TimestampNs,
};

const DENSE_LIMIT: usize = 4_096;

static NEXT_GATE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
const fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

trait SlotKey: Copy + Eq {
    fn hash_u64(self) -> u64;
}

impl SlotKey for u64 {
    #[inline]
    fn hash_u64(self) -> u64 {
        mix_u64(self)
    }
}

impl SlotKey for (u64, u64) {
    #[inline]
    fn hash_u64(self) -> u64 {
        mix_u64(self.0 ^ mix_u64(self.1).rotate_left(17))
    }
}

/// Deterministic open-addressing hash table (`K -> usize` slab index) with
/// SplitMix64 mixing and tombstone-free backward-shift deletion.
#[derive(Debug, Clone)]
struct SlotHashTable<K: SlotKey> {
    entries: Vec<Option<(K, usize)>>,
    len: usize,
}

impl<K: SlotKey> SlotHashTable<K> {
    fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    fn get(&self, key: K) -> Option<usize> {
        let mask = self.entries.len() - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
        loop {
            match self.entries[idx] {
                Some((k, val)) if k == key => return Some(val),
                Some(_) => idx = (idx + 1) & mask,
                None => return None,
            }
        }
    }

    #[cold]
    fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        let mask = new_cap - 1;
        let mut new_entries = vec![None; new_cap];
        for item in self.entries.iter().flatten() {
            let (k, v) = *item;
            let mut idx = (k.hash_u64() as usize) & mask;
            while new_entries[idx].is_some() {
                idx = (idx + 1) & mask;
            }
            new_entries[idx] = Some((k, v));
        }
        self.entries = new_entries;
    }

    #[inline]
    fn insert(&mut self, key: K, slot: usize) -> Option<usize> {
        if (self.len + 1).saturating_mul(2) > self.entries.len() {
            self.grow_and_rehash();
        }
        let mask = self.entries.len() - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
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
    fn remove(&mut self, key: K) -> Option<usize> {
        let cap = self.entries.len();
        let mask = cap - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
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
            let natural = (k.hash_u64() as usize) & mask;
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
}

/// Move-only linear reservation token returned by `reserve`, `resize`, or
/// `evaluate_privileged`.
///
/// Implements neither `Copy` nor `Clone`. Must be settled exactly once via
/// `commit`, `try_commit`, or `rollback`; in debug builds, dropping an unsettled
/// hold outside an active stack unwind panics immediately (**I3**).
#[must_use = "AdmissionHold must be settled via commit(), try_commit(), or rollback()"]
#[derive(Debug)]
pub struct AdmissionHold {
    token: u64,
    account: AccountId,
    instrument: InstrumentId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    reserved_cash: i128,
    reserved_base: u128,
    frag_loss_quanta: i128,
    raw_loss_quanta: i128,
    res_excluded: bool,
    per_lot_reserved_cash: i128,
    d_lot: i128,
    per_lot_frag_loss: i128,
    per_lot_fee_slack: i128,
    sell_fee_bound: SellFeeBound,
    fee_reserve_ceiling: i128,
    order_notional: u128,
    mark_seq: u64,
    is_resize: bool,
    replaces_order: Option<OrderId>,
}

impl AdmissionHold {
    /// Target instrument identifier covered by this hold.
    #[must_use]
    pub const fn instrument(&self) -> InstrumentId {
        self.instrument
    }

    /// Reserved quote cash quanta covered by this hold.
    #[must_use]
    pub const fn reserved_cash(&self) -> i128 {
        self.reserved_cash
    }

    /// Reserved base inventory quanta covered by this hold.
    #[must_use]
    pub const fn reserved_base(&self) -> u128 {
        self.reserved_base
    }

    /// Returns `true` if this hold was produced by `resize`.
    #[must_use]
    pub const fn is_resize(&self) -> bool {
        self.is_resize
    }

    /// Order token identifier.
    #[must_use]
    pub const fn token(&self) -> u64 {
        self.token
    }
}

#[cfg(debug_assertions)]
impl Drop for AdmissionHold {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!(
                "AdmissionHold(token={}) dropped without calling commit() or rollback()",
                self.token
            );
        }
    }
}

/// Non-forgeable capability token authorizing host-privileged risk bypasses
/// (`evaluate_privileged`), bound to the [`AdmissionGate`] instance that minted it.
///
/// Has no public constructor, implements neither `Copy` nor `Clone`, and is minted
/// strictly once by [`AdmissionGate::new`] (Claude R3-2, ADR 0004 §2).
#[must_use]
#[derive(Debug)]
pub struct PrivilegedCap {
    gate_id: u64,
}

/// Configuration for [`AdmissionGate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdmissionGateConfig {
    /// Fill-subset exposure convention (`WorstCaseFillSubset` default).
    pub fill_subset_semantics: FillSubsetSemantics,
    /// Fee treatment (`RestingFeesIncluded` default, or `Adr0014` for Xynthex parity).
    pub fee_treatment: FeeTreatment,
    /// Short-option buyback policy across both additive and scenario rules.
    pub option_buyback_policy: OptionBuybackPolicy,
    /// Minimum cash quantum unit (`>= 1`).
    pub cash_quantum: u128,
    /// Whether to mint the single [`PrivilegedCap`] capability token on construction.
    pub enable_privileged_cap: bool,
    /// Initial capacity reserved for concurrent live orders (avoids hot-path allocations).
    pub initial_order_capacity: usize,
}

impl Default for AdmissionGateConfig {
    fn default() -> Self {
        Self {
            fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
            cash_quantum: 1,
            enable_privileged_cap: true,
            initial_order_capacity: 256,
        }
    }
}

impl AdmissionGateConfig {
    /// Validates static configuration invariants (rejecting `(AllOrdersFilled,
    /// RestingFeesIncluded)` and `cash_quantum == 0`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] on invalid combinations.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if self.cash_quantum == 0 {
            return Err(RiskError::InvalidConfig("cash_quantum must be positive"));
        }
        if matches!(
            (self.fill_subset_semantics, self.fee_treatment),
            (
                FillSubsetSemantics::AllOrdersFilled,
                FeeTreatment::RestingFeesIncluded
            )
        ) {
            return Err(RiskError::InvalidConfig(
                "(AllOrdersFilled, RestingFeesIncluded) is rejected; use Adr0014 for AllOrdersFilled",
            ));
        }
        Ok(())
    }
}

/// Internal live committed order tracked in an intrusive per-account doubly-linked list until `release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveOrder {
    order_id: OrderId,
    account: AccountId,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    remaining_lots: u64,
    initial_qty_lots: u64,
    reserved_cash: i128,
    reserved_base: u128,
    per_lot_reserved_cash: i128,
    d_lot: i128,
    per_lot_frag_loss: i128,
    per_lot_fee_slack: i128,
    sell_fee_bound: SellFeeBound,
    initial_fee_reserve: i128,
    initial_order_notional: u128,
    remaining_notional: u128,
    frag_loss_quanta: i128,
    raw_loss_quanta: i128,
    cash_net_quanta: i128,
    res_excluded: bool,
    booked_cash_and_fees: i128,
    initial_reserved_total: i128,
    mark_seq: u64,
    pending_cancel: bool,
    pending_resize_head: Option<usize>,
    active: bool,
    prev_in_acct: Option<usize>,
    next_in_acct: Option<usize>,
}

impl LiveOrder {
    #[inline]
    const fn has_pending_resize(&self) -> bool {
        self.pending_resize_head.is_some()
    }
}

/// Unsettled [`AdmissionHold`] tracked by `token` until `commit`, `try_commit`, or `rollback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingHold {
    token: u64,
    account: AccountId,
    instrument: InstrumentId,
    kind: InstrumentKind,
    side: Side,
    qty_lots: u64,
    limit_price_ticks: u128,
    mark_price_ticks: u128,
    index_price_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    tick_size: u128,
    order_notional: u128,
    scope_chain: [ScopeKey; 6],
    frag_loss_quanta: i128,
    raw_loss_quanta: i128,
    d_lot: i128,
    per_lot_fee_slack: i128,
    sell_fee_bound: SellFeeBound,
    res_excluded: bool,
    res_quanta: i128,
    replaces_order: Option<OrderId>,
    delta_open_orders: u32,
    delta_reserved_cash: i128,
    delta_reserved_base: u128,
    delta_spot_res_cash: i128,
    delta_buys: u64,
    delta_sells: u64,
    delta_frag_loss: i128,
    delta_raw_loss_pos: i128,
    delta_cash_buy: i128,
    delta_cash_sell: i128,
    mark_seq: u64,
    applied_scope_notional: u128,
    active: bool,
    prev_in_acct: Option<usize>,
    next_in_acct: Option<usize>,
    prev_resize_for_live: Option<usize>,
    next_resize_for_live: Option<usize>,
    linked_live_slot: Option<usize>,
}

impl PendingHold {
    #[inline]
    const fn scope_delta_lots(&self) -> (u64, u64) {
        if self.replaces_order.is_none() {
            match self.side {
                Side::Buy => (self.qty_lots, 0),
                Side::Sell => (0, self.qty_lots),
            }
        } else {
            (self.delta_buys, self.delta_sells)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PendingScopeStats {
    open_orders: u32,
    buy_notional: u128,
    sell_notional: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PendingScopeInstLots {
    buy_lots: u64,
    sell_lots: u64,
}

/// O(1) indexed ledger of active unsettled [`PendingHold`] contributions per scope and
/// `(scope, instrument)`, mirroring `ScopeOrderLedger` dense `< 4_096` tables + `BTreeMap`
/// fallback (retaining zeroed sparse entries once allocated for zero-alloc warm cycles).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PendingScopeLedger {
    global: PendingScopeStats,
    venues: Vec<PendingScopeStats>,
    accounts: Vec<PendingScopeStats>,
    strategies: Vec<PendingScopeStats>,
    underlyings: Vec<PendingScopeStats>,
    instruments: Vec<PendingScopeStats>,
    sparse: BTreeMap<ScopeKey, PendingScopeStats>,
    global_inst: Vec<PendingScopeInstLots>,
    instruments_inst: Vec<PendingScopeInstLots>,
    inst_lots: BTreeMap<(ScopeKey, InstrumentId), PendingScopeInstLots>,
}

impl PendingScopeLedger {
    const fn new() -> Self {
        Self {
            global: PendingScopeStats {
                open_orders: 0,
                buy_notional: 0,
                sell_notional: 0,
            },
            venues: Vec::new(),
            accounts: Vec::new(),
            strategies: Vec::new(),
            underlyings: Vec::new(),
            instruments: Vec::new(),
            sparse: BTreeMap::new(),
            global_inst: Vec::new(),
            instruments_inst: Vec::new(),
            inst_lots: BTreeMap::new(),
        }
    }

    #[inline]
    fn get_stats(&self, scope: ScopeKey) -> Option<&PendingScopeStats> {
        let (vec_ref, raw_id) = match scope {
            ScopeKey::Global => return Some(&self.global),
            ScopeKey::Venue(v) => (&self.venues, v.0),
            ScopeKey::Account(a) => (&self.accounts, a.0),
            ScopeKey::Strategy(s) => (&self.strategies, s.0),
            ScopeKey::Underlying(u) => (&self.underlyings, u.0),
            ScopeKey::Instrument(i) => (&self.instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                return vec_ref.get(idx);
            }
        }
        self.sparse.get(&scope)
    }

    #[inline]
    fn stats_mut(&mut self, scope: ScopeKey) -> &mut PendingScopeStats {
        let (vec_ref, raw_id) = match scope {
            ScopeKey::Global => return &mut self.global,
            ScopeKey::Venue(v) => (&mut self.venues, v.0),
            ScopeKey::Account(a) => (&mut self.accounts, a.0),
            ScopeKey::Strategy(s) => (&mut self.strategies, s.0),
            ScopeKey::Underlying(u) => (&mut self.underlyings, u.0),
            ScopeKey::Instrument(i) => (&mut self.instruments, i.0),
        };
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < DENSE_LIMIT {
                if idx >= vec_ref.len() {
                    vec_ref.resize(idx + 1, PendingScopeStats::default());
                }
                return &mut vec_ref[idx];
            }
        }
        self.sparse.entry(scope).or_default()
    }

    #[inline]
    fn get_inst_lots(
        &self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> Option<&PendingScopeInstLots> {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < DENSE_LIMIT {
                        return self.global_inst.get(idx);
                    }
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < DENSE_LIMIT {
                        return self.instruments_inst.get(idx);
                    }
                }
            }
            _ => {}
        }
        self.inst_lots.get(&(scope, instrument))
    }

    #[inline]
    fn inst_lots_mut(
        &mut self,
        scope: ScopeKey,
        instrument: InstrumentId,
    ) -> &mut PendingScopeInstLots {
        match scope {
            ScopeKey::Global => {
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < DENSE_LIMIT {
                        if idx >= self.global_inst.len() {
                            self.global_inst
                                .resize(idx + 1, PendingScopeInstLots::default());
                        }
                        return &mut self.global_inst[idx];
                    }
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < DENSE_LIMIT {
                        if idx >= self.instruments_inst.len() {
                            self.instruments_inst
                                .resize(idx + 1, PendingScopeInstLots::default());
                        }
                        return &mut self.instruments_inst[idx];
                    }
                }
            }
            _ => {}
        }
        self.inst_lots.entry((scope, instrument)).or_default()
    }

    fn register_scope(&mut self, scope: ScopeKey) {
        let _ = self.stats_mut(scope);
        if let ScopeKey::Instrument(id) = scope {
            let _ = self.inst_lots_mut(scope, id);
        }
    }

    fn register_scope_instrument(&mut self, scope: ScopeKey, instrument: InstrumentId) {
        let _ = self.stats_mut(scope);
        let _ = self.inst_lots_mut(scope, instrument);
    }

    fn register_scope_chain(&mut self, chain: &[ScopeKey; 6], instrument: InstrumentId) {
        for &scope in chain {
            self.register_scope_instrument(scope, instrument);
        }
    }

    #[inline]
    fn scope_totals(&self, scope: ScopeKey) -> (u32, u128, u128) {
        self.get_stats(scope).map_or((0, 0, 0), |s| {
            (s.open_orders, s.buy_notional, s.sell_notional)
        })
    }

    #[inline]
    fn inst_lots(&self, scope: ScopeKey, instrument: InstrumentId) -> (u64, u64) {
        self.get_inst_lots(scope, instrument)
            .map_or((0, 0), |e| (e.buy_lots, e.sell_lots))
    }

    #[allow(clippy::too_many_arguments)]
    fn add_pending(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        delta_open: u32,
        delta_buys: u64,
        delta_sells: u64,
        extra_notional: u128,
    ) {
        for &scope in chain {
            if delta_open > 0 || extra_notional > 0 {
                let s = self.stats_mut(scope);
                s.open_orders = s.open_orders.saturating_add(delta_open);
                match side {
                    Side::Buy => s.buy_notional = s.buy_notional.saturating_add(extra_notional),
                    Side::Sell => s.sell_notional = s.sell_notional.saturating_add(extra_notional),
                }
            }
            if delta_buys > 0 || delta_sells > 0 {
                let e = self.inst_lots_mut(scope, instrument);
                e.buy_lots = e.buy_lots.saturating_add(delta_buys);
                e.sell_lots = e.sell_lots.saturating_add(delta_sells);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sub_pending(
        &mut self,
        chain: &[ScopeKey; 6],
        instrument: InstrumentId,
        side: Side,
        delta_open: u32,
        delta_buys: u64,
        delta_sells: u64,
        extra_notional: u128,
    ) {
        for &scope in chain {
            if delta_open > 0 || extra_notional > 0 {
                let s = self.stats_mut(scope);
                s.open_orders = s.open_orders.saturating_sub(delta_open);
                match side {
                    Side::Buy => s.buy_notional = s.buy_notional.saturating_sub(extra_notional),
                    Side::Sell => s.sell_notional = s.sell_notional.saturating_sub(extra_notional),
                }
            }
            if delta_buys > 0 || delta_sells > 0 {
                let e = self.inst_lots_mut(scope, instrument);
                e.buy_lots = e.buy_lots.saturating_sub(delta_buys);
                e.sell_lots = e.sell_lots.saturating_sub(delta_sells);
            }
        }
    }

    fn add_notional(&mut self, chain: &[ScopeKey; 6], side: Side, delta_notional: u128) {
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

    fn sub_notional(&mut self, chain: &[ScopeKey; 6], side: Side, delta_notional: u128) {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AccountAdmissionState {
    account: AccountId,
    reserved_cash: i128,
    reserved_base: u128,
    spot_res_cash: i128,
    pending_reserved_cash: i128,
    pending_reserved_base: u128,
    pending_spot_res_cash: i128,
    pending_open_orders: u32,
    head_order: Option<usize>,
    head_pending: Option<usize>,
    head_line: Option<usize>,
    cached_total_req: i128,
    cached_total_valid: bool,
    non_zero_pos_count: usize,
    eval_gen: u64,
    last_marks_epoch: u64,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AcctLineState {
    account: AccountId,
    instrument_id: InstrumentId,
    kind: InstrumentKind,
    pos_lots: i64,
    mark_price_ticks: u128,
    index_price_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
    resting_buys: u64,
    resting_sells: u64,
    resting_frag_loss: i128,
    resting_raw_loss_pos: i128,
    resting_cash_buy: i128,
    resting_cash_sell: i128,
    live_order_count: u32,
    pending_buys: u64,
    pending_sells: u64,
    pending_frag_loss: i128,
    pending_raw_loss_pos: i128,
    pending_cash_buy: i128,
    pending_cash_sell: i128,
    pending_order_count: u32,
    committed_base: u128,
    pending_base: u128,
    cached_req: i128,
    cached_req_valid: bool,
    last_seen_gen: u64,
    last_host_pos_mark: u128,
    last_host_pos_index: u128,
    last_mark_seq: u64,
    prev_line: Option<usize>,
    next_line: Option<usize>,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MarkEntry {
    mark_price_ticks: u128,
    index_price_ticks: u128,
    seq: u64,
    set: bool,
}

/// Computes `ceil(total * rem / init)` for non-negative `total`, `0 <= rem <= init`.
#[inline]
fn ceil_scale_i128(total: i128, rem: u64, init: u64) -> Result<i128, RejectReason> {
    if rem == 0 || total <= 0 {
        return Ok(0);
    }
    if rem >= init || init == 0 {
        return Ok(total);
    }
    let total_u = u128::try_from(total).map_err(|_| RejectReason::ArithmeticOverflow)?;
    let rem_u = u128::from(rem);
    let init_u = u128::from(init);
    let q = total_u / init_u;
    let r = total_u % init_u;
    let q_part = q
        .checked_mul(rem_u)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let r_num = r
        .checked_mul(rem_u)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let r_ceil = if r_num == 0 {
        0
    } else {
        (r_num / init_u)
            .checked_add(u128::from(r_num % init_u != 0))
            .ok_or(RejectReason::ArithmeticOverflow)?
    };
    let scaled = q_part
        .checked_add(r_ceil)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    i128::try_from(scaled).map_err(|_| RejectReason::ArithmeticOverflow)
}

#[inline]
fn scale_order_notional(initial: u128, rem: u64, init: u64) -> u128 {
    if rem == 0 || initial == 0 {
        return 0;
    }
    if rem >= init || init == 0 {
        return initial;
    }
    let rem_u = u128::from(rem);
    let init_u = u128::from(init);
    let q = initial / init_u;
    let r = initial % init_u;
    let q_part = q.saturating_mul(rem_u);
    let r_num = r.saturating_mul(rem_u);
    let r_ceil = (r_num / init_u).saturating_add(u128::from(r_num % init_u != 0));
    q_part.saturating_add(r_ceil).min(initial)
}

#[inline]
fn order_cash_signed_cq(
    cash_quantum: u128,
    side: Side,
    qty: u64,
    limit_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
) -> Result<i128, RejectReason> {
    if qty == 0 || limit_ticks == 0 {
        return Ok(0);
    }
    let raw = u128::from(qty)
        .checked_mul(limit_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let ceil = matches!(side, Side::Buy);
    let q = quantize_fee_quanta(raw, contract_den, cash_quantum, ceil)
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
    Ok(match side {
        Side::Buy => -q,
        Side::Sell => q,
    })
}

#[inline]
fn signed_value_cq(
    cash_quantum: u128,
    lots: i128,
    mark_ticks: u128,
    lot_size: u128,
    contract_num: u128,
    contract_den: u128,
) -> Result<i128, RejectReason> {
    if lots == 0 || mark_ticks == 0 {
        return Ok(0);
    }
    let raw = lots
        .unsigned_abs()
        .checked_mul(mark_ticks)
        .and_then(|v| v.checked_mul(lot_size))
        .and_then(|v| v.checked_mul(contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let mag = quantize_fee_quanta(raw, contract_den, cash_quantum, false)
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
    if lots < 0 {
        mag.checked_neg().ok_or(RejectReason::ArithmeticOverflow)
    } else {
        Ok(mag)
    }
}

/// Abstract transactional admission trait matching ADR 0003 §1 / Architecture §4.
pub trait AdmissionEngine {
    /// Reserves collateral/limits for a candidate new order, returning a move-only [`AdmissionHold`].
    #[allow(clippy::too_many_arguments)]
    fn reserve(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`.
    #[allow(clippy::too_many_arguments)]
    fn resize(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason>;

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`.
    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId);

    /// Rolls back an unsettled [`AdmissionHold`] with zero mutation to committed state.
    fn rollback(&mut self, hold: AdmissionHold);

    /// Records a partial or full fill against resting `order_id` and updates remaining reserves.
    fn on_fill(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    );

    /// Releases a terminal order (`Filled`, `Cancelled`, or `Expired`) and zeroes its reserve (**I3**).
    fn release(&mut self, order_id: OrderId);

    /// Returns `true` if `order` closes its account's whole position on its instrument.
    fn closes_position(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
    ) -> Result<bool, RiskError>;

    /// Reconciles admission-owned open-order counts against the host's resting table (**I11**).
    fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError>;

    /// Privileged host bypass (liquidation closeout / ADL / intervention) gated by `&PrivilegedCap`.
    #[allow(clippy::too_many_arguments)]
    fn evaluate_privileged(
        &mut self,
        cap: &PrivilegedCap,
        origin: PrivilegedOrigin,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
    ) -> Result<AdmissionHold, RejectReason>;
}

/// Production transactional admission gate enforcing **I3**, **I4**, **I6**, **I7**, and **I10**.
#[derive(Debug, Clone)]
pub struct AdmissionGate {
    gate_id: u64,
    config: AdmissionGateConfig,
    tier_table: LinearTierTable,
    hierarchy: HierarchicalGate,
    scope_orders: ScopeOrderLedger,
    pending_scope_ledger: PendingScopeLedger,
    accounts: Vec<AccountAdmissionState>,
    account_map: SlotHashTable<u64>,
    live_orders: Vec<LiveOrder>,
    free_slots: Vec<usize>,
    order_map: SlotHashTable<u64>,
    pending_holds: Vec<PendingHold>,
    free_pending_slots: Vec<usize>,
    pending_token_map: SlotHashTable<u64>,
    active_pending_count: usize,
    acct_lines: Vec<AcctLineState>,
    free_line_slots: Vec<usize>,
    line_map: SlotHashTable<(u64, u64)>,
    dense_marks: Vec<MarkEntry>,
    sparse_marks: BTreeMap<InstrumentId, MarkEntry>,
    marks_epoch: u64,
    next_token: u64,
    resting_scratch: Vec<RestingOrderExposure>,
}

impl AdmissionGate {
    /// Creates an [`AdmissionGate`] and mints at most one [`PrivilegedCap`] capability token.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `config.validate()` fails.
    pub fn new(
        config: AdmissionGateConfig,
        tier_table: LinearTierTable,
    ) -> Result<(Self, Option<PrivilegedCap>), RiskError> {
        config.validate()?;
        let gate_id = NEXT_GATE_ID.fetch_add(1, Ordering::Relaxed);
        let cap = if config.enable_privileged_cap {
            Some(PrivilegedCap { gate_id })
        } else {
            None
        };
        let cap_orders = config.initial_order_capacity.max(16);
        let gate = Self {
            gate_id,
            config,
            tier_table,
            hierarchy: HierarchicalGate::new(),
            scope_orders: ScopeOrderLedger::new(),
            pending_scope_ledger: PendingScopeLedger::new(),
            accounts: Vec::with_capacity(cap_orders),
            account_map: SlotHashTable::with_capacity(cap_orders),
            live_orders: Vec::with_capacity(cap_orders),
            free_slots: Vec::with_capacity(cap_orders),
            order_map: SlotHashTable::with_capacity(cap_orders),
            pending_holds: Vec::with_capacity(cap_orders.min(256)),
            free_pending_slots: Vec::with_capacity(cap_orders.min(256)),
            pending_token_map: SlotHashTable::with_capacity(cap_orders.min(256)),
            active_pending_count: 0,
            acct_lines: Vec::with_capacity(cap_orders),
            free_line_slots: Vec::with_capacity(cap_orders),
            line_map: SlotHashTable::with_capacity(cap_orders),
            dense_marks: vec![MarkEntry::default(); DENSE_LIMIT],
            sparse_marks: BTreeMap::new(),
            marks_epoch: 0,
            next_token: 1,
            resting_scratch: Vec::with_capacity(cap_orders.min(256)),
        };
        Ok((gate, cap))
    }

    /// Returns this gate's unique identifier bound to its minted [`PrivilegedCap`].
    #[must_use]
    pub const fn gate_id(&self) -> u64 {
        self.gate_id
    }

    /// Mutable access to underlying 6-level hierarchical limits and kill switches.
    pub fn hierarchy_mut(&mut self) -> &mut HierarchicalGate {
        &mut self.hierarchy
    }

    /// Read-only access to underlying 6-level hierarchical gate.
    #[must_use]
    pub const fn hierarchy(&self) -> &HierarchicalGate {
        &self.hierarchy
    }

    /// Read-only access to the admission-owned [`ScopeOrderLedger`].
    #[must_use]
    pub const fn scope_orders(&self) -> &ScopeOrderLedger {
        &self.scope_orders
    }

    #[inline]
    fn get_account_slot(&self, account: AccountId) -> Option<usize> {
        self.account_map.get(account.0)
    }

    #[inline]
    fn get_or_create_account_slot(&mut self, account: AccountId) -> usize {
        if let Some(slot) = self.account_map.get(account.0) {
            return slot;
        }
        let slot = self.accounts.len();
        self.accounts.push(AccountAdmissionState {
            account,
            cached_total_valid: true,
            active: true,
            ..AccountAdmissionState::default()
        });
        self.account_map.insert(account.0, slot);
        slot
    }

    #[inline]
    fn get_line_slot(&self, account: AccountId, instrument: InstrumentId) -> Option<usize> {
        self.line_map.get((account.0, instrument.0))
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn get_or_create_line_slot(
        &mut self,
        acct_slot: usize,
        account: AccountId,
        instrument: InstrumentId,
        kind: InstrumentKind,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
    ) -> usize {
        if let Some(slot) = self.line_map.get((account.0, instrument.0)) {
            return slot;
        }
        let old_head = self.accounts[acct_slot].head_line;
        let line = AcctLineState {
            account,
            instrument_id: instrument,
            kind,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            cached_req_valid: true,
            prev_line: None,
            next_line: old_head,
            active: true,
            ..AcctLineState::default()
        };
        let slot = if let Some(free) = self.free_line_slots.pop() {
            self.acct_lines[free] = line;
            free
        } else {
            self.acct_lines.push(line);
            self.acct_lines.len() - 1
        };
        if let Some(prev_h) = old_head {
            self.acct_lines[prev_h].prev_line = Some(slot);
        }
        self.accounts[acct_slot].head_line = Some(slot);
        self.line_map.insert((account.0, instrument.0), slot);
        slot
    }

    #[inline]
    fn maybe_free_line(&mut self, acct_slot: usize, line_slot: usize) {
        let l = self.acct_lines[line_slot];
        if !l.active
            || l.pos_lots != 0
            || l.live_order_count != 0
            || l.pending_order_count != 0
            || l.committed_base != 0
            || l.pending_base != 0
        {
            return;
        }
        self.acct_lines[line_slot].active = false;
        self.acct_lines[line_slot].prev_line = None;
        self.acct_lines[line_slot].next_line = None;
        if let Some(prev_s) = l.prev_line {
            self.acct_lines[prev_s].next_line = l.next_line;
        } else {
            self.accounts[acct_slot].head_line = l.next_line;
        }
        if let Some(next_s) = l.next_line {
            self.acct_lines[next_s].prev_line = l.prev_line;
        }
        self.line_map.remove((l.account.0, l.instrument_id.0));
        self.free_line_slots.push(line_slot);
    }

    /// Pre-registers `scope` in committed and pending scope ledgers so hot-path checks do `0` allocs.
    pub fn register_scope(&mut self, scope: ScopeKey) {
        self.scope_orders.register_scope(scope);
        self.pending_scope_ledger.register_scope(scope);
    }

    /// Pre-registers `(scope, instrument)` in committed and pending scope ledgers so hot-path checks do `0` allocs.
    pub fn register_scope_instrument(&mut self, scope: ScopeKey, instrument: InstrumentId) {
        self.scope_orders
            .register_scope_instrument(scope, instrument);
        self.pending_scope_ledger
            .register_scope_instrument(scope, instrument);
    }

    /// Pre-registers all 6 `(scope, instrument)` entries in committed and pending scope ledgers.
    pub fn register_scope_chain(&mut self, chain: &[ScopeKey; 6], instrument: InstrumentId) {
        self.scope_orders.register_scope_chain(chain, instrument);
        self.pending_scope_ledger
            .register_scope_chain(chain, instrument);
    }

    /// Pre-registers `(account, scope_chain)` entries so hot-path checks/commits do `0` allocs.
    pub fn pre_register(&mut self, account: AccountId, scope_chain: &[ScopeKey; 6]) {
        let _ = self.get_or_create_account_slot(account);
        let mut inst_opt = None;
        for &s in scope_chain {
            if let ScopeKey::Instrument(inst) = s {
                inst_opt = Some(inst);
            }
        }
        if let Some(inst) = inst_opt {
            self.register_scope_chain(scope_chain, inst);
            if usize::try_from(inst.0).is_ok_and(|u| u >= DENSE_LIMIT) {
                self.sparse_marks.entry(inst).or_default();
            }
        } else {
            for &s in scope_chain {
                self.register_scope(s);
            }
        }
    }

    /// Updates the gate's observed mark and index prices for `instrument` so resting
    /// order losses and subsequent `resize` checks reflect current market prices.
    pub fn update_mark(
        &mut self,
        instrument: InstrumentId,
        mark_price_ticks: u128,
        index_price_ticks: u128,
    ) {
        self.record_mark(instrument, mark_price_ticks, index_price_ticks);
    }

    /// Refreshes the gate's mark/index prices for `instrument` from `price_source`.
    /// Returns `true` if a quote was available and recorded.
    pub fn refresh_mark(
        &mut self,
        instrument: InstrumentId,
        price_source: &dyn PriceSource,
    ) -> bool {
        if let Some(q) = price_source.quote(instrument) {
            let mark = q.mark_ticks.unwrap_or(q.index_ticks);
            self.record_mark(instrument, mark, q.index_ticks);
            true
        } else {
            false
        }
    }

    /// Refreshes mark/index prices for all `instruments` from `price_source`.
    pub fn refresh_marks(&mut self, instruments: &[InstrumentId], price_source: &dyn PriceSource) {
        for &inst in instruments {
            let _ = self.refresh_mark(inst, price_source);
        }
    }

    #[inline]
    fn get_mark(&self, instrument: InstrumentId) -> Option<MarkEntry> {
        if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                let entry = self.dense_marks[u];
                return entry.set.then_some(entry);
            }
        }
        self.sparse_marks
            .get(&instrument)
            .copied()
            .filter(|e| e.set)
    }

    #[inline]
    fn record_mark(
        &mut self,
        instrument: InstrumentId,
        mark_price_ticks: u128,
        index_price_ticks: u128,
    ) -> u64 {
        if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                let entry = &mut self.dense_marks[u];
                if entry.set
                    && entry.mark_price_ticks == mark_price_ticks
                    && entry.index_price_ticks == index_price_ticks
                {
                    return entry.seq;
                }
                self.marks_epoch = self.marks_epoch.wrapping_add(1);
                let seq = self.marks_epoch;
                *entry = MarkEntry {
                    mark_price_ticks,
                    index_price_ticks,
                    seq,
                    set: true,
                };
                return seq;
            }
        }
        if let Some(entry) = self.sparse_marks.get(&instrument).copied() {
            if entry.set
                && entry.mark_price_ticks == mark_price_ticks
                && entry.index_price_ticks == index_price_ticks
            {
                return entry.seq;
            }
        }
        self.marks_epoch = self.marks_epoch.wrapping_add(1);
        let seq = self.marks_epoch;
        self.sparse_marks.insert(
            instrument,
            MarkEntry {
                mark_price_ticks,
                index_price_ticks,
                seq,
                set: true,
            },
        );
        seq
    }

    /// Marks an existing resting order as `PendingCancel` while keeping **all** its
    /// reserves, `resting_reducing` lots, and open-order counts intact until `release` (Claude R4).
    ///
    /// # Errors
    /// Returns [`RiskError::OrderNotFound`] if `order_id` is not active.
    pub fn mark_pending_cancel(&mut self, order_id: OrderId) -> Result<(), RiskError> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RiskError::OrderNotFound(order_id.0));
        };
        if !self.live_orders[slot].active {
            return Err(RiskError::OrderNotFound(order_id.0));
        }
        self.live_orders[slot].pending_cancel = true;
        Ok(())
    }

    /// Returns total currently reserved `(cash_quanta, base_quanta)` for `account`
    /// across both committed resting orders and unsettled pending holds.
    #[must_use]
    pub fn account_reserved(&self, account: AccountId) -> (i128, u128) {
        self.get_account_slot(account).map_or((0, 0), |slot| {
            let r = &self.accounts[slot];
            (
                r.reserved_cash.saturating_add(r.pending_reserved_cash),
                r.reserved_base.saturating_add(r.pending_reserved_base),
            )
        })
    }

    /// Returns cumulative booked cash+fees on resting order `order_id` (for testing **I4**).
    #[must_use]
    pub fn order_booking_stats(&self, order_id: OrderId) -> Option<(u64, i128, i128, i128)> {
        self.find_slot(order_id).and_then(|slot| {
            let o = &self.live_orders[slot];
            o.active.then_some((
                o.remaining_lots,
                o.reserved_cash,
                o.booked_cash_and_fees,
                o.initial_reserved_total,
            ))
        })
    }

    /// Evaluates portfolio risk-reducing inequality `order_cost_term + b_after <= b_before` (XM3-13b)
    /// honoring the gate's active `FeeTreatment`.
    pub fn check_portfolio_xm3_13b(
        &self,
        order: &NewOrderInput,
        b_before: i128,
        b_after: i128,
        fee_model: &dyn FeeModel,
    ) -> Result<bool, RejectReason> {
        let (_, _, _, _, per_lot_signed) = compute_order_risk_terms(
            order.instrument_id,
            order.kind,
            order.side,
            order.qty_lots,
            order.limit_price_ticks,
            order.mark_price_ticks,
            order.index_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
            self.config.cash_quantum,
            self.config.fee_treatment,
            fee_model,
        )?;
        let order_term = i128::from(order.qty_lots)
            .checked_mul(per_lot_signed)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let lhs = order_term
            .checked_add(b_after)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok(lhs <= b_before)
    }

    #[inline]
    fn find_slot(&self, order_id: OrderId) -> Option<usize> {
        self.order_map.get(order_id.0)
    }

    #[inline]
    fn alloc_order_slot(&mut self, entry: LiveOrder) -> usize {
        if let Some(slot) = self.free_slots.pop() {
            self.live_orders[slot] = entry;
            slot
        } else {
            self.live_orders.push(entry);
            self.live_orders.len() - 1
        }
    }

    #[inline]
    fn alloc_pending_slot(&mut self, entry: PendingHold) -> usize {
        if let Some(slot) = self.free_pending_slots.pop() {
            self.pending_holds[slot] = entry;
            slot
        } else {
            self.pending_holds.push(entry);
            self.pending_holds.len() - 1
        }
    }

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`,
    /// returning `Err(RejectReason::InvalidState)` and rolling back `hold` if
    /// `order_id` is already live (unless `hold` is an in-place resize of `order_id`).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on duplicate live `order_id` or missing
    /// target order during an in-place resize.
    pub fn try_commit(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<(), RejectReason> {
        if hold.replaces_order != Some(order_id) && self.find_slot(order_id).is_some() {
            self.rollback(hold);
            return Err(RejectReason::InvalidState);
        }
        self.commit(hold, order_id);
        Ok(())
    }

    /// Recomputes `d_lot`, `frag_loss_quanta`, `raw_loss_quanta` for a single order at `(new_mark, new_index)`.
    #[allow(clippy::too_many_arguments)]
    fn recompute_order_loss_at_mark(
        &self,
        instrument: InstrumentId,
        kind: InstrumentKind,
        side: Side,
        qty_lots: u64,
        limit_ticks: u128,
        new_mark: u128,
        new_index: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        per_lot_fee_slack: i128,
        sell_fee_bound: SellFeeBound,
        fee_model: &dyn FeeModel,
    ) -> Result<(i128, i128, i128), RejectReason> {
        if kind == InstrumentKind::Spot && side == Side::Buy {
            return Ok((0, 0, 0));
        }
        let (d_lot, _) = per_lot_mark_delta_and_principal(
            side,
            limit_ticks,
            new_mark,
            lot_size,
            contract_num,
            contract_den,
            self.config.cash_quantum,
        )
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let qty_i128 = i128::from(qty_lots);
        let raw_loss = qty_i128
            .checked_mul(d_lot)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let frag_loss = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => {
                let per_lot_comb = match (side, sell_fee_bound) {
                    (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => fee_model
                        .certified_max_loss_plus_fee_per_lot(
                            instrument,
                            Side::Sell,
                            limit_ticks,
                            new_mark,
                            new_index,
                        )
                        .map_err(|_| RejectReason::InvalidState)?
                        .ok_or(RejectReason::FeeUncertified)?,
                    _ => d_lot
                        .checked_add(per_lot_fee_slack)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                };
                qty_i128
                    .checked_mul(per_lot_comb.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?
            }
            FeeTreatment::Adr0014 => raw_loss.max(0),
        };
        Ok((d_lot, frag_loss, raw_loss))
    }

    /// Refreshes resting & pending order losses on `(acct_slot, line_slot)` when mark/index changed.
    fn refresh_line_orders_for_mark(
        &mut self,
        acct_slot: usize,
        line_slot: usize,
        new_mark: u128,
        new_index: u128,
        new_mark_seq: u64,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let inst = self.acct_lines[line_slot].instrument_id;
        let line_cur = self.acct_lines[line_slot];
        if line_cur.live_order_count == 0 && line_cur.pending_order_count == 0 {
            self.acct_lines[line_slot].mark_price_ticks = new_mark;
            self.acct_lines[line_slot].index_price_ticks = new_index;
            self.acct_lines[line_slot].last_mark_seq = new_mark_seq;
            self.acct_lines[line_slot].cached_req_valid = false;
            self.accounts[acct_slot].cached_total_valid = false;
            return Ok(());
        }

        let mut rest_frag = 0_i128;
        let mut rest_raw_pos = 0_i128;
        let mut cursor = self.accounts[acct_slot].head_order;
        while let Some(slot) = cursor {
            let ord = self.live_orders[slot];
            cursor = ord.next_in_acct;
            if !ord.active
                || ord.order.instrument_id != inst
                || ord.order.kind == InstrumentKind::Spot
            {
                continue;
            }
            let (d_lot, frag, raw) = if ord.order.mark_price_ticks == new_mark
                && ord.order.index_price_ticks == new_index
            {
                (ord.d_lot, ord.frag_loss_quanta, ord.raw_loss_quanta)
            } else {
                let (d_lot, frag, raw) = self.recompute_order_loss_at_mark(
                    inst,
                    ord.order.kind,
                    ord.order.side,
                    ord.remaining_lots,
                    ord.order.limit_price_ticks,
                    new_mark,
                    new_index,
                    ord.order.lot_size,
                    ord.order.contract_num,
                    ord.order.contract_den,
                    ord.per_lot_fee_slack,
                    ord.sell_fee_bound,
                    fee_model,
                )?;
                let mut_ord = &mut self.live_orders[slot];
                mut_ord.d_lot = d_lot;
                mut_ord.frag_loss_quanta = frag;
                mut_ord.raw_loss_quanta = raw;
                mut_ord.per_lot_frag_loss = if mut_ord.remaining_lots > 0 {
                    frag / i128::from(mut_ord.remaining_lots)
                } else {
                    0
                };
                mut_ord.order.mark_price_ticks = new_mark;
                mut_ord.order.index_price_ticks = new_index;
                mut_ord.mark_seq = new_mark_seq;
                (d_lot, frag, raw)
            };
            let _ = d_lot;
            rest_frag = rest_frag
                .checked_add(frag)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            rest_raw_pos = rest_raw_pos
                .checked_add(raw.max(0))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        // Refresh pending holds on this instrument (for non-resize holds; resize delta stays bounded).
        let mut pend_frag = 0_i128;
        let mut pend_raw_pos = 0_i128;
        let mut pcursor = self.accounts[acct_slot].head_pending;
        while let Some(pslot) = pcursor {
            let ph = self.pending_holds[pslot];
            pcursor = ph.next_in_acct;
            if !ph.active || ph.instrument != inst || ph.kind == InstrumentKind::Spot {
                continue;
            }
            if ph.replaces_order.is_none() {
                let (d_lot, frag, raw) =
                    if ph.mark_price_ticks == new_mark && ph.index_price_ticks == new_index {
                        (ph.d_lot, ph.frag_loss_quanta, ph.raw_loss_quanta)
                    } else {
                        let (d_lot, frag, raw) = self.recompute_order_loss_at_mark(
                            inst,
                            ph.kind,
                            ph.side,
                            ph.qty_lots,
                            ph.limit_price_ticks,
                            new_mark,
                            new_index,
                            ph.lot_size,
                            ph.contract_num,
                            ph.contract_den,
                            ph.per_lot_fee_slack,
                            ph.sell_fee_bound,
                            fee_model,
                        )?;
                        let mut_ph = &mut self.pending_holds[pslot];
                        mut_ph.d_lot = d_lot;
                        mut_ph.frag_loss_quanta = frag;
                        mut_ph.raw_loss_quanta = raw;
                        mut_ph.delta_frag_loss = frag;
                        mut_ph.delta_raw_loss_pos = raw.max(0);
                        mut_ph.mark_price_ticks = new_mark;
                        mut_ph.index_price_ticks = new_index;
                        mut_ph.mark_seq = new_mark_seq;
                        (d_lot, frag, raw)
                    };
                let _ = d_lot;
                pend_frag = pend_frag
                    .checked_add(frag)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                pend_raw_pos = pend_raw_pos
                    .checked_add(raw.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            } else {
                pend_frag = pend_frag
                    .checked_add(ph.delta_frag_loss)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                pend_raw_pos = pend_raw_pos
                    .checked_add(ph.delta_raw_loss_pos)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
        }

        let line = &mut self.acct_lines[line_slot];
        line.resting_frag_loss = rest_frag;
        line.resting_raw_loss_pos = rest_raw_pos;
        line.pending_frag_loss = pend_frag;
        line.pending_raw_loss_pos = pend_raw_pos;
        line.mark_price_ticks = new_mark;
        line.index_price_ticks = new_index;
        line.last_mark_seq = new_mark_seq;
        line.cached_req_valid = false;
        self.accounts[acct_slot].cached_total_valid = false;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_line_req_from_parts(
        &self,
        kind: InstrumentKind,
        q_lots: i64,
        mark_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        buys: u64,
        sells: u64,
        frag_loss: i128,
        raw_loss_pos: i128,
        cash_buy: i128,
        cash_sell: i128,
        cand_side: Option<Side>,
    ) -> Result<i128, RejectReason> {
        if kind == InstrumentKind::Spot {
            return Ok(0);
        }
        let q = i128::from(q_lots);
        match self.config.fill_subset_semantics {
            FillSubsetSemantics::WorstCaseFillSubset => {
                if q_lots == 0 && buys == 0 && sells == 0 && frag_loss == 0 && raw_loss_pos == 0 {
                    return Ok(0);
                }
                let (im_q, _) = if q_lots == 0 {
                    (0, 0)
                } else {
                    self.tier_table
                        .margin_for_lots(q, mark_price_ticks, lot_size, contract_num, contract_den)
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                };
                let im_b = if buys == 0 {
                    im_q
                } else {
                    let qb = q
                        .checked_add(i128::from(buys))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    self.tier_table
                        .margin_for_lots(qb, mark_price_ticks, lot_size, contract_num, contract_den)
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                        .0
                };
                let im_s = if sells == 0 {
                    im_q
                } else {
                    let qs = q
                        .checked_sub(i128::from(sells))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    self.tier_table
                        .margin_for_lots(qs, mark_price_ticks, lot_size, contract_num, contract_den)
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                        .0
                };
                let worst_im = im_q.max(im_b).max(im_s);
                let loss = match self.config.fee_treatment {
                    FeeTreatment::RestingFeesIncluded => frag_loss,
                    FeeTreatment::Adr0014 => raw_loss_pos,
                };
                let _ = cand_side;
                worst_im
                    .checked_add(loss)
                    .ok_or(RejectReason::ArithmeticOverflow)
            }
            FillSubsetSemantics::AllOrdersFilled => {
                let cq = self.config.cash_quantum;
                let net_lots = q
                    .checked_add(i128::from(buys))
                    .and_then(|v| v.checked_sub(i128::from(sells)))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let (im_net, _) = self
                    .tier_table
                    .margin_for_lots(
                        net_lots,
                        mark_price_ticks,
                        lot_size,
                        contract_num,
                        contract_den,
                    )
                    .map_err(|_| RejectReason::ArithmeticOverflow)?;
                let value_old = signed_value_cq(
                    cq,
                    q,
                    mark_price_ticks,
                    lot_size,
                    contract_num,
                    contract_den,
                )?;
                let value_new = signed_value_cq(
                    cq,
                    net_lots,
                    mark_price_ticks,
                    lot_size,
                    contract_num,
                    contract_den,
                )?;
                let dv = cash_buy
                    .checked_add(cash_sell)
                    .and_then(|v| v.checked_add(value_new))
                    .and_then(|v| v.checked_sub(value_old))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                im_net
                    .checked_sub(dv)
                    .ok_or(RejectReason::ArithmeticOverflow)
            }
        }
    }

    #[inline]
    fn compute_stored_line_req(&self, line: &AcctLineState) -> Result<i128, RejectReason> {
        let buys = line
            .resting_buys
            .checked_add(line.pending_buys)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let sells = line
            .resting_sells
            .checked_add(line.pending_sells)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let frag = line
            .resting_frag_loss
            .checked_add(line.pending_frag_loss)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let raw_pos = line
            .resting_raw_loss_pos
            .checked_add(line.pending_raw_loss_pos)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let cb = line
            .resting_cash_buy
            .checked_add(line.pending_cash_buy)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let cs = line
            .resting_cash_sell
            .checked_add(line.pending_cash_sell)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        self.compute_line_req_from_parts(
            line.kind,
            line.pos_lots,
            line.mark_price_ticks,
            line.lot_size,
            line.contract_num,
            line.contract_den,
            buys,
            sells,
            frag,
            raw_pos,
            cb,
            cs,
            None,
        )
    }

    fn update_line_cached_req(&mut self, acct_slot: usize, line_slot: usize) {
        let line = self.acct_lines[line_slot];
        if !line.active {
            return;
        }
        let Ok(new_req) = self.compute_stored_line_req(&line) else {
            self.acct_lines[line_slot].cached_req_valid = false;
            self.accounts[acct_slot].cached_total_valid = false;
            return;
        };
        if line.cached_req_valid && self.accounts[acct_slot].cached_total_valid {
            if let Some(updated_total) = self.accounts[acct_slot]
                .cached_total_req
                .checked_sub(line.cached_req)
                .and_then(|v| v.checked_add(new_req))
            {
                self.accounts[acct_slot].cached_total_req = updated_total;
            } else {
                self.accounts[acct_slot].cached_total_valid = false;
            }
        } else {
            self.accounts[acct_slot].cached_total_valid = false;
        }
        self.acct_lines[line_slot].cached_req = new_req;
        self.acct_lines[line_slot].cached_req_valid = true;
    }

    fn ensure_account_total_valid(&mut self, acct_slot: usize) -> Result<i128, RejectReason> {
        if self.accounts[acct_slot].cached_total_valid {
            return Ok(self.accounts[acct_slot].cached_total_req);
        }
        let mut total = 0_i128;
        let mut cursor = self.accounts[acct_slot].head_line;
        while let Some(line_slot) = cursor {
            let line = self.acct_lines[line_slot];
            cursor = line.next_line;
            if !line.active || line.kind == InstrumentKind::Spot {
                continue;
            }
            let req = if line.cached_req_valid {
                line.cached_req
            } else {
                let r = self.compute_stored_line_req(&line)?;
                self.acct_lines[line_slot].cached_req = r;
                self.acct_lines[line_slot].cached_req_valid = true;
                r
            };
            total = total
                .checked_add(req)
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }
        self.accounts[acct_slot].cached_total_req = total;
        self.accounts[acct_slot].cached_total_valid = true;
        Ok(total)
    }

    /// Synchronizes `positions` and any changed instrument marks into `acct_slot`'s lines.
    #[allow(clippy::too_many_arguments)]
    fn sync_account_lines(
        &mut self,
        acct_slot: usize,
        account: AccountId,
        positions: &[PositionEntry],
        cand_inst: InstrumentId,
        cand_mark: u128,
        cand_index: u128,
        cand_mark_seq: u64,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let eval_gen = self.accounts[acct_slot].eval_gen.wrapping_add(1);
        self.accounts[acct_slot].eval_gen = eval_gen;
        let mut visited_non_zero = 0_usize;

        for pos in positions {
            if pos.kind == InstrumentKind::Spot {
                continue;
            }
            if pos.lot_size == 0
                || pos.contract_num == 0
                || pos.contract_den == 0
                || pos.tick_size == 0
                || (pos.kind != InstrumentKind::Option && pos.mark_price_ticks == 0)
            {
                return Err(RejectReason::InvalidState);
            }
            let line_slot = self.get_or_create_line_slot(
                acct_slot,
                account,
                pos.instrument_id,
                pos.kind,
                pos.mark_price_ticks,
                pos.index_price_ticks,
                pos.lot_size,
                pos.contract_num,
                pos.contract_den,
            );
            let prev_line = self.acct_lines[line_slot];
            let already_seen = prev_line.last_seen_gen == eval_gen;
            self.acct_lines[line_slot].last_seen_gen = eval_gen;

            if pos.position_lots != 0 && !already_seen {
                visited_non_zero += 1;
            }

            let (eff_mark, eff_index, eff_seq) = if pos.instrument_id == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if pos.mark_price_ticks != prev_line.last_host_pos_mark
                || pos.index_price_ticks != prev_line.last_host_pos_index
            {
                let seq = self.record_mark(
                    pos.instrument_id,
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                );
                (pos.mark_price_ticks, pos.index_price_ticks, seq)
            } else if let Some(me) = self.get_mark(pos.instrument_id) {
                if me.seq >= prev_line.last_mark_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                        prev_line.last_mark_seq,
                    )
                }
            } else {
                (
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                    prev_line.last_mark_seq,
                )
            };

            self.acct_lines[line_slot].last_host_pos_mark = pos.mark_price_ticks;
            self.acct_lines[line_slot].last_host_pos_index = pos.index_price_ticks;

            if prev_line.pos_lots == 0 && pos.position_lots != 0 {
                self.accounts[acct_slot].non_zero_pos_count += 1;
            } else if prev_line.pos_lots != 0 && pos.position_lots == 0 {
                self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                    .non_zero_pos_count
                    .saturating_sub(1);
            }

            let mark_changed = eff_mark != prev_line.mark_price_ticks
                || eff_index != prev_line.index_price_ticks
                || eff_seq != prev_line.last_mark_seq;
            let specs_changed = prev_line.pos_lots != pos.position_lots
                || prev_line.kind != pos.kind
                || prev_line.lot_size != pos.lot_size
                || prev_line.contract_num != pos.contract_num
                || prev_line.contract_den != pos.contract_den;

            if mark_changed {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, eff_mark, eff_index, eff_seq, fee_model,
                )?;
            }
            if specs_changed || mark_changed || !self.acct_lines[line_slot].cached_req_valid {
                let line_mut = &mut self.acct_lines[line_slot];
                line_mut.pos_lots = pos.position_lots;
                line_mut.kind = pos.kind;
                line_mut.lot_size = pos.lot_size;
                line_mut.contract_num = pos.contract_num;
                line_mut.contract_den = pos.contract_den;
                line_mut.mark_price_ticks = eff_mark;
                line_mut.index_price_ticks = eff_index;
                line_mut.last_mark_seq = eff_seq;
                self.update_line_cached_req(acct_slot, line_slot);
            }
        }

        // Only walk account's line list when a position was dropped or marks_epoch changed.
        let need_line_sweep = visited_non_zero != self.accounts[acct_slot].non_zero_pos_count
            || self.accounts[acct_slot].last_marks_epoch != self.marks_epoch;
        if need_line_sweep {
            let mut cursor = self.accounts[acct_slot].head_line;
            while let Some(line_slot) = cursor {
                let line = self.acct_lines[line_slot];
                cursor = line.next_line;
                if !line.active || line.kind == InstrumentKind::Spot {
                    continue;
                }
                if line.pos_lots != 0 && line.last_seen_gen != eval_gen {
                    self.acct_lines[line_slot].pos_lots = 0;
                    self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                        .non_zero_pos_count
                        .saturating_sub(1);
                    self.acct_lines[line_slot].cached_req_valid = false;
                    self.accounts[acct_slot].cached_total_valid = false;
                }
                if let Some(me) = self.get_mark(line.instrument_id) {
                    if me.seq > self.acct_lines[line_slot].last_mark_seq
                        || me.mark_price_ticks != self.acct_lines[line_slot].mark_price_ticks
                    {
                        self.refresh_line_orders_for_mark(
                            acct_slot,
                            line_slot,
                            me.mark_price_ticks,
                            me.index_price_ticks,
                            me.seq,
                            fee_model,
                        )?;
                    }
                }
                if !self.acct_lines[line_slot].cached_req_valid {
                    self.update_line_cached_req(acct_slot, line_slot);
                }
                self.maybe_free_line(acct_slot, line_slot);
            }
            self.accounts[acct_slot].last_marks_epoch = self.marks_epoch;
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_resting_with_oracle(
        &mut self,
        acct_slot: usize,
        positions: &[PositionEntry],
        cand_inst: InstrumentId,
        cand_mark: u128,
        cand_index: u128,
        cand_mark_seq: u64,
        skip_order: Option<OrderId>,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        self.resting_scratch.clear();

        // Ensure marks from positions are reflected in dense/sparse marks for non-cand instruments.
        for pos in positions {
            if pos.instrument_id != cand_inst {
                let line_opt =
                    self.get_line_slot(self.accounts[acct_slot].account, pos.instrument_id);
                let host_changed = line_opt.is_none_or(|ls| {
                    let l = self.acct_lines[ls];
                    pos.mark_price_ticks != l.last_host_pos_mark
                        || pos.index_price_ticks != l.last_host_pos_index
                });
                if host_changed {
                    self.record_mark(
                        pos.instrument_id,
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                    );
                }
            }
        }

        let mut cursor = self.accounts[acct_slot].head_order;
        while let Some(slot) = cursor {
            let ord = self.live_orders[slot];
            cursor = ord.next_in_acct;
            if !ord.active || skip_order == Some(ord.order_id) {
                continue;
            }
            let (eff_mark, eff_index, eff_seq) = if ord.order.instrument_id == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if let Some(me) = self.get_mark(ord.order.instrument_id) {
                if me.seq >= ord.mark_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (
                        ord.order.mark_price_ticks,
                        ord.order.index_price_ticks,
                        ord.mark_seq,
                    )
                }
            } else {
                (
                    ord.order.mark_price_ticks,
                    ord.order.index_price_ticks,
                    ord.mark_seq,
                )
            };

            let (frag_loss, raw_loss) = if eff_mark == ord.order.mark_price_ticks
                && eff_index == ord.order.index_price_ticks
            {
                (ord.frag_loss_quanta, ord.raw_loss_quanta)
            } else {
                let (d_lot, frag, raw) = self.recompute_order_loss_at_mark(
                    ord.order.instrument_id,
                    ord.order.kind,
                    ord.order.side,
                    ord.remaining_lots,
                    ord.order.limit_price_ticks,
                    eff_mark,
                    eff_index,
                    ord.order.lot_size,
                    ord.order.contract_num,
                    ord.order.contract_den,
                    ord.per_lot_fee_slack,
                    ord.sell_fee_bound,
                    fee_model,
                )?;
                let mut_ord = &mut self.live_orders[slot];
                mut_ord.d_lot = d_lot;
                mut_ord.frag_loss_quanta = frag;
                mut_ord.raw_loss_quanta = raw;
                mut_ord.order.mark_price_ticks = eff_mark;
                mut_ord.order.index_price_ticks = eff_index;
                mut_ord.mark_seq = eff_seq;
                (frag, raw)
            };

            self.resting_scratch.push(RestingOrderExposure {
                instrument_id: ord.order.instrument_id,
                kind: ord.order.kind,
                side: ord.order.side,
                qty_lots: ord.remaining_lots,
                limit_price_ticks: ord.order.limit_price_ticks,
                mark_price_ticks: eff_mark,
                index_price_ticks: eff_index,
                lot_size: ord.order.lot_size,
                contract_num: ord.order.contract_num,
                contract_den: ord.order.contract_den,
                tick_size: ord.order.tick_size,
                frag_loss_quanta: frag_loss,
                raw_loss_quanta: raw_loss,
                res_excluded: ord.res_excluded,
                res_quanta: ord.reserved_cash,
            });
        }

        // Also include unsettled pending holds for this account!
        let mut pcursor = self.accounts[acct_slot].head_pending;
        while let Some(pslot) = pcursor {
            let ph = self.pending_holds[pslot];
            pcursor = ph.next_in_acct;
            if !ph.active {
                continue;
            }
            if ph.replaces_order.is_none() {
                let (eff_mark, eff_index) = if ph.instrument == cand_inst {
                    (cand_mark, cand_index)
                } else if let Some(me) = self.get_mark(ph.instrument) {
                    if me.seq >= ph.mark_seq {
                        (me.mark_price_ticks, me.index_price_ticks)
                    } else {
                        (ph.mark_price_ticks, ph.index_price_ticks)
                    }
                } else {
                    (ph.mark_price_ticks, ph.index_price_ticks)
                };
                let (frag_loss, raw_loss) =
                    if eff_mark == ph.mark_price_ticks && eff_index == ph.index_price_ticks {
                        (ph.frag_loss_quanta, ph.raw_loss_quanta)
                    } else {
                        let (_, frag, raw) = self.recompute_order_loss_at_mark(
                            ph.instrument,
                            ph.kind,
                            ph.side,
                            ph.qty_lots,
                            ph.limit_price_ticks,
                            eff_mark,
                            eff_index,
                            ph.lot_size,
                            ph.contract_num,
                            ph.contract_den,
                            ph.per_lot_fee_slack,
                            ph.sell_fee_bound,
                            fee_model,
                        )?;
                        (frag, raw)
                    };
                self.resting_scratch.push(RestingOrderExposure {
                    instrument_id: ph.instrument,
                    kind: ph.kind,
                    side: ph.side,
                    qty_lots: ph.qty_lots,
                    limit_price_ticks: ph.limit_price_ticks,
                    mark_price_ticks: eff_mark,
                    index_price_ticks: eff_index,
                    lot_size: ph.lot_size,
                    contract_num: ph.contract_num,
                    contract_den: ph.contract_den,
                    tick_size: ph.tick_size,
                    frag_loss_quanta: frag_loss,
                    raw_loss_quanta: raw_loss,
                    res_excluded: ph.res_excluded,
                    res_quanta: ph.res_quanta,
                });
            } else if ph.delta_buys > 0
                || ph.delta_sells > 0
                || ph.delta_frag_loss > 0
                || ph.delta_raw_loss_pos > 0
            {
                let delta_lots = ph.delta_buys.max(ph.delta_sells);
                self.resting_scratch.push(RestingOrderExposure {
                    instrument_id: ph.instrument,
                    kind: ph.kind,
                    side: ph.side,
                    qty_lots: delta_lots,
                    limit_price_ticks: ph.limit_price_ticks,
                    mark_price_ticks: ph.mark_price_ticks,
                    index_price_ticks: ph.index_price_ticks,
                    lot_size: ph.lot_size,
                    contract_num: ph.contract_num,
                    contract_den: ph.contract_den,
                    tick_size: ph.tick_size,
                    frag_loss_quanta: ph.delta_frag_loss,
                    raw_loss_quanta: ph.delta_raw_loss_pos,
                    res_excluded: ph.res_excluded,
                    res_quanta: ph.delta_spot_res_cash,
                });
            }
        }

        Ok(())
    }

    /// Checks aggregate scope limits combining committed `ScopeOrderLedger` and
    /// unsettled `pending_holds` when `pending_holds` is non-empty.
    #[allow(clippy::too_many_arguments)]
    fn check_pending_scope_aggregates(
        &self,
        rule: &crate::limits::CompiledScopeRule,
        ctx: &RiskContext,
        order: &NewOrderInput,
        scope_exposure: &dyn ScopeExposureView,
        quote: Option<&ReferenceQuote>,
        replaces_order: Option<OrderId>,
    ) -> Result<(), RejectReason> {
        let order_notional = compute_order_notional_with_ref(order, quote)?;
        let replaces_existing = replaces_order.is_some();

        for &(scope_key, ref thr, _) in rule.aggregates.as_slice() {
            let (pend_open, pend_buy_notional, pend_sell_notional) =
                self.pending_scope_ledger.scope_totals(scope_key);
            let (pend_inst_buys, pend_inst_sells) = self
                .pending_scope_ledger
                .inst_lots(scope_key, order.instrument_id);

            if !order.is_cancel
                && !replaces_existing
                && thr.max_open_orders.is_some_and(|max| {
                    self.scope_orders
                        .open_orders(scope_key)
                        .saturating_add(pend_open)
                        >= max
                })
            {
                return Err(RejectReason::MaxOpenOrdersExceeded);
            }

            let old_live_opt = replaces_order.and_then(|old_id| {
                self.find_slot(old_id)
                    .map(|s| self.live_orders[s])
                    .filter(|o| o.active && o.scope_chain.contains(&scope_key))
            });

            let mut cached_scope_red: Option<bool> = None;
            let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
                let s_pos = scope_exposure
                    .scope_position_lots(scope_key, order.instrument_id)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_b, mut rest_s) = self
                    .scope_orders
                    .resting_lots(scope_key, order.instrument_id);
                if let Some(old_o) = old_live_opt {
                    if old_o.order.instrument_id == order.instrument_id {
                        match old_o.order.side {
                            Side::Buy => rest_b = rest_b.saturating_sub(old_o.remaining_lots),
                            Side::Sell => rest_s = rest_s.saturating_sub(old_o.remaining_lots),
                        }
                    }
                }
                let tot_b = rest_b.saturating_add(pend_inst_buys);
                let tot_s = rest_s.saturating_add(pend_inst_sells);
                let same_side_resting = match order.side {
                    Side::Buy => tot_b,
                    Side::Sell => tot_s,
                };
                let scope_red = is_per_instrument_reducing(
                    order.kind,
                    order.side,
                    order.qty_lots,
                    i128::from(s_pos),
                    same_side_resting,
                );
                Ok((s_pos, tot_b, tot_s, scope_red))
            };

            if let Some(max_pos) = thr.max_position_abs {
                let (s_pos, tot_b, tot_s, scope_red) = query_scope_pos()?;
                cached_scope_red = Some(scope_red);
                if max_pos < 0 {
                    return Err(RejectReason::PositionLimitExceeded);
                }
                if !scope_red {
                    let cur_i128 = i128::from(s_pos);
                    let cand_pos = match order.side {
                        Side::Buy => cur_i128
                            .checked_add(i128::from(tot_b))
                            .and_then(|v| v.checked_add(i128::from(order.qty_lots))),
                        Side::Sell => cur_i128
                            .checked_sub(i128::from(tot_s))
                            .and_then(|v| v.checked_sub(i128::from(order.qty_lots))),
                    }
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                    if cand_pos.unsigned_abs() > max_pos.unsigned_abs() {
                        return Err(RejectReason::PositionLimitExceeded);
                    }
                }
            }

            if thr.max_gross_notional.is_some() || thr.max_leverage_bps.is_some() {
                let cur_gross = scope_exposure
                    .scope_gross_notional(scope_key)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_buy, mut rest_sell) =
                    self.scope_orders.scope_resting_notionals(scope_key);
                if let Some(old_o) = old_live_opt {
                    match old_o.order.side {
                        Side::Buy => rest_buy = rest_buy.saturating_sub(old_o.remaining_notional),
                        Side::Sell => {
                            rest_sell = rest_sell.saturating_sub(old_o.remaining_notional)
                        }
                    }
                }
                let proj_gross = cur_gross
                    .unsigned_abs()
                    .checked_add(rest_buy)
                    .and_then(|v| v.checked_add(rest_sell))
                    .and_then(|v| v.checked_add(pend_buy_notional))
                    .and_then(|v| v.checked_add(pend_sell_notional))
                    .and_then(|v| v.checked_add(order_notional))
                    .ok_or(RejectReason::ArithmeticOverflow)?;

                if thr.max_gross_notional.is_some_and(|max| proj_gross > max) {
                    let scope_red = match cached_scope_red {
                        Some(r) => r,
                        None => {
                            let r = query_scope_pos()?.3;
                            cached_scope_red = Some(r);
                            r
                        }
                    };
                    if !scope_red {
                        return Err(RejectReason::GrossNotionalExceeded);
                    }
                }

                if let Some(max_lev_bps) = thr.max_leverage_bps {
                    let equity_opt = scope_exposure
                        .scope_equity_quanta(scope_key)
                        .map_err(|_| RejectReason::InvalidState)?;
                    let lev_exceeded = match equity_opt {
                        None => true,
                        Some(equity) if equity <= 0 => true,
                        Some(equity) => {
                            let lhs = proj_gross
                                .checked_mul(10_000)
                                .ok_or(RejectReason::ArithmeticOverflow)?;
                            let rhs = equity
                                .unsigned_abs()
                                .checked_mul(u128::from(max_lev_bps))
                                .ok_or(RejectReason::ArithmeticOverflow)?;
                            lhs > rhs
                        }
                    };
                    if lev_exceeded {
                        let scope_red = match cached_scope_red {
                            Some(r) => r,
                            None => {
                                let r = query_scope_pos()?.3;
                                cached_scope_red = Some(r);
                                r
                            }
                        };
                        if !scope_red {
                            return Err(RejectReason::LeverageExceeded);
                        }
                    }
                }
            }

            if let Some(max_net) = thr.max_net_notional {
                let cur_net = scope_exposure
                    .scope_net_notional(scope_key)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_buy, mut rest_sell) =
                    self.scope_orders.scope_resting_notionals(scope_key);
                if let Some(old_o) = old_live_opt {
                    match old_o.order.side {
                        Side::Buy => rest_buy = rest_buy.saturating_sub(old_o.remaining_notional),
                        Side::Sell => {
                            rest_sell = rest_sell.saturating_sub(old_o.remaining_notional)
                        }
                    }
                }
                let tot_buy = rest_buy
                    .checked_add(pend_buy_notional)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let tot_sell = rest_sell
                    .checked_add(pend_sell_notional)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                let tot_buy_i128 =
                    i128::try_from(tot_buy).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let tot_sell_i128 =
                    i128::try_from(tot_sell).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let order_i128 =
                    i128::try_from(order_notional).map_err(|_| RejectReason::ArithmeticOverflow)?;
                let cand_net = match order.side {
                    Side::Buy => cur_net
                        .checked_add(tot_buy_i128)
                        .and_then(|v| v.checked_add(order_i128)),
                    Side::Sell => cur_net
                        .checked_sub(tot_sell_i128)
                        .and_then(|v| v.checked_sub(order_i128)),
                }
                .ok_or(RejectReason::ArithmeticOverflow)?;
                if cand_net.unsigned_abs() > max_net {
                    let scope_red = match cached_scope_red {
                        Some(r) => r,
                        None => query_scope_pos()?.3,
                    };
                    let reduces_net = scope_red
                        && cand_net.unsigned_abs() < cur_net.unsigned_abs()
                        && (cand_net == 0 || cand_net.signum() == cur_net.signum());
                    if !reduces_net {
                        return Err(RejectReason::NetNotionalExceeded);
                    }
                }
            }
        }
        let _ = ctx;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_and_build_hold(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: Option<&dyn ScopeExposureView>,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        is_privileged: bool,
        replaces_order: Option<OrderId>,
    ) -> Result<AdmissionHold, RejectReason> {
        if ctx.instrument != order.instrument_id {
            return Err(RejectReason::InvalidState);
        }
        if order.qty_lots == 0 {
            return Err(RejectReason::ZeroQuantity);
        }
        if order.lot_size == 0
            || order.contract_num == 0
            || order.contract_den == 0
            || order.tick_size == 0
            || (order.kind != InstrumentKind::Option && order.mark_price_ticks == 0)
        {
            return Err(RejectReason::InvalidState);
        }

        let positions = account_exposure
            .open_positions(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let collateral = account_exposure
            .collateral_quanta(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let cash = account_exposure
            .cash_quanta(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let cur_pos = account_exposure
            .position_lots(ctx.account, order.instrument_id)
            .map_err(|_| RejectReason::InvalidState)?;

        let cand_mark_seq = self.record_mark(
            order.instrument_id,
            order.mark_price_ticks,
            order.index_price_ticks,
        );
        let acct_slot = self.get_or_create_account_slot(ctx.account);

        let (old_order_opt, old_slot_opt) = if let Some(old_id) = replaces_order {
            let Some(old_slot) = self.find_slot(old_id) else {
                return Err(RejectReason::InvalidState);
            };
            let old = self.live_orders[old_slot];
            if !old.active || old.has_pending_resize() {
                return Err(RejectReason::InvalidState);
            }
            (Some(old), Some(old_slot))
        } else {
            (None, None)
        };

        // Compute existing spot-buy reservation (committed + pending, excluding `old_order_opt` if Spot Buy).
        let old_spot_res = old_order_opt
            .filter(|o| {
                o.res_excluded && o.order.kind == InstrumentKind::Spot && o.order.side == Side::Buy
            })
            .map_or(0, |o| o.reserved_cash);
        let existing_res = self.accounts[acct_slot]
            .spot_res_cash
            .checked_add(self.accounts[acct_slot].pending_spot_res_cash)
            .and_then(|v| v.checked_sub(old_spot_res))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        // Compute resting reducing lots for `order.instrument_id` in O(1) from AcctLineState!
        let cand_line_slot_opt = self.get_line_slot(ctx.account, order.instrument_id);
        let (line_buys_with_pending, line_sells_with_pending) = if let Some(ls) = cand_line_slot_opt
        {
            let l = &self.acct_lines[ls];
            let mut b = l
                .resting_buys
                .checked_add(l.pending_buys)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let mut s = l
                .resting_sells
                .checked_add(l.pending_sells)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if let Some(old) = old_order_opt {
                if old.order.instrument_id == order.instrument_id {
                    match old.order.side {
                        Side::Buy => b = b.saturating_sub(old.remaining_lots),
                        Side::Sell => s = s.saturating_sub(old.remaining_lots),
                    }
                }
            }
            (b, s)
        } else {
            (0, 0)
        };

        let resting_reducing = if cur_pos < 0 {
            line_buys_with_pending
        } else if cur_pos > 0 {
            line_sells_with_pending
        } else {
            0
        };

        let rule = self.hierarchy.compile_rule(ctx);

        if !is_privileged {
            if let Some(scope_view) = scope_exposure {
                let verdict = self.hierarchy.evaluate_compiled(
                    &rule,
                    ctx,
                    order,
                    i128::from(cur_pos),
                    resting_reducing,
                    scope_view,
                    &self.scope_orders,
                    quote,
                    now,
                    replaces_order.is_some(),
                );
                if let crate::types::RiskVerdict::Rejected(reason) = verdict {
                    return Err(reason);
                }
                if self.active_pending_count > 0 && !rule.aggregates.as_slice().is_empty() {
                    self.check_pending_scope_aggregates(
                        &rule,
                        ctx,
                        order,
                        scope_view,
                        quote,
                        replaces_order,
                    )?;
                }
            }
        }

        let is_reducing_inst = is_per_instrument_reducing(
            order.kind,
            order.side,
            order.qty_lots,
            i128::from(cur_pos),
            resting_reducing,
        );
        let is_short_option_buyback =
            order.kind == InstrumentKind::Option && order.side == Side::Buy && is_reducing_inst;

        // Compute candidate order risk terms under active FeeTreatment & FeeModel.
        let (cand_frag_loss, cand_raw_loss, cand_res, cand_fee_term, _) = compute_order_risk_terms(
            order.instrument_id,
            order.kind,
            order.side,
            order.qty_lots,
            order.limit_price_ticks,
            order.mark_price_ticks,
            order.index_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
            self.config.cash_quantum,
            self.config.fee_treatment,
            fee_model,
        )?;
        let (d_lot, _) = per_lot_mark_delta_and_principal(
            order.side,
            order.limit_price_ticks,
            order.mark_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
            self.config.cash_quantum,
        )
        .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let sell_fee_bound = fee_model.sell_fee_bound(order.instrument_id);
        let per_lot_fee_slack = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => {
                let fee_ind = fee_model
                    .max_fee_per_lot_index_independent(
                        order.instrument_id,
                        order.side,
                        order.limit_price_ticks,
                    )
                    .map_err(|_| RejectReason::InvalidState)?;
                match (order.side, sell_fee_bound) {
                    (Side::Buy, _) | (Side::Sell, SellFeeBound::NonIncreasing) => fee_ind,
                    (Side::Sell, SellFeeBound::BoundedByNotionalDelta) => {
                        let cq = i128::try_from(self.config.cash_quantum)
                            .map_err(|_| RejectReason::ArithmeticOverflow)?;
                        fee_ind
                            .checked_add(cq)
                            .ok_or(RejectReason::ArithmeticOverflow)?
                    }
                    (Side::Sell, SellFeeBound::RequiresCertifiedIntervalBound) => 0,
                }
            }
            FeeTreatment::Adr0014 => 0,
        };

        let order_notional = compute_order_notional_with_ref(order, quote)?;

        // Common OptionBuybackPolicy::StrictCash precondition BEFORE reducing exemption.
        if is_short_option_buyback {
            if let OptionBuybackPolicy::StrictCash(policy) = self.config.option_buyback_policy {
                let exempt = match policy {
                    StrictCashDefaultPolicy::AllowPrivilegedOnly => is_privileged,
                    StrictCashDefaultPolicy::AllowInReduceOnly => {
                        is_privileged || rule.scalar.kill_switch == KillSwitchMode::ReduceOnly
                    }
                    StrictCashDefaultPolicy::DenyAlways => false,
                };
                if !exempt {
                    let prem_raw = u128::from(order.qty_lots)
                        .checked_mul(order.limit_price_ticks)
                        .and_then(|v| v.checked_mul(order.lot_size))
                        .and_then(|v| v.checked_mul(order.contract_num))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    let premium = quantize_fee_quanta(
                        prem_raw,
                        order.contract_den,
                        self.config.cash_quantum,
                        true,
                    )
                    .map_err(|_| RejectReason::ArithmeticOverflow)?;
                    let cash_needed = premium
                        .checked_add(cand_fee_term)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    if cash < cash_needed {
                        return Err(RejectReason::InsufficientCash);
                    }
                }
            }
        }

        // Spot checks: buys reserve cash principal+fees; sells reserve base inventory per (account, asset).
        let is_spot_buy = order.kind == InstrumentKind::Spot && order.side == Side::Buy;
        let is_spot_sell = order.kind == InstrumentKind::Spot && order.side == Side::Sell;
        let mut reserved_base = 0_u128;
        let mut reserved_cash = cand_res;
        if is_spot_buy {
            let free_cash = cash
                .checked_sub(existing_res)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if free_cash < cand_res {
                return Err(RejectReason::InsufficientCash);
            }
        }
        if is_spot_sell {
            let base_needed = u128::from(order.qty_lots)
                .checked_mul(order.lot_size)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_avail = account_exposure
                .base_quanta(ctx.account, order.instrument_id.0)
                .map_err(|_| RejectReason::InvalidState)?;
            let old_base = old_order_opt
                .filter(|o| {
                    o.order.kind == InstrumentKind::Spot
                        && o.order.side == Side::Sell
                        && o.order.instrument_id == order.instrument_id
                })
                .map_or(0, |o| o.reserved_base);
            let already_res = cand_line_slot_opt
                .map_or(0, |ls| {
                    let l = self.acct_lines[ls];
                    l.committed_base.saturating_add(l.pending_base)
                })
                .saturating_sub(old_base);
            let already_res_i128 =
                i128::try_from(already_res).map_err(|_| RejectReason::ArithmeticOverflow)?;
            let free_base = base_avail
                .checked_sub(already_res_i128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_needed_i128 =
                i128::try_from(base_needed).map_err(|_| RejectReason::ArithmeticOverflow)?;
            if free_base < base_needed_i128 {
                return Err(RejectReason::InsufficientCollateral);
            }
            reserved_base = base_needed;
        }

        // Margin / collateral check with risk-reducing exemptions & lazy oracle evaluation.
        let res_excluded = is_spot_buy;
        let mut precomputed_line_req: Option<(i128, i128)> = None;
        if !is_spot_buy && !is_spot_sell {
            let lhs_fee = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => 0,
                FeeTreatment::Adr0014 => cand_fee_term,
            };
            let free_collateral = collateral
                .checked_sub(existing_res)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let avail_after_res = free_collateral
                .checked_sub(lhs_fee)
                .ok_or(RejectReason::ArithmeticOverflow)?;

            if let Some(oracle_impl) = oracle {
                self.collect_resting_with_oracle(
                    acct_slot,
                    positions,
                    order.instrument_id,
                    order.mark_price_ticks,
                    order.index_price_ticks,
                    cand_mark_seq,
                    replaces_order,
                    fee_model,
                )?;
                let cand_exp = RestingOrderExposure {
                    instrument_id: order.instrument_id,
                    kind: order.kind,
                    side: order.side,
                    qty_lots: order.qty_lots,
                    limit_price_ticks: order.limit_price_ticks,
                    mark_price_ticks: order.mark_price_ticks,
                    index_price_ticks: order.index_price_ticks,
                    lot_size: order.lot_size,
                    contract_num: order.contract_num,
                    contract_den: order.contract_den,
                    tick_size: order.tick_size,
                    frag_loss_quanta: cand_frag_loss,
                    raw_loss_quanta: cand_raw_loss,
                    res_excluded,
                    res_quanta: cand_res,
                };
                self.resting_scratch.push(cand_exp);
                let query_after = MarginQuery {
                    account: ctx.account,
                    collateral_quanta: collateral,
                    fee_treatment: self.config.fee_treatment,
                    positions,
                    resting_orders: &self.resting_scratch,
                    candidate: Some(order),
                };
                let res_after = oracle_impl
                    .evaluate_margin(&query_after)
                    .map_err(|_| RejectReason::InvalidState)?;
                self.resting_scratch.pop();

                let req_delta_free = avail_after_res >= res_after.required_with_orders;
                if !req_delta_free {
                    if is_privileged {
                        // Privileged closeout/intervention exempt from collateral check.
                    } else if is_reducing_inst {
                        // Lazy "before" evaluation ONLY when failing free-collateral and risk-reducing (#27)!
                        let query_before = MarginQuery {
                            account: ctx.account,
                            collateral_quanta: collateral,
                            fee_treatment: self.config.fee_treatment,
                            positions,
                            resting_orders: &self.resting_scratch,
                            candidate: None,
                        };
                        let res_before = oracle_impl
                            .evaluate_margin(&query_before)
                            .map_err(|_| RejectReason::InvalidState)?;
                        let xm3_ok = self.check_portfolio_xm3_13b(
                            order,
                            res_before.required_with_orders,
                            res_after.required_with_orders,
                            fee_model,
                        )?;
                        if !xm3_ok {
                            return Err(RejectReason::InsufficientCollateral);
                        }
                    } else {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                }
            } else {
                // Built-in additive margin evaluator (#1, #2, #4, #7, #10, #17, #27).
                let exempt_additive = if is_privileged {
                    true
                } else if is_reducing_inst {
                    if is_short_option_buyback {
                        match self.config.option_buyback_policy {
                            OptionBuybackPolicy::PerInstrumentExemption => true,
                            OptionBuybackPolicy::CollateralDelta
                            | OptionBuybackPolicy::StrictCash(_) => {
                                let loss_check = match self.config.fee_treatment {
                                    FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                                    FeeTreatment::Adr0014 => cand_raw_loss
                                        .max(0)
                                        .checked_add(lhs_fee)
                                        .ok_or(RejectReason::ArithmeticOverflow)?,
                                };
                                loss_check <= free_collateral.max(0)
                            }
                        }
                    } else {
                        true
                    }
                } else {
                    false
                };

                self.sync_account_lines(
                    acct_slot,
                    ctx.account,
                    positions,
                    order.instrument_id,
                    order.mark_price_ticks,
                    order.index_price_ticks,
                    cand_mark_seq,
                    fee_model,
                )?;

                if !exempt_additive {
                    let (cand_req_total, new_line_req) = self.eval_additive_candidate_req(
                        acct_slot,
                        order,
                        cand_mark_seq,
                        cand_frag_loss,
                        cand_raw_loss,
                        old_order_opt.as_ref(),
                        fee_model,
                    )?;
                    if avail_after_res < cand_req_total {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                    if replaces_order.is_none() {
                        precomputed_line_req = Some((cand_req_total, new_line_req));
                    }
                }
            }

            reserved_cash = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => cand_frag_loss,
                FeeTreatment::Adr0014 => cand_raw_loss
                    .max(0)
                    .checked_add(cand_fee_term)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
            };
        }

        // Validate that recording the pending hold & later commit will never overflow.
        let cand_cash_move = if !is_spot_buy && !is_spot_sell {
            order_cash_signed_cq(
                self.config.cash_quantum,
                order.side,
                order.qty_lots,
                order.limit_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            )?
        } else {
            0
        };

        let (
            delta_open_orders,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
        ) = if let Some(old) = old_order_opt {
            let d_cash = reserved_cash
                .checked_sub(old.reserved_cash)
                .map_or(0, |v| v.max(0));
            let d_base = reserved_base.saturating_sub(old.reserved_base);
            let d_spot = if is_spot_buy {
                reserved_cash
                    .checked_sub(old_spot_res)
                    .map_or(0, |v| v.max(0))
            } else {
                0
            };
            if is_spot_buy || is_spot_sell {
                (0, d_cash, d_base, d_spot, 0, 0, 0, 0, 0, 0)
            } else {
                let (_, old_frag_at_cur, old_raw_at_cur) = if old.order.mark_price_ticks
                    == order.mark_price_ticks
                    && old.order.index_price_ticks == order.index_price_ticks
                {
                    (old.d_lot, old.frag_loss_quanta, old.raw_loss_quanta)
                } else {
                    self.recompute_order_loss_at_mark(
                        old.order.instrument_id,
                        old.order.kind,
                        old.order.side,
                        old.remaining_lots,
                        old.order.limit_price_ticks,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        old.order.lot_size,
                        old.order.contract_num,
                        old.order.contract_den,
                        old.per_lot_fee_slack,
                        old.sell_fee_bound,
                        fee_model,
                    )?
                };
                if order.side == old.order.side {
                    let db = if order.side == Side::Buy {
                        order.qty_lots.saturating_sub(old.remaining_lots)
                    } else {
                        0
                    };
                    let ds = if order.side == Side::Sell {
                        order.qty_lots.saturating_sub(old.remaining_lots)
                    } else {
                        0
                    };
                    let df = cand_frag_loss
                        .checked_sub(old_frag_at_cur)
                        .map_or(0, |v| v.max(0));
                    let dr = cand_raw_loss
                        .max(0)
                        .checked_sub(old_raw_at_cur.max(0))
                        .map_or(0, |v| v.max(0));
                    let (dcb, dcs) = if self.config.fill_subset_semantics
                        == FillSubsetSemantics::AllOrdersFilled
                    {
                        let diff = cand_cash_move
                            .checked_sub(old.cash_net_quanta)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        match order.side {
                            Side::Buy => (
                                if order.qty_lots > old.remaining_lots {
                                    diff
                                } else {
                                    diff.min(0)
                                },
                                0,
                            ),
                            Side::Sell => (
                                0,
                                if order.qty_lots > old.remaining_lots {
                                    diff
                                } else {
                                    diff.min(0)
                                },
                            ),
                        }
                    } else {
                        (0, 0)
                    };
                    (0, d_cash, d_base, d_spot, db, ds, df, dr, dcb, dcs)
                } else {
                    let db = if order.side == Side::Buy {
                        order.qty_lots
                    } else {
                        0
                    };
                    let ds = if order.side == Side::Sell {
                        order.qty_lots
                    } else {
                        0
                    };
                    let (dcb, dcs) = match order.side {
                        Side::Buy => (cand_cash_move, 0),
                        Side::Sell => (0, cand_cash_move),
                    };
                    (
                        0,
                        d_cash,
                        d_base,
                        d_spot,
                        db,
                        ds,
                        cand_frag_loss,
                        cand_raw_loss.max(0),
                        dcb,
                        dcs,
                    )
                }
            }
        } else {
            let (db, ds, df, dr, dcb, dcs) = if is_spot_buy || is_spot_sell {
                (0, 0, 0, 0, 0, 0)
            } else {
                let (dcb, dcs) = match order.side {
                    Side::Buy => (cand_cash_move, 0),
                    Side::Sell => (0, cand_cash_move),
                };
                (
                    if order.side == Side::Buy {
                        order.qty_lots
                    } else {
                        0
                    },
                    if order.side == Side::Sell {
                        order.qty_lots
                    } else {
                        0
                    },
                    cand_frag_loss,
                    cand_raw_loss.max(0),
                    dcb,
                    dcs,
                )
            };
            (
                1,
                reserved_cash,
                reserved_base,
                if is_spot_buy { reserved_cash } else { 0 },
                db,
                ds,
                df,
                dr,
                dcb,
                dcs,
            )
        };

        // Checked arithmetic pre-flight for account & line totals (#17).
        {
            let acct = &self.accounts[acct_slot];
            let _ = acct
                .reserved_cash
                .checked_add(acct.pending_reserved_cash)
                .and_then(|v| v.checked_add(delta_reserved_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = acct
                .reserved_base
                .checked_add(acct.pending_reserved_base)
                .and_then(|v| v.checked_add(delta_reserved_base))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = acct
                .spot_res_cash
                .checked_add(acct.pending_spot_res_cash)
                .and_then(|v| v.checked_add(delta_spot_res_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        let line_slot = self.get_or_create_line_slot(
            acct_slot,
            ctx.account,
            order.instrument_id,
            order.kind,
            order.mark_price_ticks,
            order.index_price_ticks,
            order.lot_size,
            order.contract_num,
            order.contract_den,
        );
        {
            let l = &self.acct_lines[line_slot];
            let _ = l
                .resting_buys
                .checked_add(l.pending_buys)
                .and_then(|v| v.checked_add(delta_buys))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_sells
                .checked_add(l.pending_sells)
                .and_then(|v| v.checked_add(delta_sells))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_frag_loss
                .checked_add(l.pending_frag_loss)
                .and_then(|v| v.checked_add(delta_frag_loss))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_raw_loss_pos
                .checked_add(l.pending_raw_loss_pos)
                .and_then(|v| v.checked_add(delta_raw_loss_pos))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_cash_buy
                .checked_add(l.pending_cash_buy)
                .and_then(|v| v.checked_add(delta_cash_buy))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let _ = l
                .resting_cash_sell
                .checked_add(l.pending_cash_sell)
                .and_then(|v| v.checked_add(delta_cash_sell))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        let per_lot_frag_loss = if order.qty_lots > 0 {
            cand_frag_loss / i128::from(order.qty_lots)
        } else {
            0
        };
        let per_lot_reserved_cash =
            if is_spot_buy || self.config.fee_treatment == FeeTreatment::RestingFeesIncluded {
                if order.qty_lots > 0 {
                    reserved_cash / i128::from(order.qty_lots)
                } else {
                    0
                }
            } else {
                d_lot.max(0)
            };
        let fee_reserve_ceiling =
            if is_spot_buy || self.config.fee_treatment == FeeTreatment::RestingFeesIncluded {
                0
            } else {
                cand_fee_term
            };

        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);

        // Apply pending hold deltas and register in pending_holds (#5).
        {
            let acct = &mut self.accounts[acct_slot];
            acct.pending_reserved_cash += delta_reserved_cash;
            acct.pending_reserved_base += delta_reserved_base;
            acct.pending_spot_res_cash += delta_spot_res_cash;
            acct.pending_open_orders = acct.pending_open_orders.saturating_add(delta_open_orders);
        }
        {
            let l = &mut self.acct_lines[line_slot];
            l.pending_buys += delta_buys;
            l.pending_sells += delta_sells;
            l.pending_frag_loss += delta_frag_loss;
            l.pending_raw_loss_pos += delta_raw_loss_pos;
            l.pending_cash_buy += delta_cash_buy;
            l.pending_cash_sell += delta_cash_sell;
            l.pending_base += delta_reserved_base;
            l.pending_order_count = l.pending_order_count.saturating_add(1);
            l.kind = order.kind;
            l.mark_price_ticks = order.mark_price_ticks;
            l.index_price_ticks = order.index_price_ticks;
            l.lot_size = order.lot_size;
            l.contract_num = order.contract_num;
            l.contract_den = order.contract_den;
            l.last_mark_seq = cand_mark_seq;
        }
        if let Some((tot, l_req)) = precomputed_line_req {
            self.acct_lines[line_slot].cached_req = l_req;
            self.acct_lines[line_slot].cached_req_valid = true;
            self.accounts[acct_slot].cached_total_req = tot;
            self.accounts[acct_slot].cached_total_valid = true;
        } else {
            self.update_line_cached_req(acct_slot, line_slot);
        }

        let scope_chain = ctx.scope_chain();
        let extra_not = if replaces_order.is_none() {
            order_notional
        } else {
            old_order_opt.map_or(0, |o| order_notional.saturating_sub(o.remaining_notional))
        };
        let (scope_delta_buys, scope_delta_sells) = if replaces_order.is_none() {
            match order.side {
                Side::Buy => (order.qty_lots, 0),
                Side::Sell => (0, order.qty_lots),
            }
        } else {
            (delta_buys, delta_sells)
        };
        let old_phead = self.accounts[acct_slot].head_pending;
        let old_rhead = old_slot_opt.and_then(|s| self.live_orders[s].pending_resize_head);
        let pending = PendingHold {
            token,
            account: ctx.account,
            instrument: order.instrument_id,
            kind: order.kind,
            side: order.side,
            qty_lots: order.qty_lots,
            limit_price_ticks: order.limit_price_ticks,
            mark_price_ticks: order.mark_price_ticks,
            index_price_ticks: order.index_price_ticks,
            lot_size: order.lot_size,
            contract_num: order.contract_num,
            contract_den: order.contract_den,
            tick_size: order.tick_size,
            order_notional,
            scope_chain,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            d_lot,
            per_lot_fee_slack,
            sell_fee_bound,
            res_excluded,
            res_quanta: cand_res,
            replaces_order,
            delta_open_orders,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
            mark_seq: cand_mark_seq,
            applied_scope_notional: extra_not,
            active: true,
            prev_in_acct: None,
            next_in_acct: old_phead,
            prev_resize_for_live: None,
            next_resize_for_live: old_rhead,
            linked_live_slot: old_slot_opt,
        };
        let pslot = self.alloc_pending_slot(pending);
        if let Some(prev_ph) = old_phead {
            self.pending_holds[prev_ph].prev_in_acct = Some(pslot);
        }
        self.accounts[acct_slot].head_pending = Some(pslot);
        if let Some(old_slot) = old_slot_opt {
            if let Some(prev_r) = old_rhead {
                self.pending_holds[prev_r].prev_resize_for_live = Some(pslot);
            }
            self.live_orders[old_slot].pending_resize_head = Some(pslot);
        }
        self.pending_scope_ledger.add_pending(
            &scope_chain,
            order.instrument_id,
            order.side,
            delta_open_orders,
            scope_delta_buys,
            scope_delta_sells,
            extra_not,
        );
        self.pending_token_map.insert(token, pslot);
        self.active_pending_count += 1;

        Ok(AdmissionHold {
            token,
            account: ctx.account,
            instrument: order.instrument_id,
            scope_chain,
            order: *order,
            reserved_cash,
            reserved_base,
            frag_loss_quanta: cand_frag_loss,
            raw_loss_quanta: cand_raw_loss,
            res_excluded,
            per_lot_reserved_cash,
            d_lot,
            per_lot_frag_loss,
            per_lot_fee_slack,
            sell_fee_bound,
            fee_reserve_ceiling,
            order_notional,
            mark_seq: cand_mark_seq,
            is_resize: replaces_order.is_some(),
            replaces_order,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_additive_candidate_req(
        &mut self,
        acct_slot: usize,
        cand: &NewOrderInput,
        cand_mark_seq: u64,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        old_order_opt: Option<&LiveOrder>,
        fee_model: &dyn FeeModel,
    ) -> Result<(i128, i128), RejectReason> {
        let account = self.accounts[acct_slot].account;
        let line_slot_opt = self.get_line_slot(account, cand.instrument_id);

        let (
            q_lots,
            old_line_req,
            mut buys,
            mut sells,
            mut frag_loss,
            mut raw_loss_pos,
            mut cash_buy,
            mut cash_sell,
        ) = if let Some(ls) = line_slot_opt {
            let line = self.acct_lines[ls];
            if line.mark_price_ticks != cand.mark_price_ticks
                || line.index_price_ticks != cand.index_price_ticks
                || line.last_mark_seq != cand_mark_seq
            {
                self.refresh_line_orders_for_mark(
                    acct_slot,
                    ls,
                    cand.mark_price_ticks,
                    cand.index_price_ticks,
                    cand_mark_seq,
                    fee_model,
                )?;
                self.update_line_cached_req(acct_slot, ls);
            }
            let l = self.acct_lines[ls];
            let l_req = if l.cached_req_valid {
                l.cached_req
            } else {
                let r = self.compute_stored_line_req(&l)?;
                self.acct_lines[ls].cached_req = r;
                self.acct_lines[ls].cached_req_valid = true;
                r
            };
            (
                l.pos_lots,
                l_req,
                l.resting_buys
                    .checked_add(l.pending_buys)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                l.resting_sells
                    .checked_add(l.pending_sells)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                l.resting_frag_loss
                    .checked_add(l.pending_frag_loss)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                l.resting_raw_loss_pos
                    .checked_add(l.pending_raw_loss_pos)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                l.resting_cash_buy
                    .checked_add(l.pending_cash_buy)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
                l.resting_cash_sell
                    .checked_add(l.pending_cash_sell)
                    .ok_or(RejectReason::ArithmeticOverflow)?,
            )
        } else {
            (0, 0, 0, 0, 0, 0, 0, 0)
        };

        // Refresh total_before in case refresh_line_orders_for_mark updated cached_total_req.
        let total_before = self.ensure_account_total_valid(acct_slot)?;

        if let Some(old) = old_order_opt {
            if old.order.instrument_id == cand.instrument_id
                && old.order.kind != InstrumentKind::Spot
            {
                // `old` was refreshed above if line existed, so read current live_orders entry.
                let cur_old = self
                    .find_slot(old.order_id)
                    .map_or(*old, |s| self.live_orders[s]);
                match cur_old.order.side {
                    Side::Buy => buys = buys.saturating_sub(cur_old.remaining_lots),
                    Side::Sell => sells = sells.saturating_sub(cur_old.remaining_lots),
                }
                frag_loss = frag_loss
                    .checked_sub(cur_old.frag_loss_quanta)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                raw_loss_pos = raw_loss_pos
                    .checked_sub(cur_old.raw_loss_quanta.max(0))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                match cur_old.order.side {
                    Side::Buy => {
                        cash_buy = cash_buy
                            .checked_sub(cur_old.cash_net_quanta)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                    }
                    Side::Sell => {
                        cash_sell = cash_sell
                            .checked_sub(cur_old.cash_net_quanta)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                    }
                }
            }
        }

        match cand.side {
            Side::Buy => {
                buys = buys
                    .checked_add(cand.qty_lots)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
            Side::Sell => {
                sells = sells
                    .checked_add(cand.qty_lots)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
        }
        frag_loss = frag_loss
            .checked_add(cand_frag_loss)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        raw_loss_pos = raw_loss_pos
            .checked_add(cand_raw_loss.max(0))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        if self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled {
            let cm = order_cash_signed_cq(
                self.config.cash_quantum,
                cand.side,
                cand.qty_lots,
                cand.limit_price_ticks,
                cand.lot_size,
                cand.contract_num,
                cand.contract_den,
            )?;
            match cand.side {
                Side::Buy => {
                    cash_buy = cash_buy
                        .checked_add(cm)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
                Side::Sell => {
                    cash_sell = cash_sell
                        .checked_add(cm)
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                }
            }
        }

        let new_line_req = self.compute_line_req_from_parts(
            cand.kind,
            q_lots,
            cand.mark_price_ticks,
            cand.lot_size,
            cand.contract_num,
            cand.contract_den,
            buys,
            sells,
            frag_loss,
            raw_loss_pos,
            cash_buy,
            cash_sell,
            Some(cand.side),
        )?;

        let total_after = total_before
            .checked_sub(old_line_req)
            .and_then(|v| v.checked_add(new_line_req))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        Ok((total_after, new_line_req))
    }

    fn settle_pending_hold(&mut self, token: u64, is_rollback: bool) -> Option<PendingHold> {
        let pslot = self.pending_token_map.remove(token)?;
        let ph = self.pending_holds[pslot];
        if !ph.active {
            return None;
        }
        let (scope_buys, scope_sells) = ph.scope_delta_lots();
        self.pending_scope_ledger.sub_pending(
            &ph.scope_chain,
            ph.instrument,
            ph.side,
            ph.delta_open_orders,
            scope_buys,
            scope_sells,
            ph.applied_scope_notional,
        );
        if let Some(live_slot) = ph.linked_live_slot {
            if let Some(prev_r) = ph.prev_resize_for_live {
                self.pending_holds[prev_r].next_resize_for_live = ph.next_resize_for_live;
            } else {
                self.live_orders[live_slot].pending_resize_head = ph.next_resize_for_live;
            }
            if let Some(next_r) = ph.next_resize_for_live {
                self.pending_holds[next_r].prev_resize_for_live = ph.prev_resize_for_live;
            }
        }
        {
            let p = &mut self.pending_holds[pslot];
            p.active = false;
            p.prev_in_acct = None;
            p.next_in_acct = None;
            p.applied_scope_notional = 0;
            p.prev_resize_for_live = None;
            p.next_resize_for_live = None;
            p.linked_live_slot = None;
        }

        if let Some(acct_slot) = self.get_account_slot(ph.account) {
            if let Some(prev_s) = ph.prev_in_acct {
                self.pending_holds[prev_s].next_in_acct = ph.next_in_acct;
            } else {
                self.accounts[acct_slot].head_pending = ph.next_in_acct;
            }
            if let Some(next_s) = ph.next_in_acct {
                self.pending_holds[next_s].prev_in_acct = ph.prev_in_acct;
            }

            {
                let acct = &mut self.accounts[acct_slot];
                acct.pending_reserved_cash -= ph.delta_reserved_cash;
                acct.pending_reserved_base -= ph.delta_reserved_base;
                acct.pending_spot_res_cash -= ph.delta_spot_res_cash;
                acct.pending_open_orders = acct
                    .pending_open_orders
                    .saturating_sub(ph.delta_open_orders);
            }

            if let Some(line_slot) = self.get_line_slot(ph.account, ph.instrument) {
                {
                    let l = &mut self.acct_lines[line_slot];
                    l.pending_buys -= ph.delta_buys;
                    l.pending_sells -= ph.delta_sells;
                    l.pending_frag_loss -= ph.delta_frag_loss;
                    l.pending_raw_loss_pos -= ph.delta_raw_loss_pos;
                    l.pending_cash_buy -= ph.delta_cash_buy;
                    l.pending_cash_sell -= ph.delta_cash_sell;
                    l.pending_base -= ph.delta_reserved_base;
                    l.pending_order_count = l.pending_order_count.saturating_sub(1);
                }
                if is_rollback {
                    self.update_line_cached_req(acct_slot, line_slot);
                    self.maybe_free_line(acct_slot, line_slot);
                }
            }
        }

        self.free_pending_slots.push(pslot);
        self.active_pending_count = self.active_pending_count.saturating_sub(1);
        Some(ph)
    }

    fn apply_live_order_to_line(
        &mut self,
        acct_slot: usize,
        account: AccountId,
        ord: &LiveOrder,
        add: bool,
        update_cache: bool,
        allow_free: bool,
    ) {
        let line_slot = if add {
            self.get_or_create_line_slot(
                acct_slot,
                account,
                ord.order.instrument_id,
                ord.order.kind,
                ord.order.mark_price_ticks,
                ord.order.index_price_ticks,
                ord.order.lot_size,
                ord.order.contract_num,
                ord.order.contract_den,
            )
        } else if let Some(ls) = self.get_line_slot(account, ord.order.instrument_id) {
            ls
        } else {
            return;
        };

        let is_non_spot = ord.order.kind != InstrumentKind::Spot;
        {
            let l = &mut self.acct_lines[line_slot];
            if add {
                l.live_order_count = l.live_order_count.saturating_add(1);
                l.committed_base += ord.reserved_base;
                if is_non_spot {
                    match ord.order.side {
                        Side::Buy => {
                            l.resting_buys += ord.remaining_lots;
                            l.resting_cash_buy += ord.cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells += ord.remaining_lots;
                            l.resting_cash_sell += ord.cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss += ord.frag_loss_quanta;
                    l.resting_raw_loss_pos += ord.raw_loss_quanta.max(0);
                }
                l.kind = ord.order.kind;
                l.mark_price_ticks = ord.order.mark_price_ticks;
                l.index_price_ticks = ord.order.index_price_ticks;
                l.lot_size = ord.order.lot_size;
                l.contract_num = ord.order.contract_num;
                l.contract_den = ord.order.contract_den;
                l.last_mark_seq = ord.mark_seq;
            } else {
                l.live_order_count = l.live_order_count.saturating_sub(1);
                l.committed_base = l.committed_base.saturating_sub(ord.reserved_base);
                if is_non_spot {
                    match ord.order.side {
                        Side::Buy => {
                            l.resting_buys = l.resting_buys.saturating_sub(ord.remaining_lots);
                            l.resting_cash_buy -= ord.cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells = l.resting_sells.saturating_sub(ord.remaining_lots);
                            l.resting_cash_sell -= ord.cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss -= ord.frag_loss_quanta;
                    l.resting_raw_loss_pos -= ord.raw_loss_quanta.max(0);
                }
            }
        }
        if update_cache {
            self.update_line_cached_req(acct_slot, line_slot);
        }
        if !add && allow_free {
            self.maybe_free_line(acct_slot, line_slot);
        }
    }
}

impl AdmissionEngine for AdmissionGate {
    fn reserve(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason> {
        self.evaluate_and_build_hold(
            ctx,
            order,
            account_exposure,
            Some(scope_exposure),
            fee_model,
            oracle,
            quote,
            now,
            false,
            None,
        )
    }

    fn resize(
        &mut self,
        ctx: &RiskContext,
        order_id: OrderId,
        old: &OrderShape,
        new_shape: &OrderShape,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
    ) -> Result<AdmissionHold, RejectReason> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RejectReason::InvalidState);
        };
        let live = self.live_orders[slot];
        if !live.active
            || live.has_pending_resize()
            || ctx.account != live.account
            || ctx.instrument != live.order.instrument_id
            || old.side != live.order.side
            || old.qty_lots != live.remaining_lots
            || old.limit_price_ticks != live.order.limit_price_ticks
            || new_shape.qty_lots == 0
        {
            return Err(RejectReason::InvalidState);
        }
        let prev = live.order;
        let positions = account_exposure
            .open_positions(ctx.account)
            .map_err(|_| RejectReason::InvalidState)?;
        let pos_for_inst = positions
            .iter()
            .find(|p| p.instrument_id == prev.instrument_id);
        let (cur_mark, cur_index) = if let Some(q) = quote {
            (q.mark_ticks.unwrap_or(q.index_ticks), q.index_ticks)
        } else if let Some(pos) = pos_for_inst.filter(|p| {
            p.mark_price_ticks != prev.mark_price_ticks
                || p.index_price_ticks != prev.index_price_ticks
        }) {
            (pos.mark_price_ticks, pos.index_price_ticks)
        } else if let Some(me) = self.get_mark(prev.instrument_id) {
            (me.mark_price_ticks, me.index_price_ticks)
        } else if let Some(pos) = pos_for_inst {
            (pos.mark_price_ticks, pos.index_price_ticks)
        } else {
            (prev.mark_price_ticks, prev.index_price_ticks)
        };

        let next_order = NewOrderInput {
            side: new_shape.side,
            qty_lots: new_shape.qty_lots,
            limit_price_ticks: new_shape.limit_price_ticks,
            mark_price_ticks: cur_mark,
            index_price_ticks: cur_index,
            ..prev
        };
        let hold = self.evaluate_and_build_hold(
            ctx,
            &next_order,
            account_exposure,
            Some(scope_exposure),
            fee_model,
            oracle,
            quote,
            now,
            false,
            Some(order_id),
        )?;
        self.scope_orders.record_message(&ctx.scope_chain());
        Ok(hold)
    }

    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId) {
        let same_mark_unchanged = hold.replaces_order.is_none()
            && self.find_slot(order_id).is_none()
            && self
                .get_line_slot(hold.account, hold.instrument)
                .is_some_and(|ls| {
                    let l = &self.acct_lines[ls];
                    l.last_mark_seq == hold.mark_seq && l.cached_req_valid
                });
        let _ = self.settle_pending_hold(hold.token, !same_mark_unchanged);

        let is_spot_buy = hold.res_excluded
            && hold.order.kind == InstrumentKind::Spot
            && hold.order.side == Side::Buy;
        let cash_net_quanta = if hold.order.kind != InstrumentKind::Spot {
            order_cash_signed_cq(
                self.config.cash_quantum,
                hold.order.side,
                hold.order.qty_lots,
                hold.order.limit_price_ticks,
                hold.order.lot_size,
                hold.order.contract_num,
                hold.order.contract_den,
            )
            .unwrap_or(0)
        } else {
            0
        };

        if let Some(old_id) = hold.replaces_order {
            if old_id == order_id {
                if let Some(slot) = self.find_slot(old_id) {
                    let prev_ord = self.live_orders[slot];
                    if prev_ord.active {
                        let acct_slot = self.get_or_create_account_slot(hold.account);
                        self.apply_live_order_to_line(
                            acct_slot,
                            hold.account,
                            &prev_ord,
                            false,
                            false,
                            false,
                        );

                        let prev_spot = if prev_ord.res_excluded
                            && prev_ord.order.kind == InstrumentKind::Spot
                            && prev_ord.order.side == Side::Buy
                        {
                            prev_ord.reserved_cash
                        } else {
                            0
                        };
                        let new_spot = if is_spot_buy { hold.reserved_cash } else { 0 };
                        {
                            let acct = &mut self.accounts[acct_slot];
                            acct.reserved_cash =
                                acct.reserved_cash - prev_ord.reserved_cash + hold.reserved_cash;
                            acct.reserved_base =
                                acct.reserved_base - prev_ord.reserved_base + hold.reserved_base;
                            acct.spot_res_cash = acct.spot_res_cash - prev_spot + new_spot;
                        }

                        let new_ord = LiveOrder {
                            order_id,
                            account: hold.account,
                            scope_chain: hold.scope_chain,
                            order: hold.order,
                            remaining_lots: hold.order.qty_lots,
                            initial_qty_lots: hold.order.qty_lots,
                            reserved_cash: hold.reserved_cash,
                            reserved_base: hold.reserved_base,
                            per_lot_reserved_cash: hold.per_lot_reserved_cash,
                            d_lot: hold.d_lot,
                            per_lot_frag_loss: hold.per_lot_frag_loss,
                            per_lot_fee_slack: hold.per_lot_fee_slack,
                            sell_fee_bound: hold.sell_fee_bound,
                            initial_fee_reserve: hold.fee_reserve_ceiling,
                            initial_order_notional: hold.order_notional,
                            remaining_notional: hold.order_notional,
                            frag_loss_quanta: hold.frag_loss_quanta,
                            raw_loss_quanta: hold.raw_loss_quanta,
                            cash_net_quanta,
                            res_excluded: hold.res_excluded,
                            booked_cash_and_fees: 0,
                            initial_reserved_total: hold.reserved_cash,
                            mark_seq: hold.mark_seq,
                            pending_cancel: false,
                            pending_resize_head: None,
                            active: true,
                            prev_in_acct: prev_ord.prev_in_acct,
                            next_in_acct: prev_ord.next_in_acct,
                        };
                        self.live_orders[slot] = new_ord;
                        self.apply_live_order_to_line(
                            acct_slot,
                            hold.account,
                            &new_ord,
                            true,
                            true,
                            false,
                        );
                        self.scope_orders.record_replace_order(
                            &hold.scope_chain,
                            hold.instrument,
                            prev_ord.order.side,
                            prev_ord.remaining_lots,
                            prev_ord.remaining_notional,
                            hold.order.side,
                            hold.order.qty_lots,
                            hold.order_notional,
                        );
                        core::mem::forget(hold);
                        return;
                    }
                }
            } else {
                // Resize committing under a different OrderId: cleanly release the old order first.
                self.release(old_id);
            }
        }

        // Duplicate OrderId check (#12): cleanly release any existing live order with `order_id`.
        if self.find_slot(order_id).is_some() {
            self.release(order_id);
        }

        let acct_slot = self.get_or_create_account_slot(hold.account);
        let old_head = self.accounts[acct_slot].head_order;
        let entry = LiveOrder {
            order_id,
            account: hold.account,
            scope_chain: hold.scope_chain,
            order: hold.order,
            remaining_lots: hold.order.qty_lots,
            initial_qty_lots: hold.order.qty_lots,
            reserved_cash: hold.reserved_cash,
            reserved_base: hold.reserved_base,
            per_lot_reserved_cash: hold.per_lot_reserved_cash,
            d_lot: hold.d_lot,
            per_lot_frag_loss: hold.per_lot_frag_loss,
            per_lot_fee_slack: hold.per_lot_fee_slack,
            sell_fee_bound: hold.sell_fee_bound,
            initial_fee_reserve: hold.fee_reserve_ceiling,
            initial_order_notional: hold.order_notional,
            remaining_notional: hold.order_notional,
            frag_loss_quanta: hold.frag_loss_quanta,
            raw_loss_quanta: hold.raw_loss_quanta,
            cash_net_quanta,
            res_excluded: hold.res_excluded,
            booked_cash_and_fees: 0,
            initial_reserved_total: hold.reserved_cash,
            mark_seq: hold.mark_seq,
            pending_cancel: false,
            pending_resize_head: None,
            active: true,
            prev_in_acct: None,
            next_in_acct: old_head,
        };
        let slot = self.alloc_order_slot(entry);
        if let Some(prev_head) = old_head {
            self.live_orders[prev_head].prev_in_acct = Some(slot);
        }
        {
            let acct = &mut self.accounts[acct_slot];
            acct.reserved_cash += hold.reserved_cash;
            acct.reserved_base += hold.reserved_base;
            if is_spot_buy {
                acct.spot_res_cash += hold.reserved_cash;
            }
            acct.head_order = Some(slot);
        }
        self.apply_live_order_to_line(
            acct_slot,
            hold.account,
            &entry,
            true,
            !same_mark_unchanged,
            false,
        );
        self.scope_orders.record_commit_order(
            &hold.scope_chain,
            hold.instrument,
            hold.order.side,
            hold.order.qty_lots,
            hold.order_notional,
        );
        self.order_map.insert(order_id.0, slot);
        core::mem::forget(hold);
    }

    fn rollback(&mut self, hold: AdmissionHold) {
        let _ = self.settle_pending_hold(hold.token, true);
        core::mem::forget(hold);
    }

    fn on_fill(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
    ) {
        let Some(slot) = self.find_slot(order_id) else {
            return;
        };
        let prev_ord = self.live_orders[slot];
        if !prev_ord.active {
            return;
        }
        let filled = filled_lots.min(prev_ord.remaining_lots);
        if filled == 0 {
            self.live_orders[slot].booked_cash_and_fees = prev_ord
                .booked_cash_and_fees
                .saturating_add(fill_cash_quanta)
                .saturating_add(fee_quanta);
            self.scope_orders.record_fill_order(
                &prev_ord.scope_chain,
                prev_ord.order.instrument_id,
                prev_ord.order.side,
                0,
                0,
            );
            return;
        }

        let new_remaining = prev_ord.remaining_lots - filled;
        let new_remaining_notional = scale_order_notional(
            prev_ord.initial_order_notional,
            new_remaining,
            prev_ord.initial_qty_lots,
        );
        let filled_notional = prev_ord
            .remaining_notional
            .saturating_sub(new_remaining_notional);

        let is_spot_buy = prev_ord.res_excluded
            && prev_ord.order.kind == InstrumentKind::Spot
            && prev_ord.order.side == Side::Buy;
        let is_spot_sell =
            prev_ord.order.kind == InstrumentKind::Spot && prev_ord.order.side == Side::Sell;

        let new_reserved_base = if is_spot_sell {
            u128::from(new_remaining).saturating_mul(prev_ord.order.lot_size)
        } else {
            0
        };

        let (new_reserved_cash, new_frag_loss, new_raw_loss, new_cash_net) = if new_remaining == 0 {
            (0, 0, 0, 0)
        } else if is_spot_buy {
            let r = i128::from(new_remaining).saturating_mul(prev_ord.per_lot_reserved_cash);
            (r, 0, 0, 0)
        } else if is_spot_sell {
            (0, 0, 0, 0)
        } else {
            let raw = i128::from(new_remaining).saturating_mul(prev_ord.d_lot);
            let (res, frag) = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => (
                    i128::from(new_remaining).saturating_mul(prev_ord.per_lot_reserved_cash),
                    i128::from(new_remaining).saturating_mul(prev_ord.per_lot_frag_loss),
                ),
                FeeTreatment::Adr0014 => {
                    let loss_pos = raw.max(0);
                    let fee_res = ceil_scale_i128(
                        prev_ord.initial_fee_reserve,
                        new_remaining,
                        prev_ord.initial_qty_lots,
                    )
                    .unwrap_or(prev_ord.initial_fee_reserve);
                    (loss_pos.saturating_add(fee_res), loss_pos)
                }
            };
            let cash_net = order_cash_signed_cq(
                self.config.cash_quantum,
                prev_ord.order.side,
                new_remaining,
                prev_ord.order.limit_price_ticks,
                prev_ord.order.lot_size,
                prev_ord.order.contract_num,
                prev_ord.order.contract_den,
            )
            .unwrap_or(0);
            (res, frag, raw, cash_net)
        };

        if let Some(acct_slot) = self.get_account_slot(prev_ord.account) {
            self.apply_live_order_to_line(
                acct_slot,
                prev_ord.account,
                &prev_ord,
                false,
                false,
                false,
            );
            {
                let acct = &mut self.accounts[acct_slot];
                acct.reserved_cash =
                    acct.reserved_cash - prev_ord.reserved_cash + new_reserved_cash;
                acct.reserved_base =
                    acct.reserved_base - prev_ord.reserved_base + new_reserved_base;
                if is_spot_buy {
                    acct.spot_res_cash =
                        acct.spot_res_cash - prev_ord.reserved_cash + new_reserved_cash;
                }
            }
            let ord = &mut self.live_orders[slot];
            ord.remaining_lots = new_remaining;
            ord.order.qty_lots = new_remaining;
            ord.remaining_notional = new_remaining_notional;
            ord.booked_cash_and_fees = prev_ord
                .booked_cash_and_fees
                .saturating_add(fill_cash_quanta)
                .saturating_add(fee_quanta);
            ord.reserved_cash = new_reserved_cash;
            ord.reserved_base = new_reserved_base;
            ord.frag_loss_quanta = new_frag_loss;
            ord.raw_loss_quanta = new_raw_loss;
            ord.cash_net_quanta = new_cash_net;
            let updated_ord = *ord;
            self.apply_live_order_to_line(
                acct_slot,
                updated_ord.account,
                &updated_ord,
                true,
                true,
                false,
            );
            let mut rcursor = self.live_orders[slot].pending_resize_head;
            while let Some(pslot) = rcursor {
                let ph = self.pending_holds[pslot];
                rcursor = ph.next_resize_for_live;
                if !ph.active {
                    continue;
                }
                let new_extra = ph.order_notional.saturating_sub(new_remaining_notional);
                let old_applied = ph.applied_scope_notional;
                if new_extra > old_applied {
                    self.pending_scope_ledger.add_notional(
                        &ph.scope_chain,
                        ph.side,
                        new_extra - old_applied,
                    );
                } else if new_extra < old_applied {
                    self.pending_scope_ledger.sub_notional(
                        &ph.scope_chain,
                        ph.side,
                        old_applied - new_extra,
                    );
                }
                self.pending_holds[pslot].applied_scope_notional = new_extra;
            }
        }

        self.scope_orders.record_fill_order(
            &prev_ord.scope_chain,
            prev_ord.order.instrument_id,
            prev_ord.order.side,
            filled,
            filled_notional,
        );
    }

    fn release(&mut self, order_id: OrderId) {
        let Some(slot) = self.find_slot(order_id) else {
            return;
        };
        let prev_ord = self.live_orders[slot];
        if !prev_ord.active {
            return;
        }
        let mut rcursor = prev_ord.pending_resize_head;
        while let Some(pslot) = rcursor {
            let ph = self.pending_holds[pslot];
            rcursor = ph.next_resize_for_live;
            if ph.active && ph.applied_scope_notional > 0 {
                self.pending_scope_ledger.sub_notional(
                    &ph.scope_chain,
                    ph.side,
                    ph.applied_scope_notional,
                );
            }
            let p = &mut self.pending_holds[pslot];
            p.applied_scope_notional = 0;
            p.prev_resize_for_live = None;
            p.next_resize_for_live = None;
            p.linked_live_slot = None;
        }
        {
            let ord = &mut self.live_orders[slot];
            ord.active = false;
            ord.pending_resize_head = None;
            ord.reserved_cash = 0;
            ord.reserved_base = 0;
            ord.frag_loss_quanta = 0;
            ord.raw_loss_quanta = 0;
            ord.cash_net_quanta = 0;
            ord.prev_in_acct = None;
            ord.next_in_acct = None;
        }

        if let Some(prev_s) = prev_ord.prev_in_acct {
            self.live_orders[prev_s].next_in_acct = prev_ord.next_in_acct;
        } else if let Some(acct_slot) = self.get_account_slot(prev_ord.account) {
            self.accounts[acct_slot].head_order = prev_ord.next_in_acct;
        }
        if let Some(next_s) = prev_ord.next_in_acct {
            self.live_orders[next_s].prev_in_acct = prev_ord.prev_in_acct;
        }

        if let Some(acct_slot) = self.get_account_slot(prev_ord.account) {
            self.apply_live_order_to_line(
                acct_slot,
                prev_ord.account,
                &prev_ord,
                false,
                true,
                true,
            );
            let acct = &mut self.accounts[acct_slot];
            acct.reserved_cash -= prev_ord.reserved_cash;
            acct.reserved_base -= prev_ord.reserved_base;
            if prev_ord.res_excluded
                && prev_ord.order.kind == InstrumentKind::Spot
                && prev_ord.order.side == Side::Buy
            {
                acct.spot_res_cash -= prev_ord.reserved_cash;
            }
        }

        self.scope_orders.record_release_order(
            &prev_ord.scope_chain,
            prev_ord.order.instrument_id,
            prev_ord.order.side,
            prev_ord.remaining_lots,
            prev_ord.remaining_notional,
        );
        self.order_map.remove(order_id.0);
        self.free_slots.push(slot);
    }

    fn closes_position(
        &self,
        account: AccountId,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
    ) -> Result<bool, RiskError> {
        let pos = account_exposure.position_lots(account, order.instrument_id)?;
        let q = i128::from(order.qty_lots);
        let signed_q = match order.side {
            Side::Buy => q,
            Side::Sell => -q,
        };
        Ok(i128::from(pos) + signed_q == 0 && pos != 0)
    }

    fn reconcile_scope_orders(&self, host_counts: &[(ScopeKey, u32)]) -> Result<(), RiskError> {
        self.scope_orders.reconcile_scope_orders(host_counts)
    }

    fn evaluate_privileged(
        &mut self,
        cap: &PrivilegedCap,
        _origin: PrivilegedOrigin,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        fee_model: &dyn FeeModel,
    ) -> Result<AdmissionHold, RejectReason> {
        if cap.gate_id != self.gate_id {
            return Err(RejectReason::InvalidState);
        }
        self.evaluate_and_build_hold(
            ctx,
            order,
            account_exposure,
            None,
            fee_model,
            None,
            None,
            TimestampNs(0),
            true,
            None,
        )
    }
}
