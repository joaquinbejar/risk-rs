//! `AdmissionGate` struct, registration, mark updates, and `AdmissionEngine` implementation.

use std::sync::atomic::Ordering;

use super::config::{
    AccountAdmissionState, AcctLineState, AdmissionGateConfig, DEFAULT_RULE_CACHE_BODY_CAP,
    DEFAULT_RULE_CACHE_SETS, InstWatchState, LiveOrder, MarkEntry, PendingHold, RULE_CACHE_WAYS,
    RuleCacheTag, ceil_scale_i128, order_cash_signed_cq, scale_order_notional,
};
use super::engine::AdmissionEngine;
use super::funding::FundingBook;
use super::isolated::IsolatedBook;
use super::leverage::LeverageBook;
use super::liquidation::LiquidationScratch;
use super::open_interest::OpenInterestBook;
use super::pending_ledger::PendingScopeLedger;
use super::pools::{DEFAULT_POOL_IDX, PoolRegistry};
use super::slot_table::{DENSE_LIMIT, NEXT_GATE_ID, SlotHashTable};
use super::tokens::{AdmissionHold, PrivilegedCap};
use crate::gate::HierarchicalGate;
use crate::incremental::{
    LinearTierTable, compute_order_risk_terms, per_lot_mark_delta_and_principal,
};
use crate::limits::{CompiledScopeRule, ScopeOrderLedger};
use crate::traits::{
    AccountExposureView, FeeModel, MarginOracle, PriceSource, RestingOrderExposure,
    ScopeExposureView,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, NewOrderInput,
    OrderId, OrderShape, PoolId, PrivilegedOrigin, ReferenceQuote, RejectReason, RiskContext,
    RiskError, ScopeKey, SellFeeBound, Side, TimestampNs,
};

/// Production transactional admission gate enforcing **I3**, **I4**, **I6**, **I7**, and **I10**.
///
/// # Zero-Allocation Hot Path (**I10**)
///
/// After construction (optionally sized via [`AdmissionGateConfig::with_capacities`] or
/// [`AdmissionGate::reserve_order_capacity`]) and pre-registering accounts, instruments, and
/// scope chains via [`AdmissionGate::pre_register`], [`AdmissionGate::pre_register_account_line`],
/// and [`AdmissionGate::pre_register_instruments`], hot-path `reserve`, `resize`, `commit`,
/// `try_commit`, `rollback`, `on_fill`, and `release` perform zero heap allocations while active
/// orders/holds remain within pre-sized capacities.
///
/// Cloning an [`AdmissionGate`] preserves all committed orders, positions, marks, and limits,
/// assigns a fresh monotonic `gate_id` **without** privileged access (use
/// [`AdmissionGate::clone_with_cap`] to obtain a matching [`PrivilegedCap`]), and clears any
/// cloned in-flight pending holds so holds from the original gate can never settle or collide on
/// the clone.
#[derive(Debug)]
pub struct AdmissionGate {
    pub(super) gate_id: u64,
    pub(super) config: AdmissionGateConfig,
    pub(super) pools: PoolRegistry,
    pub(super) hierarchy: HierarchicalGate,
    pub(super) scope_orders: ScopeOrderLedger,
    pub(super) pending_scope_ledger: PendingScopeLedger,
    pub(super) accounts: Vec<AccountAdmissionState>,
    /// `(account, pool index)` to its slot in `accounts`.
    pub(super) account_map: SlotHashTable<(u64, u64)>,
    pub(super) last_acct: Option<(AccountId, usize, usize)>,
    pub(super) live_orders: Vec<LiveOrder>,
    pub(super) free_slots: Vec<usize>,
    pub(super) dense_order_slots: Vec<Option<usize>>,
    pub(super) order_map: SlotHashTable<u64>,
    pub(super) pending_holds: Vec<PendingHold>,
    pub(super) free_pending_slots: Vec<usize>,
    pub(super) active_pending_count: usize,
    pub(super) unflushed_pending_slot: Option<usize>,
    pub(super) acct_lines: Vec<AcctLineState>,
    pub(super) free_line_slots: Vec<usize>,
    pub(super) line_map: SlotHashTable<(u64, u64)>,
    pub(super) dense_marks: Vec<MarkEntry>,
    pub(super) sparse_marks: Vec<MarkEntry>,
    pub(super) sparse_mark_map: SlotHashTable<u64>,
    pub(super) next_mark_seq: u64,
    pub(super) resting_scratch: Vec<RestingOrderExposure>,
    pub(super) rule_cache_tags: Vec<RuleCacheTag>,
    pub(super) rule_cache_lru: Vec<u8>,
    pub(super) rule_cache_mask: usize,
    pub(super) rule_cache_bodies: Vec<CompiledScopeRule>,
    pub(super) rule_cache_bodies_len: usize,
    pub(super) rule_cache_free_bodies: Vec<u32>,
    pub(super) rule_cache_generation: u64,
    pub(super) rule_cache_body_epoch: u64,
    pub(super) leverages: LeverageBook,
    pub(super) open_interest: OpenInterestBook,
    pub(super) isolated: IsolatedBook,
    pub(super) liquidation: LiquidationScratch,
    pub(super) funding: FundingBook,
}

/// Plain [`Clone::clone`] assigns a fresh `gate_id` and yields a gate **without** privileged
/// access (neither the original [`PrivilegedCap`] nor any newly minted token works on the clone).
/// Use [`AdmissionGate::clone_with_cap`] when transferring privileged authority to a standby clone.
///
/// Preserves pre-sized rule cache table length and compiled body pool capacities (cold entries,
/// `rule_cache_bodies_len == 0`) so standby failover avoids cache thrashing and heap reallocations.
impl Clone for AdmissionGate {
    fn clone(&self) -> Self {
        let gate_id = NEXT_GATE_ID.fetch_add(1, Ordering::Relaxed);
        let hierarchy = self.hierarchy.clone();
        let body_epoch = hierarchy.config_epoch();
        let mut cloned = Self {
            gate_id,
            config: self.config,
            pools: self.pools.clone(),
            hierarchy,
            scope_orders: self.scope_orders.clone(),
            pending_scope_ledger: PendingScopeLedger::with_capacity(
                self.pending_scope_ledger.sparse_stats.len().max(16),
                self.pending_scope_ledger.inst_lots_vec.len().max(16),
            ),
            accounts: self.accounts.clone(),
            account_map: self.account_map.clone(),
            last_acct: self.last_acct,
            live_orders: self.live_orders.clone(),
            free_slots: self.free_slots.clone(),
            dense_order_slots: self.dense_order_slots.clone(),
            order_map: self.order_map.clone(),
            pending_holds: Vec::with_capacity(self.pending_holds.capacity()),
            free_pending_slots: Vec::with_capacity(self.free_pending_slots.capacity()),
            active_pending_count: 0,
            unflushed_pending_slot: None,
            acct_lines: self.acct_lines.clone(),
            free_line_slots: self.free_line_slots.clone(),
            line_map: self.line_map.clone(),
            dense_marks: self.dense_marks.clone(),
            sparse_marks: self.sparse_marks.clone(),
            sparse_mark_map: self.sparse_mark_map.clone(),
            next_mark_seq: self.next_mark_seq,
            resting_scratch: Vec::with_capacity(self.resting_scratch.capacity()),
            rule_cache_tags: vec![RuleCacheTag::default(); self.rule_cache_tags.len()],
            rule_cache_lru: vec![0_u8; self.rule_cache_lru.len()],
            rule_cache_mask: self.rule_cache_mask,
            rule_cache_bodies: Vec::with_capacity(self.rule_cache_bodies.capacity()),
            rule_cache_bodies_len: 0,
            rule_cache_free_bodies: Vec::with_capacity(self.rule_cache_free_bodies.capacity()),
            rule_cache_generation: 1,
            rule_cache_body_epoch: body_epoch,
            leverages: self.leverages.clone(),
            open_interest: self.open_interest.clone(),
            isolated: self.isolated.clone(),
            liquidation: LiquidationScratch::with_capacity(self.liquidation.capacity()),
            funding: self.funding.clone(),
        };
        for acct in &mut cloned.accounts {
            acct.pending_reserved_cash = 0;
            acct.pending_reserved_base = 0;
            acct.pending_spot_res_cash = 0;
            acct.pending_buyback_cash = 0;
            acct.pending_open_orders = 0;
            acct.cached_total_valid = false;
        }
        for ord in &mut cloned.live_orders {
            ord.pending_resize_head = None;
        }
        for line_slot in 0..cloned.acct_lines.len() {
            let (active, acct_slot) = {
                let line = &mut cloned.acct_lines[line_slot];
                if !line.active {
                    continue;
                }
                line.pending_buys = 0;
                line.pending_sells = 0;
                line.pending_frag_loss = 0;
                line.pending_raw_loss_pos = 0;
                line.pending_cash_buy = 0;
                line.pending_cash_sell = 0;
                line.pending_order_count = 0;
                line.pending_base = 0;
                line.head_pending_in_line = None;
                line.cached_req_valid = false;
                line.pos_only_req_valid = false;
                (line.active, line.acct_slot)
            };
            if active {
                cloned.maybe_free_line(acct_slot, line_slot);
            }
        }
        cloned
    }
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
        let cap_orders = config.initial_order_capacity.max(16);
        Self::with_capacities(
            config, tier_table, cap_orders, cap_orders, cap_orders, cap_orders,
        )
    }

    /// Creates an [`AdmissionGate`] with explicit pre-allocated capacities for accounts,
    /// per-account instrument lines, live orders, and concurrent pending holds (**I10**).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `config.validate()` fails.
    pub fn with_capacities(
        config: AdmissionGateConfig,
        tier_table: LinearTierTable,
        accounts: usize,
        lines: usize,
        orders: usize,
        pending_holds: usize,
    ) -> Result<(Self, Option<PrivilegedCap>), RiskError> {
        config.validate()?;
        let gate_id = NEXT_GATE_ID.fetch_add(1, Ordering::Relaxed);
        let cap = if config.enable_privileged_cap {
            Some(PrivilegedCap { gate_id })
        } else {
            None
        };
        let cap_accts = accounts.max(16);
        let cap_lines = lines.max(16);
        let cap_orders = orders.max(config.initial_order_capacity).max(16);
        let cap_pending = pending_holds.max(16);
        let rule_cache_sets = accounts
            .max(lines)
            .max(orders)
            .max(config.initial_order_capacity)
            .div_ceil(RULE_CACHE_WAYS)
            .clamp(DEFAULT_RULE_CACHE_SETS, 4_096)
            .next_power_of_two();
        let hierarchy = HierarchicalGate::new();
        let body_epoch = hierarchy.config_epoch();
        let gate = Self {
            gate_id,
            config,
            pools: PoolRegistry::new(config.cash_quantum, tier_table),
            hierarchy,
            scope_orders: ScopeOrderLedger::with_capacity(
                cap_lines.max(cap_accts),
                cap_lines.saturating_mul(2),
            ),
            pending_scope_ledger: PendingScopeLedger::with_capacity(
                cap_lines.max(cap_accts),
                cap_lines.saturating_mul(2),
            ),
            accounts: Vec::with_capacity(cap_accts),
            account_map: SlotHashTable::with_capacity(cap_accts),
            last_acct: None,
            live_orders: Vec::with_capacity(cap_orders),
            free_slots: Vec::with_capacity(cap_orders),
            dense_order_slots: vec![None; DENSE_LIMIT],
            order_map: SlotHashTable::with_capacity(cap_orders),
            pending_holds: Vec::with_capacity(cap_pending),
            free_pending_slots: Vec::with_capacity(cap_pending),
            active_pending_count: 0,
            unflushed_pending_slot: None,
            acct_lines: Vec::with_capacity(cap_lines),
            free_line_slots: Vec::with_capacity(cap_lines),
            line_map: SlotHashTable::with_capacity(cap_lines),
            dense_marks: vec![MarkEntry::default(); DENSE_LIMIT],
            sparse_marks: Vec::with_capacity(cap_lines),
            sparse_mark_map: SlotHashTable::with_capacity(cap_lines),
            next_mark_seq: 0,
            resting_scratch: Vec::with_capacity(cap_orders.min(256)),
            rule_cache_tags: vec![RuleCacheTag::default(); rule_cache_sets * RULE_CACHE_WAYS],
            rule_cache_lru: vec![0_u8; rule_cache_sets],
            rule_cache_mask: rule_cache_sets - 1,
            rule_cache_bodies: Vec::with_capacity(DEFAULT_RULE_CACHE_BODY_CAP),
            rule_cache_bodies_len: 0,
            rule_cache_free_bodies: Vec::with_capacity(DEFAULT_RULE_CACHE_BODY_CAP),
            rule_cache_generation: 1,
            rule_cache_body_epoch: body_epoch,
            leverages: LeverageBook::default(),
            open_interest: OpenInterestBook::default(),
            isolated: IsolatedBook::default(),
            liquidation: LiquidationScratch::with_capacity(cap_lines.min(256)),
            funding: FundingBook::default(),
        };
        Ok((gate, cap))
    }

    /// Pre-reserves capacity for at least `additional_orders` additional concurrent live orders
    /// and pending holds so hot-path cycles remain zero-allocation (**I10**).
    pub fn reserve_order_capacity(&mut self, additional_orders: usize) {
        self.live_orders.reserve(additional_orders);
        self.free_slots.reserve(additional_orders);
        self.order_map
            .reserve(self.order_map.len.saturating_add(additional_orders));
        self.pending_holds.reserve(additional_orders);
        self.free_pending_slots.reserve(additional_orders);
        self.resting_scratch.reserve(additional_orders);
        self.scope_orders.reserve_inst_exposures(additional_orders);
    }

    /// Pre-sizes the 4-way set-associative [`RiskContext`] rule cache tag table to hold at least
    /// `min_slots` context entries (rounded up to a power-of-two set count with 4 ways per set)
    /// so hot-path evaluations across many distinct contexts avoid thrashing and perform zero heap
    /// allocations on tag hits and NOOP rules (**I10**, #64).
    ///
    /// To also pre-size the compiled rule body pool for first-touch contexts with active limits,
    /// call [`AdmissionGate::reserve_rule_cache_with_bodies`].
    pub fn reserve_rule_cache_capacity(&mut self, min_slots: usize) {
        let min_sets = min_slots
            .div_ceil(RULE_CACHE_WAYS)
            .max(1)
            .next_power_of_two();
        if min_sets <= self.rule_cache_lru.len() {
            return;
        }
        let new_len = min_sets.saturating_mul(RULE_CACHE_WAYS);
        self.rule_cache_tags.clear();
        self.rule_cache_tags
            .resize(new_len, RuleCacheTag::default());
        self.rule_cache_lru.clear();
        self.rule_cache_lru.resize(min_sets, 0);
        self.rule_cache_mask = min_sets - 1;
        let epoch = self.hierarchy.config_epoch();
        self.invalidate_rule_cache_bodies(epoch);
    }

    /// Pre-sizes both the 4-way set-associative [`RiskContext`] rule cache tag table (for at least
    /// `min_slots` entries) and the compiled rule body pool (for at least `min_bodies` non-noop
    /// compiled rules) so first-touch reserves across many contexts with active limits perform
    /// zero heap allocations (**I10**, #64, #95).
    pub fn reserve_rule_cache_with_bodies(&mut self, min_slots: usize, min_bodies: usize) {
        self.reserve_rule_cache_capacity(min_slots);
        let bounded_bodies = min_bodies.min(self.rule_cache_tags.len());
        if self.rule_cache_bodies.capacity() < bounded_bodies {
            self.rule_cache_bodies.truncate(self.rule_cache_bodies_len);
            self.rule_cache_bodies
                .reserve(bounded_bodies.saturating_sub(self.rule_cache_bodies_len));
        }
        if self.rule_cache_free_bodies.capacity() < bounded_bodies {
            self.rule_cache_free_bodies
                .reserve(bounded_bodies.saturating_sub(self.rule_cache_free_bodies.len()));
        }
    }

    /// Returns this gate's unique identifier bound to its minted [`PrivilegedCap`].
    #[must_use]
    pub const fn gate_id(&self) -> u64 {
        self.gate_id
    }

    /// Returns the configured 4-way set-associative rule cache tag slot count.
    #[must_use]
    pub fn rule_cache_capacity(&self) -> usize {
        self.rule_cache_tags.len()
    }

    /// Returns the allocated capacity of the compiled scope rule body pool.
    #[must_use]
    pub fn rule_cache_body_capacity(&self) -> usize {
        self.rule_cache_bodies.capacity()
    }

    /// Clones this [`AdmissionGate`] along with a freshly minted [`PrivilegedCap`] bound to the
    /// cloned gate, provided `cap` authorizes `self` and `enable_privileged_cap` is enabled.
    ///
    /// Plain [`Clone::clone`] yields a gate without privileged access.
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] if `enable_privileged_cap` is `false` or `cap`
    /// does not match `self.gate_id()`.
    pub fn clone_with_cap(
        &self,
        cap: &PrivilegedCap,
    ) -> Result<(Self, PrivilegedCap), RejectReason> {
        if !self.config.enable_privileged_cap || cap.gate_id != self.gate_id {
            return Err(RejectReason::InvalidState);
        }
        let cloned = self.clone();
        let new_cap = PrivilegedCap {
            gate_id: cloned.gate_id,
        };
        Ok((cloned, new_cap))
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
    pub(super) fn get_account_slot(&self, account: AccountId, pool_idx: usize) -> Option<usize> {
        if let Some((cached_id, cached_pool, slot)) = self.last_acct
            && cached_id == account
            && cached_pool == pool_idx
        {
            return Some(slot);
        }
        self.account_map.get((account.0, pool_idx as u64))
    }

    #[inline]
    pub(super) fn get_or_create_account_slot(
        &mut self,
        account: AccountId,
        pool_idx: usize,
    ) -> usize {
        if let Some(slot) = self.get_account_slot(account, pool_idx) {
            self.last_acct = Some((account, pool_idx, slot));
            return slot;
        }
        let slot = self.accounts.len();
        self.accounts.push(AccountAdmissionState {
            account,
            cached_total_valid: true,
            active: true,
            pool_idx,
            ..AccountAdmissionState::default()
        });
        self.account_map.insert((account.0, pool_idx as u64), slot);
        self.last_acct = Some((account, pool_idx, slot));
        slot
    }

    #[inline]
    pub(super) fn get_line_slot_for_acct(
        &self,
        acct_slot: usize,
        instrument: InstrumentId,
    ) -> Option<usize> {
        if let Some((cached_inst, ls)) = self.accounts[acct_slot].last_line
            && cached_inst == instrument
        {
            return Some(ls);
        }
        let account = self.accounts[acct_slot].account;
        self.line_map.get((account.0, instrument.0))
    }

    #[inline]
    pub(super) fn get_line_slot(
        &self,
        account: AccountId,
        instrument: InstrumentId,
    ) -> Option<usize> {
        self.line_map.get((account.0, instrument.0))
    }

    #[inline]
    pub(super) const fn is_line_non_empty(l: &AcctLineState) -> bool {
        l.pos_lots != 0
            || l.live_order_count != 0
            || l.pending_order_count != 0
            || l.committed_base != 0
            || l.pending_base != 0
    }

    #[inline]
    pub(super) fn get_or_create_mark_entry_mut(
        &mut self,
        instrument: InstrumentId,
    ) -> &mut MarkEntry {
        if let Ok(u) = usize::try_from(instrument.0)
            && u < DENSE_LIMIT
        {
            return &mut self.dense_marks[u];
        }
        let slot = if let Some(s) = self.sparse_mark_map.get(instrument.0) {
            s
        } else {
            let s = self.sparse_marks.len();
            self.sparse_marks.push(MarkEntry::default());
            self.sparse_mark_map.insert(instrument.0, s);
            s
        };
        &mut self.sparse_marks[slot]
    }

    #[inline]
    pub(super) fn get_mark_entry_mut(
        &mut self,
        instrument: InstrumentId,
    ) -> Option<&mut MarkEntry> {
        if let Ok(u) = usize::try_from(instrument.0)
            && u < DENSE_LIMIT
        {
            return Some(&mut self.dense_marks[u]);
        }
        self.sparse_mark_map
            .get(instrument.0)
            .map(|slot| &mut self.sparse_marks[slot])
    }

    #[inline]
    pub(super) fn unlink_line_from_inst(&mut self, line_slot: usize) {
        let (watch, prev_i, next_i, inst) = {
            let l = &mut self.acct_lines[line_slot];
            let out = (
                l.inst_watch,
                l.prev_in_inst,
                l.next_in_inst,
                l.instrument_id,
            );
            l.inst_watch = InstWatchState::Unlinked;
            l.prev_in_inst = None;
            l.next_in_inst = None;
            out
        };
        if watch == InstWatchState::Unlinked {
            return;
        }
        if let Some(p) = prev_i {
            self.acct_lines[p].next_in_inst = next_i;
        } else if let Some(me) = self.get_mark_entry_mut(inst) {
            match watch {
                InstWatchState::Clean => me.clean_head_line = next_i,
                InstWatchState::Dirty => me.dirty_head_line = next_i,
                InstWatchState::Unlinked => {}
            }
        }
        if let Some(n) = next_i {
            self.acct_lines[n].prev_in_inst = prev_i;
        }
    }

    #[inline]
    pub(super) fn link_line_to_inst(&mut self, line_slot: usize, dirty: bool) {
        let inst = self.acct_lines[line_slot].instrument_id;
        let old_head = {
            let me = self.get_or_create_mark_entry_mut(inst);
            if dirty {
                let h = me.dirty_head_line;
                me.dirty_head_line = Some(line_slot);
                h
            } else {
                let h = me.clean_head_line;
                me.clean_head_line = Some(line_slot);
                h
            }
        };
        {
            let l = &mut self.acct_lines[line_slot];
            l.inst_watch = if dirty {
                InstWatchState::Dirty
            } else {
                InstWatchState::Clean
            };
            l.prev_in_inst = None;
            l.next_in_inst = old_head;
        }
        if let Some(h) = old_head {
            self.acct_lines[h].prev_in_inst = Some(line_slot);
        }
    }

    #[inline]
    pub(super) fn sync_line_inst_watch(&mut self, line_slot: usize) {
        let (active, non_empty, mark_dirty, watch) = {
            let l = &self.acct_lines[line_slot];
            (
                l.active,
                Self::is_line_non_empty(l),
                l.mark_dirty,
                l.inst_watch,
            )
        };
        if !active || !non_empty {
            if watch != InstWatchState::Unlinked {
                self.unlink_line_from_inst(line_slot);
            }
            return;
        }
        if watch == InstWatchState::Unlinked {
            self.link_line_to_inst(line_slot, mark_dirty);
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_or_create_line_slot(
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
        if let Some((cached_inst, ls)) = self.accounts[acct_slot].last_line
            && cached_inst == instrument
        {
            return ls;
        }
        if let Some(slot) = self.line_map.get((account.0, instrument.0)) {
            self.accounts[acct_slot].last_line = Some((instrument, slot));
            return slot;
        }
        let old_head = self.accounts[acct_slot].head_line;
        let line = AcctLineState {
            account,
            acct_slot,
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
            leverage: self.leverages.get(acct_slot, instrument),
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
        self.accounts[acct_slot].last_line = Some((instrument, slot));
        self.line_map.insert((account.0, instrument.0), slot);
        let _ = self.get_or_create_mark_entry_mut(instrument);
        slot
    }

    #[inline]
    pub(super) fn mark_line_dirty_acct_only(&mut self, acct_slot: usize, line_slot: usize) {
        if self.acct_lines[line_slot].mark_dirty {
            return;
        }
        let old_head = self.accounts[acct_slot].head_dirty_line;
        self.acct_lines[line_slot].mark_dirty = true;
        self.acct_lines[line_slot].prev_dirty_line = None;
        self.acct_lines[line_slot].next_dirty_line = old_head;
        if let Some(h) = old_head {
            self.acct_lines[h].prev_dirty_line = Some(line_slot);
        }
        self.accounts[acct_slot].head_dirty_line = Some(line_slot);
    }

    #[inline]
    pub(super) fn mark_line_dirty(&mut self, acct_slot: usize, line_slot: usize) {
        self.mark_line_dirty_acct_only(acct_slot, line_slot);
        let (active, non_empty, watch) = {
            let l = &self.acct_lines[line_slot];
            (l.active, Self::is_line_non_empty(l), l.inst_watch)
        };
        if active && non_empty && watch != InstWatchState::Dirty {
            if watch == InstWatchState::Clean {
                self.unlink_line_from_inst(line_slot);
            }
            self.link_line_to_inst(line_slot, true);
        }
    }

    #[inline]
    pub(super) fn clear_line_dirty(&mut self, acct_slot: usize, line_slot: usize) {
        if !self.acct_lines[line_slot].mark_dirty {
            return;
        }
        let prev = self.acct_lines[line_slot].prev_dirty_line;
        let next = self.acct_lines[line_slot].next_dirty_line;
        self.acct_lines[line_slot].mark_dirty = false;
        self.acct_lines[line_slot].prev_dirty_line = None;
        self.acct_lines[line_slot].next_dirty_line = None;
        if let Some(p) = prev {
            self.acct_lines[p].next_dirty_line = next;
        } else {
            self.accounts[acct_slot].head_dirty_line = next;
        }
        if let Some(n) = next {
            self.acct_lines[n].prev_dirty_line = prev;
        }
        if self.acct_lines[line_slot].inst_watch == InstWatchState::Dirty {
            self.unlink_line_from_inst(line_slot);
            let (active, non_empty) = {
                let l = &self.acct_lines[line_slot];
                (l.active, Self::is_line_non_empty(l))
            };
            if active && non_empty {
                self.link_line_to_inst(line_slot, false);
            }
        }
    }

    #[inline]
    pub(super) fn maybe_free_line(&mut self, acct_slot: usize, line_slot: usize) {
        let (active, pre_registered, non_empty, prev_line, next_line, account, inst) = {
            let l = &self.acct_lines[line_slot];
            (
                l.active,
                l.pre_registered,
                Self::is_line_non_empty(l),
                l.prev_line,
                l.next_line,
                l.account,
                l.instrument_id,
            )
        };
        if !active || non_empty {
            return;
        }
        self.clear_line_dirty(acct_slot, line_slot);
        self.unlink_line_from_inst(line_slot);
        if pre_registered {
            return;
        }
        {
            let l_mut = &mut self.acct_lines[line_slot];
            l_mut.active = false;
            l_mut.prev_line = None;
            l_mut.next_line = None;
            l_mut.head_order_in_line = None;
            l_mut.head_pending_in_line = None;
        }
        if let Some(prev_s) = prev_line {
            self.acct_lines[prev_s].next_line = next_line;
        } else {
            self.accounts[acct_slot].head_line = next_line;
        }
        if let Some(next_s) = next_line {
            self.acct_lines[next_s].prev_line = prev_line;
        }
        if self.accounts[acct_slot].last_line == Some((inst, line_slot)) {
            self.accounts[acct_slot].last_line = None;
        }
        self.line_map.remove((account.0, inst.0));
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

    /// Pre-registers `(account, instrument)` line state and mark watcher entry so subsequent
    /// operations on that `(account, instrument)` perform zero heap allocations (**I10**, #53).
    pub fn pre_register_account_line(&mut self, account: AccountId, instrument: InstrumentId) {
        let pool_idx = self.pools.effective(instrument);
        let acct_slot = self.get_or_create_bucket_slot(account, instrument, pool_idx);
        let _ = self.get_or_create_mark_entry_mut(instrument);
        let line_slot = self.get_or_create_line_slot(
            acct_slot,
            account,
            instrument,
            InstrumentKind::LinearFutureOrPerp,
            0,
            0,
            0,
            0,
            0,
        );
        self.acct_lines[line_slot].pre_registered = true;
    }

    /// Bulk-pre-registers `instruments` for `account` across account lines, mark entries,
    /// committed `ScopeOrderLedger`, and `PendingScopeLedger` so subsequent cycles across
    /// sparse instruments perform zero heap allocations (**I10**, #53).
    pub fn pre_register_instruments(&mut self, account: AccountId, instruments: &[InstrumentId]) {
        if instruments.is_empty() {
            let _ = self.get_or_create_account_slot(account, DEFAULT_POOL_IDX);
            self.scope_orders.register_scope(ScopeKey::Global);
            self.scope_orders.register_scope(ScopeKey::Account(account));
            self.pending_scope_ledger.register_scope(ScopeKey::Global);
            self.pending_scope_ledger
                .register_scope(ScopeKey::Account(account));
            return;
        }
        let n = instruments.len();
        self.acct_lines.reserve(n);
        self.line_map.reserve(self.line_map.len.saturating_add(n));
        self.sparse_marks.reserve(n);
        self.sparse_mark_map
            .reserve(self.sparse_mark_map.len.saturating_add(n));
        self.scope_orders.reserve_sparse_scopes(0, 1, 0, 0, n);
        self.scope_orders
            .reserve_inst_exposures(n.saturating_mul(6));
        self.pending_scope_ledger
            .reserve(n.saturating_add(1), n.saturating_mul(6));

        self.scope_orders.register_scope(ScopeKey::Global);
        self.scope_orders.register_scope(ScopeKey::Account(account));
        self.pending_scope_ledger.register_scope(ScopeKey::Global);
        self.pending_scope_ledger
            .register_scope(ScopeKey::Account(account));

        for &inst in instruments {
            let pool_idx = self.pools.effective(inst);
            let acct_slot = self.get_or_create_bucket_slot(account, inst, pool_idx);
            let _ = self.get_or_create_mark_entry_mut(inst);
            let line_slot = self.get_or_create_line_slot(
                acct_slot,
                account,
                inst,
                InstrumentKind::LinearFutureOrPerp,
                0,
                0,
                0,
                0,
                0,
            );
            self.acct_lines[line_slot].pre_registered = true;
            self.scope_orders
                .register_scope_instrument(ScopeKey::Global, inst);
            self.scope_orders
                .register_scope_instrument(ScopeKey::Account(account), inst);
            self.scope_orders
                .register_scope_instrument(ScopeKey::Instrument(inst), inst);
            self.pending_scope_ledger
                .register_scope_instrument(ScopeKey::Global, inst);
            self.pending_scope_ledger
                .register_scope_instrument(ScopeKey::Account(account), inst);
            self.pending_scope_ledger
                .register_scope_instrument(ScopeKey::Instrument(inst), inst);
        }
    }

    /// Pre-registers `(account, scope_chain)` entries so hot-path checks/commits do `0` allocs.
    pub fn pre_register(&mut self, account: AccountId, scope_chain: &[ScopeKey; 6]) {
        let mut inst_opt = None;
        for &s in scope_chain {
            if let ScopeKey::Instrument(inst) = s {
                inst_opt = Some(inst);
            }
        }
        if let Some(inst) = inst_opt {
            self.register_scope_chain(scope_chain, inst);
            self.pre_register_account_line(account, inst);
        } else {
            let _ = self.get_or_create_account_slot(account, DEFAULT_POOL_IDX);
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
    pub(super) fn get_mark(&self, instrument: InstrumentId) -> Option<&MarkEntry> {
        if let Ok(u) = usize::try_from(instrument.0)
            && u < DENSE_LIMIT
        {
            let entry = &self.dense_marks[u];
            return entry.set.then_some(entry);
        }
        self.sparse_mark_map
            .get(instrument.0)
            .map(|slot| &self.sparse_marks[slot])
            .filter(|e| e.set)
    }

    #[inline]
    pub(super) fn get_mark_copy(&self, instrument: InstrumentId) -> Option<MarkEntry> {
        self.get_mark(instrument).copied()
    }

    #[inline]
    pub(super) fn record_mark(
        &mut self,
        instrument: InstrumentId,
        mark_price_ticks: u128,
        index_price_ticks: u128,
    ) -> u64 {
        let (changed, seq, clean_head) = if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                let entry = &mut self.dense_marks[u];
                if entry.set
                    && entry.mark_price_ticks == mark_price_ticks
                    && entry.index_price_ticks == index_price_ticks
                {
                    return entry.seq;
                }
                self.next_mark_seq = self.next_mark_seq.wrapping_add(1);
                let seq = self.next_mark_seq;
                entry.mark_price_ticks = mark_price_ticks;
                entry.index_price_ticks = index_price_ticks;
                entry.seq = seq;
                entry.set = true;
                (true, seq, entry.clean_head_line.take())
            } else {
                self.record_sparse_mark(instrument, mark_price_ticks, index_price_ticks)
            }
        } else {
            self.record_sparse_mark(instrument, mark_price_ticks, index_price_ticks)
        };

        if changed {
            let mut cursor = clean_head;
            while let Some(line_slot) = cursor {
                let (next_in_inst, active, non_empty, acct_slot) = {
                    let l = &mut self.acct_lines[line_slot];
                    let next = l.next_in_inst;
                    l.inst_watch = InstWatchState::Unlinked;
                    l.prev_in_inst = None;
                    l.next_in_inst = None;
                    (next, l.active, Self::is_line_non_empty(l), l.acct_slot)
                };
                cursor = next_in_inst;
                if active && non_empty {
                    self.link_line_to_inst(line_slot, true);
                    self.mark_line_dirty_acct_only(acct_slot, line_slot);
                }
            }
        }
        seq
    }

    #[inline]
    pub(super) fn record_sparse_mark(
        &mut self,
        instrument: InstrumentId,
        mark_price_ticks: u128,
        index_price_ticks: u128,
    ) -> (bool, u64, Option<usize>) {
        if let Some(slot) = self.sparse_mark_map.get(instrument.0) {
            let entry = &mut self.sparse_marks[slot];
            if entry.set
                && entry.mark_price_ticks == mark_price_ticks
                && entry.index_price_ticks == index_price_ticks
            {
                return (false, entry.seq, None);
            }
            self.next_mark_seq = self.next_mark_seq.wrapping_add(1);
            let seq = self.next_mark_seq;
            entry.mark_price_ticks = mark_price_ticks;
            entry.index_price_ticks = index_price_ticks;
            entry.seq = seq;
            entry.set = true;
            (true, seq, entry.clean_head_line.take())
        } else {
            self.next_mark_seq = self.next_mark_seq.wrapping_add(1);
            let seq = self.next_mark_seq;
            let slot = self.sparse_marks.len();
            self.sparse_marks.push(MarkEntry {
                mark_price_ticks,
                index_price_ticks,
                seq,
                set: true,
                clean_head_line: None,
                dirty_head_line: None,
            });
            self.sparse_mark_map.insert(instrument.0, slot);
            (true, seq, None)
        }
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
    ///
    /// Covers the default pool only: pools are never added here. Use
    /// [`AdmissionGate::pool_reserved`] for the others.
    #[must_use]
    pub fn account_reserved(&self, account: AccountId) -> (i128, u128) {
        self.pool_reserved(account, PoolId::DEFAULT)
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
            self.pools
                .cash_quantum(self.pools.effective(order.instrument_id)),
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
    pub(super) fn find_slot(&self, order_id: OrderId) -> Option<usize> {
        if let Ok(u) = usize::try_from(order_id.0)
            && u < DENSE_LIMIT
        {
            return self.dense_order_slots[u];
        }
        self.order_map.get(order_id.0)
    }

    #[inline]
    pub(super) fn insert_order_slot(&mut self, order_id: OrderId, slot: usize) {
        if let Ok(u) = usize::try_from(order_id.0)
            && u < DENSE_LIMIT
        {
            self.dense_order_slots[u] = Some(slot);
            return;
        }
        self.order_map.insert(order_id.0, slot);
    }

    #[inline]
    pub(super) fn remove_order_slot(&mut self, order_id: OrderId) -> Option<usize> {
        if let Ok(u) = usize::try_from(order_id.0)
            && u < DENSE_LIMIT
        {
            return self.dense_order_slots[u].take();
        }
        self.order_map.remove(order_id.0)
    }

    #[inline]
    pub(super) fn alloc_order_slot(&mut self, entry: LiveOrder) -> usize {
        if let Some(slot) = self.free_slots.pop() {
            self.live_orders[slot] = entry;
            slot
        } else {
            self.live_orders.push(entry);
            self.live_orders.len() - 1
        }
    }

    #[inline]
    pub(super) fn alloc_pending_slot(&mut self, entry: PendingHold) -> usize {
        if let Some(slot) = self.free_pending_slots.pop() {
            self.pending_holds[slot] = entry;
            slot
        } else {
            self.pending_holds.push(entry);
            self.pending_holds.len() - 1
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
            None,
            None,
        )
    }

    fn reserve_with_positions_version(
        &mut self,
        ctx: &RiskContext,
        order: &NewOrderInput,
        account_exposure: &dyn AccountExposureView,
        scope_exposure: &dyn ScopeExposureView,
        fee_model: &dyn FeeModel,
        oracle: Option<&dyn MarginOracle>,
        quote: Option<&ReferenceQuote>,
        now: TimestampNs,
        positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        AdmissionGate::reserve_with_positions_version(
            self,
            ctx,
            order,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
            positions_version,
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
        self.resize_inner(
            ctx,
            order_id,
            old,
            new_shape,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
            None,
        )
    }

    fn resize_with_positions_version(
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
        positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        AdmissionGate::resize_with_positions_version(
            self,
            ctx,
            order_id,
            old,
            new_shape,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
            positions_version,
        )
    }

    fn commit(&mut self, hold: AdmissionHold, order_id: OrderId) {
        if hold.gate_id != self.gate_id {
            core::mem::forget(hold);
            return;
        }
        let pslot = hold.pending_slot;
        let is_valid_pending = self
            .pending_holds
            .get(pslot)
            .is_some_and(|p| p.active && p.token == hold.token);
        if !is_valid_pending {
            core::mem::forget(hold);
            return;
        }
        if let Some(old_id) = hold.replaces_order {
            let linked_slot = self.pending_holds[pslot].linked_live_slot;
            let target_ok = self
                .find_slot(old_id)
                .is_some_and(|s| self.live_orders[s].active && linked_slot == Some(s));
            if !target_ok {
                self.rollback(hold);
                return;
            }
        }

        // The replaced order can be the last one of its line, which is then recycled below.
        let tracked_position = self.acct_lines[hold.line_slot].tracked_position;

        // Copy refreshed mark, loss, and mark_seq from `pending_holds[pslot]` before settling (#6).
        let (eff_d_lot, eff_frag_loss, eff_raw_loss, eff_mark, eff_index, eff_mark_seq) = {
            let ph = &self.pending_holds[pslot];
            (
                ph.d_lot,
                ph.frag_loss_quanta,
                ph.raw_loss_quanta,
                ph.mark_price_ticks,
                ph.index_price_ticks,
                ph.mark_seq,
            )
        };
        let eff_per_lot_frag_loss = if hold.order.qty_lots > 0 {
            eff_frag_loss / i128::from(hold.order.qty_lots)
        } else {
            0
        };
        let mut eff_order = hold.order;
        eff_order.mark_price_ticks = eff_mark;
        eff_order.index_price_ticks = eff_index;

        let same_mark_unchanged =
            hold.replaces_order.is_none() && self.find_slot(order_id).is_none() && {
                let l = &self.acct_lines[hold.line_slot];
                l.active
                    && l.account == hold.account
                    && l.instrument_id == hold.instrument
                    && l.last_mark_seq == eff_mark_seq
                    && l.cached_req_valid
            };
        let _ = self.settle_pending_hold(pslot, hold.token, !same_mark_unchanged, false);

        let is_spot_buy = hold.res_excluded
            && hold.order.kind == InstrumentKind::Spot
            && hold.order.side == Side::Buy;
        let cash_net_quanta = if hold.order.kind != InstrumentKind::Spot
            && self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled
        {
            order_cash_signed_cq(
                self.pools
                    .cash_quantum(self.accounts[hold.acct_slot].pool_idx),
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
                    let (
                        prev_active,
                        prev_acct_slot,
                        prev_line_slot,
                        prev_side,
                        prev_rem_lots,
                        prev_rem_notional,
                        prev_reserved_cash,
                        prev_reserved_base,
                        prev_frag,
                        prev_raw,
                        prev_cash_net,
                        prev_res_excluded,
                        prev_buyback_cash,
                        prev_kind,
                        prev_mark,
                        prev_index,
                        prev_lot_size,
                        prev_contract_num,
                        prev_contract_den,
                        prev_mark_seq,
                        prev_in_line,
                        next_in_line,
                    ) = {
                        let o = &self.live_orders[slot];
                        (
                            o.active,
                            o.acct_slot,
                            o.line_slot,
                            o.order.side,
                            o.remaining_lots,
                            o.remaining_notional,
                            o.reserved_cash,
                            o.reserved_base,
                            o.frag_loss_quanta,
                            o.raw_loss_quanta,
                            o.cash_net_quanta,
                            o.res_excluded,
                            o.buyback_reserved_cash,
                            o.order.kind,
                            o.order.mark_price_ticks,
                            o.order.index_price_ticks,
                            o.order.lot_size,
                            o.order.contract_num,
                            o.order.contract_den,
                            o.mark_seq,
                            o.prev_in_line,
                            o.next_in_line,
                        )
                    };
                    if prev_active {
                        self.apply_live_order_to_line_slot(
                            prev_acct_slot,
                            prev_line_slot,
                            prev_kind,
                            prev_side,
                            prev_rem_lots,
                            prev_reserved_base,
                            prev_frag,
                            prev_raw,
                            prev_cash_net,
                            prev_mark,
                            prev_index,
                            prev_lot_size,
                            prev_contract_num,
                            prev_contract_den,
                            prev_mark_seq,
                            false,
                            false,
                            false,
                        );

                        let prev_spot = if prev_res_excluded
                            && prev_kind == InstrumentKind::Spot
                            && prev_side == Side::Buy
                        {
                            prev_reserved_cash
                        } else {
                            0
                        };
                        let new_spot = if is_spot_buy { hold.reserved_cash } else { 0 };
                        {
                            let acct = &mut self.accounts[prev_acct_slot];
                            acct.reserved_cash =
                                acct.reserved_cash - prev_reserved_cash + hold.reserved_cash;
                            acct.reserved_base =
                                acct.reserved_base - prev_reserved_base + hold.reserved_base;
                            acct.spot_res_cash = acct.spot_res_cash - prev_spot + new_spot;
                            acct.committed_buyback_cash = acct.committed_buyback_cash
                                - prev_buyback_cash
                                + hold.buyback_reserved_cash;
                        }

                        self.live_orders[slot] = LiveOrder {
                            order_id,
                            account: hold.account,
                            acct_slot: prev_acct_slot,
                            line_slot: prev_line_slot,
                            scope_chain: hold.scope_chain,
                            order: eff_order,
                            remaining_lots: eff_order.qty_lots,
                            initial_qty_lots: eff_order.qty_lots,
                            reserved_cash: hold.reserved_cash,
                            reserved_base: hold.reserved_base,
                            per_lot_reserved_cash: hold.per_lot_reserved_cash,
                            d_lot: eff_d_lot,
                            per_lot_frag_loss: eff_per_lot_frag_loss,
                            per_lot_fee_slack: hold.per_lot_fee_slack,
                            sell_fee_bound: hold.sell_fee_bound,
                            initial_fee_reserve: hold.fee_reserve_ceiling,
                            initial_order_notional: hold.order_notional,
                            remaining_notional: hold.order_notional,
                            frag_loss_quanta: eff_frag_loss,
                            raw_loss_quanta: eff_raw_loss,
                            cash_net_quanta,
                            res_excluded: hold.res_excluded,
                            buyback_reserved_cash: hold.buyback_reserved_cash,
                            booked_cash_and_fees: 0,
                            initial_reserved_total: hold.reserved_cash,
                            mark_seq: eff_mark_seq,
                            pending_cancel: false,
                            pending_resize_head: None,
                            active: true,
                            prev_in_line,
                            next_in_line,
                            unvalued: hold.unvalued,
                        };
                        self.apply_live_order_to_line_slot(
                            prev_acct_slot,
                            prev_line_slot,
                            eff_order.kind,
                            eff_order.side,
                            eff_order.qty_lots,
                            hold.reserved_base,
                            eff_frag_loss,
                            eff_raw_loss,
                            cash_net_quanta,
                            eff_order.mark_price_ticks,
                            eff_order.index_price_ticks,
                            eff_order.lot_size,
                            eff_order.contract_num,
                            eff_order.contract_den,
                            eff_mark_seq,
                            true,
                            true,
                            false,
                        );
                        if let Some(me) = self.get_mark(hold.instrument)
                            && self.acct_lines[prev_line_slot].last_mark_seq != me.seq
                        {
                            self.mark_line_dirty(prev_acct_slot, prev_line_slot);
                        }
                        self.scope_orders.record_replace_order(
                            &hold.scope_chain,
                            hold.instrument,
                            prev_side,
                            prev_rem_lots,
                            prev_rem_notional,
                            eff_order.side,
                            eff_order.qty_lots,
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

        let acct_slot = hold.acct_slot;
        let line_slot = if self.acct_lines[hold.line_slot].active
            && self.acct_lines[hold.line_slot].account == hold.account
            && self.acct_lines[hold.line_slot].instrument_id == hold.instrument
        {
            hold.line_slot
        } else {
            self.get_or_create_line_slot(
                acct_slot,
                hold.account,
                hold.instrument,
                eff_order.kind,
                eff_order.mark_price_ticks,
                eff_order.index_price_ticks,
                eff_order.lot_size,
                eff_order.contract_num,
                eff_order.contract_den,
            )
        };
        if self.acct_lines[line_slot].tracked_position.is_none() {
            self.acct_lines[line_slot].tracked_position = tracked_position;
        }
        let old_head = self.acct_lines[line_slot].head_order_in_line;
        let entry = LiveOrder {
            order_id,
            account: hold.account,
            acct_slot,
            line_slot,
            scope_chain: hold.scope_chain,
            order: eff_order,
            remaining_lots: eff_order.qty_lots,
            initial_qty_lots: eff_order.qty_lots,
            reserved_cash: hold.reserved_cash,
            reserved_base: hold.reserved_base,
            per_lot_reserved_cash: hold.per_lot_reserved_cash,
            d_lot: eff_d_lot,
            per_lot_frag_loss: eff_per_lot_frag_loss,
            per_lot_fee_slack: hold.per_lot_fee_slack,
            sell_fee_bound: hold.sell_fee_bound,
            initial_fee_reserve: hold.fee_reserve_ceiling,
            initial_order_notional: hold.order_notional,
            remaining_notional: hold.order_notional,
            frag_loss_quanta: eff_frag_loss,
            raw_loss_quanta: eff_raw_loss,
            cash_net_quanta,
            res_excluded: hold.res_excluded,
            buyback_reserved_cash: hold.buyback_reserved_cash,
            booked_cash_and_fees: 0,
            initial_reserved_total: hold.reserved_cash,
            mark_seq: eff_mark_seq,
            pending_cancel: false,
            pending_resize_head: None,
            active: true,
            prev_in_line: None,
            next_in_line: old_head,
            unvalued: hold.unvalued,
        };
        let slot = self.alloc_order_slot(entry);
        if let Some(prev_head) = old_head {
            self.live_orders[prev_head].prev_in_line = Some(slot);
        }
        self.acct_lines[line_slot].head_order_in_line = Some(slot);
        {
            let acct = &mut self.accounts[acct_slot];
            acct.reserved_cash += hold.reserved_cash;
            acct.reserved_base += hold.reserved_base;
            if is_spot_buy {
                acct.spot_res_cash += hold.reserved_cash;
            }
            acct.committed_buyback_cash += hold.buyback_reserved_cash;
        }
        self.apply_live_order_to_line_slot(
            acct_slot,
            line_slot,
            eff_order.kind,
            eff_order.side,
            eff_order.qty_lots,
            hold.reserved_base,
            eff_frag_loss,
            eff_raw_loss,
            cash_net_quanta,
            eff_order.mark_price_ticks,
            eff_order.index_price_ticks,
            eff_order.lot_size,
            eff_order.contract_num,
            eff_order.contract_den,
            eff_mark_seq,
            true,
            !same_mark_unchanged,
            false,
        );
        if let Some(me) = self.get_mark(hold.instrument)
            && self.acct_lines[line_slot].last_mark_seq != me.seq
        {
            self.mark_line_dirty(acct_slot, line_slot);
        }
        self.scope_orders.record_commit_order(
            &hold.scope_chain,
            hold.instrument,
            eff_order.side,
            eff_order.qty_lots,
            hold.order_notional,
        );
        self.insert_order_slot(order_id, slot);
        core::mem::forget(hold);
    }

    fn rollback(&mut self, hold: AdmissionHold) {
        if hold.gate_id == self.gate_id {
            let _ = self.settle_pending_hold(hold.pending_slot, hold.token, true, true);
        }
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
        let (active, remaining_lots) = {
            let o = &self.live_orders[slot];
            (o.active, o.remaining_lots)
        };
        if !active {
            return;
        }
        let filled = filled_lots.min(remaining_lots);
        if filled == 0 {
            let ord = &mut self.live_orders[slot];
            ord.booked_cash_and_fees = ord
                .booked_cash_and_fees
                .saturating_add(fill_cash_quanta)
                .saturating_add(fee_quanta);
            return;
        }

        let (
            acct_slot,
            line_slot,
            scope_chain,
            instrument_id,
            kind,
            side,
            limit_price_ticks,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            mark_seq,
            initial_qty_lots,
            initial_order_notional,
            remaining_notional,
            prev_reserved_cash,
            prev_reserved_base,
            per_lot_reserved_cash,
            d_lot,
            per_lot_frag_loss,
            per_lot_fee_slack,
            initial_fee_reserve,
            prev_frag,
            prev_raw,
            prev_cash_net,
            res_excluded,
            prev_buyback_cash,
            booked_cash_and_fees,
        ) = {
            let o = &self.live_orders[slot];
            (
                o.acct_slot,
                o.line_slot,
                o.scope_chain,
                o.order.instrument_id,
                o.order.kind,
                o.order.side,
                o.order.limit_price_ticks,
                o.order.mark_price_ticks,
                o.order.index_price_ticks,
                o.order.lot_size,
                o.order.contract_num,
                o.order.contract_den,
                o.mark_seq,
                o.initial_qty_lots,
                o.initial_order_notional,
                o.remaining_notional,
                o.reserved_cash,
                o.reserved_base,
                o.per_lot_reserved_cash,
                o.d_lot,
                o.per_lot_frag_loss,
                o.per_lot_fee_slack,
                o.initial_fee_reserve,
                o.frag_loss_quanta,
                o.raw_loss_quanta,
                o.cash_net_quanta,
                o.res_excluded,
                o.buyback_reserved_cash,
                o.booked_cash_and_fees,
            )
        };

        let cash_quantum = self.pools.cash_quantum(self.accounts[acct_slot].pool_idx);
        self.note_funding_fill(line_slot, kind, side, filled);
        self.note_open_interest_fill(line_slot, kind, side, filled);

        let new_remaining = remaining_lots - filled;
        let new_remaining_notional =
            scale_order_notional(initial_order_notional, new_remaining, initial_qty_lots);
        let filled_notional = remaining_notional.saturating_sub(new_remaining_notional);

        let is_spot_buy = res_excluded && kind == InstrumentKind::Spot && side == Side::Buy;
        let is_spot_sell = kind == InstrumentKind::Spot && side == Side::Sell;

        let new_reserved_base = if is_spot_sell {
            u128::from(new_remaining).saturating_mul(lot_size)
        } else {
            0
        };

        let (new_reserved_cash, new_frag_loss, new_raw_loss, new_cash_net) = if new_remaining == 0 {
            (0, 0, 0, 0)
        } else if is_spot_buy {
            let r = i128::from(new_remaining).saturating_mul(per_lot_reserved_cash);
            (r, 0, 0, 0)
        } else if is_spot_sell {
            (0, 0, 0, 0)
        } else {
            let raw = i128::from(new_remaining).saturating_mul(d_lot);
            let (res, frag) = match self.config.fee_treatment {
                FeeTreatment::RestingFeesIncluded => (
                    i128::from(new_remaining).saturating_mul(per_lot_reserved_cash),
                    i128::from(new_remaining).saturating_mul(per_lot_frag_loss),
                ),
                FeeTreatment::Adr0014 => {
                    let loss_pos = raw.max(0);
                    let fee_res =
                        ceil_scale_i128(initial_fee_reserve, new_remaining, initial_qty_lots)
                            .unwrap_or(initial_fee_reserve);
                    (loss_pos.saturating_add(fee_res), loss_pos)
                }
            };
            let cash_net =
                if self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled {
                    order_cash_signed_cq(
                        cash_quantum,
                        side,
                        new_remaining,
                        limit_price_ticks,
                        lot_size,
                        contract_num,
                        contract_den,
                    )
                    .unwrap_or(0)
                } else {
                    0
                };
            (res, frag, raw, cash_net)
        };

        let new_buyback_cash = if prev_buyback_cash == 0 || new_remaining == 0 {
            0
        } else {
            self.compute_strict_cash_buyback_res(
                cash_quantum,
                new_remaining,
                initial_qty_lots,
                limit_price_ticks,
                lot_size,
                contract_num,
                contract_den,
                per_lot_fee_slack,
                initial_fee_reserve,
            )
            .unwrap_or_else(|_| {
                ceil_scale_i128(prev_buyback_cash, new_remaining, remaining_lots)
                    .unwrap_or(prev_buyback_cash)
            })
            .min(prev_buyback_cash)
        };

        self.apply_live_order_to_line_slot(
            acct_slot,
            line_slot,
            kind,
            side,
            remaining_lots,
            prev_reserved_base,
            prev_frag,
            prev_raw,
            prev_cash_net,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            mark_seq,
            false,
            false,
            false,
        );
        {
            let acct = &mut self.accounts[acct_slot];
            acct.reserved_cash = acct.reserved_cash - prev_reserved_cash + new_reserved_cash;
            acct.reserved_base = acct.reserved_base - prev_reserved_base + new_reserved_base;
            if is_spot_buy {
                acct.spot_res_cash = acct.spot_res_cash - prev_reserved_cash + new_reserved_cash;
            }
            acct.committed_buyback_cash =
                acct.committed_buyback_cash - prev_buyback_cash + new_buyback_cash;
        }
        {
            let ord = &mut self.live_orders[slot];
            ord.remaining_lots = new_remaining;
            ord.order.qty_lots = new_remaining;
            ord.remaining_notional = new_remaining_notional;
            ord.booked_cash_and_fees = booked_cash_and_fees
                .saturating_add(fill_cash_quanta)
                .saturating_add(fee_quanta);
            ord.reserved_cash = new_reserved_cash;
            ord.reserved_base = new_reserved_base;
            ord.frag_loss_quanta = new_frag_loss;
            ord.raw_loss_quanta = new_raw_loss;
            ord.cash_net_quanta = new_cash_net;
            ord.buyback_reserved_cash = new_buyback_cash;
        }
        self.apply_live_order_to_line_slot(
            acct_slot,
            line_slot,
            kind,
            side,
            new_remaining,
            new_reserved_base,
            new_frag_loss,
            new_raw_loss,
            new_cash_net,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            mark_seq,
            true,
            false,
            false,
        );
        let new_spot_res = if is_spot_buy { new_reserved_cash } else { 0 };
        let mut rcursor = self.live_orders[slot].pending_resize_head;
        while let Some(pslot) = rcursor {
            let mut ph = self.pending_holds[pslot];
            rcursor = ph.next_resize_for_live;
            if !ph.active {
                continue;
            }

            let ph_is_spot_buy =
                ph.res_excluded && ph.kind == InstrumentKind::Spot && ph.side == Side::Buy;
            let ph_is_spot_sell = ph.kind == InstrumentKind::Spot && ph.side == Side::Sell;

            let new_d_cash = ph
                .reserved_cash
                .checked_sub(new_reserved_cash)
                .map_or(0, |v| v.max(0));
            let new_d_base = ph.reserved_base.saturating_sub(new_reserved_base);
            let new_d_spot = if ph_is_spot_buy {
                ph.reserved_cash
                    .checked_sub(new_spot_res)
                    .map_or(0, |v| v.max(0))
            } else {
                0
            };
            let new_d_buyback = ph
                .buyback_reserved_cash
                .checked_sub(new_buyback_cash)
                .map_or(0, |v| v.max(0));

            let (new_d_buys, new_d_sells, new_d_frag, new_d_raw, new_d_cb, new_d_cs) =
                if ph_is_spot_buy || ph_is_spot_sell {
                    (0, 0, 0, 0, 0, 0)
                } else {
                    let cand_cash_move = if self.config.fill_subset_semantics
                        == FillSubsetSemantics::AllOrdersFilled
                    {
                        order_cash_signed_cq(
                            cash_quantum,
                            ph.side,
                            ph.qty_lots,
                            ph.limit_price_ticks,
                            ph.lot_size,
                            ph.contract_num,
                            ph.contract_den,
                        )
                        .unwrap_or(0)
                    } else {
                        0
                    };
                    if ph.side == side {
                        let (old_frag_at_cur, old_raw_at_cur) = if new_remaining == 0 {
                            (0, 0)
                        } else if mark_price_ticks == ph.mark_price_ticks
                            && index_price_ticks == ph.index_price_ticks
                        {
                            (new_frag_loss, new_raw_loss)
                        } else if is_spot_buy || is_spot_sell {
                            (0, 0)
                        } else {
                            let d_lot_at_ph = per_lot_mark_delta_and_principal(
                                side,
                                limit_price_ticks,
                                ph.mark_price_ticks,
                                lot_size,
                                contract_num,
                                contract_den,
                                cash_quantum,
                            )
                            .map_or(d_lot, |(dl, _)| dl);
                            let raw_at_ph = i128::from(new_remaining).saturating_mul(d_lot_at_ph);
                            let frag_at_ph = match self.config.fee_treatment {
                                FeeTreatment::Adr0014 => raw_at_ph.max(0),
                                FeeTreatment::RestingFeesIncluded => {
                                    if side == Side::Sell
                                        && self.live_orders[slot].sell_fee_bound
                                            == SellFeeBound::RequiresCertifiedIntervalBound
                                    {
                                        new_frag_loss
                                    } else {
                                        let per_lot_comb =
                                            d_lot_at_ph.saturating_add(per_lot_fee_slack).max(0);
                                        i128::from(new_remaining).saturating_mul(per_lot_comb)
                                    }
                                }
                            };
                            (frag_at_ph, raw_at_ph)
                        };
                        let db = if ph.side == Side::Buy {
                            ph.qty_lots.saturating_sub(new_remaining)
                        } else {
                            0
                        };
                        let ds = if ph.side == Side::Sell {
                            ph.qty_lots.saturating_sub(new_remaining)
                        } else {
                            0
                        };
                        let df = ph
                            .frag_loss_quanta
                            .checked_sub(old_frag_at_cur)
                            .map_or(0, |v| v.max(0));
                        let dr = ph
                            .raw_loss_quanta
                            .max(0)
                            .checked_sub(old_raw_at_cur.max(0))
                            .map_or(0, |v| v.max(0));
                        let (dcb, dcs) = if self.config.fill_subset_semantics
                            == FillSubsetSemantics::AllOrdersFilled
                        {
                            let diff = cand_cash_move.saturating_sub(new_cash_net);
                            match ph.side {
                                Side::Buy => (
                                    if ph.qty_lots > new_remaining {
                                        diff
                                    } else {
                                        diff.min(0)
                                    },
                                    0,
                                ),
                                Side::Sell => (
                                    0,
                                    if ph.qty_lots > new_remaining {
                                        diff
                                    } else {
                                        diff.min(0)
                                    },
                                ),
                            }
                        } else {
                            (0, 0)
                        };
                        (db, ds, df, dr, dcb, dcs)
                    } else {
                        let db = if ph.side == Side::Buy { ph.qty_lots } else { 0 };
                        let ds = if ph.side == Side::Sell {
                            ph.qty_lots
                        } else {
                            0
                        };
                        let (dcb, dcs) = match ph.side {
                            Side::Buy => (cand_cash_move, 0),
                            Side::Sell => (0, cand_cash_move),
                        };
                        (
                            db,
                            ds,
                            ph.frag_loss_quanta,
                            ph.raw_loss_quanta.max(0),
                            dcb,
                            dcs,
                        )
                    }
                };

            {
                let acct = &mut self.accounts[acct_slot];
                acct.pending_reserved_cash =
                    acct.pending_reserved_cash - ph.delta_reserved_cash + new_d_cash;
                acct.pending_reserved_base = acct
                    .pending_reserved_base
                    .saturating_sub(ph.delta_reserved_base)
                    .saturating_add(new_d_base);
                acct.pending_spot_res_cash =
                    acct.pending_spot_res_cash - ph.delta_spot_res_cash + new_d_spot;
                acct.pending_buyback_cash =
                    acct.pending_buyback_cash - ph.delta_buyback_cash + new_d_buyback;
            }
            {
                let l = &mut self.acct_lines[line_slot];
                l.pending_buys = l
                    .pending_buys
                    .saturating_sub(ph.delta_buys)
                    .saturating_add(new_d_buys);
                l.pending_sells = l
                    .pending_sells
                    .saturating_sub(ph.delta_sells)
                    .saturating_add(new_d_sells);
                l.pending_frag_loss = l.pending_frag_loss - ph.delta_frag_loss + new_d_frag;
                l.pending_raw_loss_pos = l.pending_raw_loss_pos - ph.delta_raw_loss_pos + new_d_raw;
                l.pending_cash_buy = l.pending_cash_buy - ph.delta_cash_buy + new_d_cb;
                l.pending_cash_sell = l.pending_cash_sell - ph.delta_cash_sell + new_d_cs;
                l.pending_base = l
                    .pending_base
                    .saturating_sub(ph.delta_reserved_base)
                    .saturating_add(new_d_base);
            }

            let new_extra = ph.order_notional.saturating_sub(new_remaining_notional);
            if ph.in_pending_scope_ledger {
                if new_extra > ph.applied_scope_notional {
                    self.pending_scope_ledger.add_notional(
                        &ph.scope_chain,
                        ph.side,
                        new_extra - ph.applied_scope_notional,
                    );
                } else if new_extra < ph.applied_scope_notional {
                    self.pending_scope_ledger.sub_notional(
                        &ph.scope_chain,
                        ph.side,
                        ph.applied_scope_notional - new_extra,
                    );
                }
                self.pending_scope_ledger.adjust_inst_lots(
                    &ph.scope_chain,
                    instrument_id,
                    ph.delta_buys,
                    ph.delta_sells,
                    new_d_buys,
                    new_d_sells,
                    &mut ph.inst_lots_slots,
                );
            }

            let stored_ph = &mut self.pending_holds[pslot];
            stored_ph.delta_reserved_cash = new_d_cash;
            stored_ph.delta_reserved_base = new_d_base;
            stored_ph.delta_spot_res_cash = new_d_spot;
            stored_ph.delta_buyback_cash = new_d_buyback;
            stored_ph.delta_buys = new_d_buys;
            stored_ph.delta_sells = new_d_sells;
            stored_ph.delta_frag_loss = new_d_frag;
            stored_ph.delta_raw_loss_pos = new_d_raw;
            stored_ph.delta_cash_buy = new_d_cb;
            stored_ph.delta_cash_sell = new_d_cs;
            stored_ph.applied_scope_notional = new_extra;
            stored_ph.inst_lots_slots = ph.inst_lots_slots;
        }
        self.update_line_cached_req(acct_slot, line_slot);

        self.scope_orders.record_fill_order(
            &scope_chain,
            instrument_id,
            side,
            filled,
            filled_notional,
        );
    }

    fn on_fill_at(
        &mut self,
        order_id: OrderId,
        filled_lots: u64,
        fill_cash_quanta: i128,
        fee_quanta: i128,
        fill_time: TimestampNs,
    ) {
        self.set_open_interest_fill_time(Some(fill_time));
        self.on_fill(order_id, filled_lots, fill_cash_quanta, fee_quanta);
        self.set_open_interest_fill_time(None);
    }

    fn release(&mut self, order_id: OrderId) {
        let Some(slot) = self.remove_order_slot(order_id) else {
            return;
        };
        let (
            active,
            acct_slot,
            line_slot,
            scope_chain,
            instrument_id,
            kind,
            side,
            remaining_lots,
            remaining_notional,
            reserved_cash,
            reserved_base,
            frag_loss_quanta,
            raw_loss_quanta,
            cash_net_quanta,
            res_excluded,
            buyback_reserved_cash,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            mark_seq,
            pending_resize_head,
            prev_in_line,
            next_in_line,
        ) = {
            let o = &self.live_orders[slot];
            (
                o.active,
                o.acct_slot,
                o.line_slot,
                o.scope_chain,
                o.order.instrument_id,
                o.order.kind,
                o.order.side,
                o.remaining_lots,
                o.remaining_notional,
                o.reserved_cash,
                o.reserved_base,
                o.frag_loss_quanta,
                o.raw_loss_quanta,
                o.cash_net_quanta,
                o.res_excluded,
                o.buyback_reserved_cash,
                o.order.mark_price_ticks,
                o.order.index_price_ticks,
                o.order.lot_size,
                o.order.contract_num,
                o.order.contract_den,
                o.mark_seq,
                o.pending_resize_head,
                o.prev_in_line,
                o.next_in_line,
            )
        };
        if !active {
            return;
        }
        let mut rcursor = pending_resize_head;
        while let Some(pslot) = rcursor {
            let (next_r, ph_active, ph_in_ledger, ph_applied, ph_side, ph_chain) = {
                let ph = &self.pending_holds[pslot];
                (
                    ph.next_resize_for_live,
                    ph.active,
                    ph.in_pending_scope_ledger,
                    ph.applied_scope_notional,
                    ph.side,
                    ph.scope_chain,
                )
            };
            rcursor = next_r;
            if ph_active && ph_in_ledger && ph_applied > 0 {
                self.pending_scope_ledger
                    .sub_notional(&ph_chain, ph_side, ph_applied);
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
            ord.buyback_reserved_cash = 0;
            ord.prev_in_line = None;
            ord.next_in_line = None;
        }

        if let Some(prev_s) = prev_in_line {
            self.live_orders[prev_s].next_in_line = next_in_line;
        } else {
            self.acct_lines[line_slot].head_order_in_line = next_in_line;
        }
        if let Some(next_s) = next_in_line {
            self.live_orders[next_s].prev_in_line = prev_in_line;
        }

        self.apply_live_order_to_line_slot(
            acct_slot,
            line_slot,
            kind,
            side,
            remaining_lots,
            reserved_base,
            frag_loss_quanta,
            raw_loss_quanta,
            cash_net_quanta,
            mark_price_ticks,
            index_price_ticks,
            lot_size,
            contract_num,
            contract_den,
            mark_seq,
            false,
            true,
            true,
        );
        {
            let acct = &mut self.accounts[acct_slot];
            acct.reserved_cash -= reserved_cash;
            acct.reserved_base -= reserved_base;
            if res_excluded && kind == InstrumentKind::Spot && side == Side::Buy {
                acct.spot_res_cash -= reserved_cash;
            }
            acct.committed_buyback_cash -= buyback_reserved_cash;
        }

        self.scope_orders.record_release_order(
            &scope_chain,
            instrument_id,
            side,
            remaining_lots,
            remaining_notional,
        );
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
            None,
            None,
        )
    }
}
