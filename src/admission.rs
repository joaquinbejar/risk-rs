//! Transactional admission gate (`reserve / resize / commit / rollback / release`),
//! move-only [`AdmissionHold`], single-mint [`PrivilegedCap`], `PendingCancel` invariant,
//! and short-option buyback policies (ADR 0003 & ADR 0004).
//!
//! Uses `O(1)` open-addressing hash tables (zero `HashMap`, zero allocations for
//! arbitrary `OrderId`/`AccountId`/`InstrumentId` within capacity), intrusive
//! per-account order/pending/line lists, `free_slots` slab allocators, and cached
//! per-instrument line aggregates for `O(1)` incremental admission (**I10**).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::gate::{HierarchicalGate, is_per_instrument_reducing};
use crate::incremental::{
    LinearTierTable, compute_order_risk_terms, per_lot_mark_delta_and_principal,
};
use crate::limits::{CompiledScopeRule, ScopeOrderLedger, compute_order_notional_with_ref};
use crate::traits::{
    AccountExposureView, FeeModel, MarginOracle, MarginQuery, PriceSource, RestingOrderExposure,
    ScopeExposureView, quantize_fee_quanta,
};
use crate::types::{
    AccountId, FeeTreatment, FillSubsetSemantics, InstrumentId, InstrumentKind, KillSwitchMode,
    NewOrderInput, OptionBuybackPolicy, OrderId, OrderShape, PositionEntry, PrivilegedOrigin,
    ReferenceQuote, RejectReason, RiskContext, RiskError, ScopeKey, SellFeeBound, Side, StrategyId,
    StrictCashDefaultPolicy, TimestampNs, UnderlyingId, VenueId,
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

impl SlotKey for (u8, u64, u64) {
    #[inline]
    fn hash_u64(self) -> u64 {
        mix_u64(
            self.1
                ^ mix_u64(self.2).rotate_left(17)
                ^ u64::from(self.0).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        )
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
    fn rehash_to(&mut self, new_cap: usize) {
        let cap = new_cap.max(64).next_power_of_two();
        let mask = cap - 1;
        let mut new_entries = vec![None; cap];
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

    #[cold]
    fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        self.rehash_to(new_cap);
    }

    fn reserve(&mut self, total_expected: usize) {
        let needed_cap = total_expected.max(16).saturating_mul(4).next_power_of_two();
        if needed_cap > self.entries.len() {
            self.rehash_to(needed_cap);
        }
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

/// Process-local, gate-bound recovery token returned by [`AdmissionHold::token`],
/// [`AdmissionGate::rebind_token`], or [`AdmissionGate::rebind_replay_token`].
///
/// Pairs the issuing process-local [`AdmissionGate::gate_id`] with a pure history-only
/// `raw_token` encoding `(slot_gen << 24) | pslot`. Keeping `gate_id` in its own
/// 64-bit field prevents cross-gate token collisions across any gate IDs or mint
/// counts (#92).
///
/// `HoldToken` fields are private, `HoldToken` does not implement `Deserialize`, and
/// `HoldToken::from_parts` is `pub(crate)` so external callers cannot construct a raw
/// `HoldToken` directly and can only obtain one from an [`AdmissionHold`] or an
/// [`AdmissionGate`] rebind method ([`AdmissionGate::rebind_token`] or
/// [`AdmissionGate::rebind_replay_token`]).
///
/// However, [`ReplayToken::from_parts`] (and [`ReplayToken`]'s `Deserialize` impl under
/// the `serde` feature) is intentionally public so hosts can persist and reconstruct
/// durable journal entries. Therefore [`AdmissionGateConfig::logical_gate_id`] binding
/// guards against misrouted journal entries and accidental cross-gate replays rather than
/// adversarial callers that deliberately construct or relabel a [`ReplayToken`] (#110).
///
/// ```compile_fail
/// use risk_rs::HoldToken;
/// let _forged = HoldToken::from_parts(1, 0x100_0000);
/// ```
///
/// ```compile_fail
/// use risk_rs::HoldToken;
/// let _forged = HoldToken { gate_id: 1, raw_token: 0x100_0000 };
/// ```
///
/// `HoldToken` is strictly process-local and non-persistent (`gate_id` is assigned from
/// a process-global counter); for durable journals and cross-process replay, use
/// [`ReplayToken`] returned by [`AdmissionHold::replay_token`] (#110).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HoldToken {
    gate_id: u64,
    raw_token: u64,
}

impl HoldToken {
    /// Constructs a [`HoldToken`] from its issuing gate identifier and raw slot-generation token.
    #[must_use]
    pub(crate) const fn from_parts(gate_id: u64, raw_token: u64) -> Self {
        Self { gate_id, raw_token }
    }

    /// Identifier of the [`AdmissionGate`] instance that minted this token.
    #[must_use]
    pub const fn gate_id(self) -> u64 {
        self.gate_id
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token without `gate_id` mixing.
    #[must_use]
    pub const fn raw_token(self) -> u64 {
        self.raw_token
    }
}

/// Durable, deterministically replayable recovery token returned by
/// [`AdmissionHold::replay_token`].
///
/// Pairs an optional host-supplied [`AdmissionGateConfig::logical_gate_id`] with the
/// pure history-only `raw_token` encoding `(slot_gen << 24) | pslot`. Unlike
/// process-local [`HoldToken`], `ReplayToken` carries no process-global counter and
/// supports serialization for deterministic cross-process journal replay via
/// [`AdmissionGate::rollback_replay_token`] and
/// [`AdmissionGate::rebind_replay_token`] (#110).
///
/// # Logical Gate Binding
///
/// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate accepts
/// every other unbound gate's `ReplayToken` and raw token (matching on `None == None`
/// and slot generation). Setting `logical_gate_id: Some(id)` enforces logical gate
/// binding across all rollback and rebind APIs
/// ([`AdmissionGate::rollback_replay_token`], [`AdmissionGate::rebind_replay_token`],
/// [`AdmissionGate::rollback_replayed_token`], and [`AdmissionGate::rebind_token`]).
///
/// [`ReplayToken::from_parts`] (and `ReplayToken`'s `Deserialize` impl under the `serde`
/// feature) is intentionally public so hosts can persist and reconstruct durable journal
/// entries, whereas `HoldToken::from_parts` is `pub(crate)` so external callers cannot
/// construct a raw [`HoldToken`] directly. Therefore
/// [`AdmissionGateConfig::logical_gate_id`] binding guards against misrouted journal
/// entries and accidental cross-gate replays rather than adversarial callers that
/// deliberately construct or relabel a `ReplayToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplayToken {
    logical_gate_id: Option<u64>,
    raw_token: u64,
}

impl ReplayToken {
    /// Constructs a [`ReplayToken`] from an optional logical gate identifier and raw
    /// slot-generation token.
    #[must_use]
    pub const fn from_parts(logical_gate_id: Option<u64>, raw_token: u64) -> Self {
        Self {
            logical_gate_id,
            raw_token,
        }
    }

    /// Optional deterministic logical gate identifier configured on the issuing
    /// [`AdmissionGate`].
    #[must_use]
    pub const fn logical_gate_id(self) -> Option<u64> {
        self.logical_gate_id
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token without process-local
    /// `gate_id` mixing.
    #[must_use]
    pub const fn raw_token(self) -> u64 {
        self.raw_token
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
    gate_id: u64,
    logical_gate_id: Option<u64>,
    token: u64,
    pending_slot: usize,
    account: AccountId,
    acct_slot: usize,
    instrument: InstrumentId,
    line_slot: usize,
    scope_chain: [ScopeKey; 6],
    order: NewOrderInput,
    reserved_cash: i128,
    reserved_base: u128,
    res_excluded: bool,
    per_lot_reserved_cash: i128,
    per_lot_fee_slack: i128,
    sell_fee_bound: SellFeeBound,
    fee_reserve_ceiling: i128,
    order_notional: u128,
    buyback_reserved_cash: i128,
    is_resize: bool,
    replaces_order: Option<OrderId>,
}

impl AdmissionHold {
    /// Identifier of the [`AdmissionGate`] instance that issued this hold.
    #[must_use]
    pub const fn gate_id(&self) -> u64 {
        self.gate_id
    }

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

    /// Gate-bound process-local recovery token identifier for [`AdmissionGate::rollback_token`].
    #[must_use]
    pub const fn token(&self) -> HoldToken {
        HoldToken {
            gate_id: self.gate_id,
            raw_token: self.token,
        }
    }

    /// Durable, deterministically replayable recovery token for
    /// [`AdmissionGate::rollback_replay_token`] (#110).
    #[must_use]
    pub const fn replay_token(&self) -> ReplayToken {
        ReplayToken {
            logical_gate_id: self.logical_gate_id,
            raw_token: self.token,
        }
    }

    /// Pure history-only `(slot_gen << 24) | pslot` raw token for unbound single-gate
    /// replica replay via [`AdmissionGate::rollback_replayed_token`] or
    /// [`AdmissionGate::rebind_token`].
    ///
    /// Multi-gate hosts should configure [`AdmissionGateConfig::logical_gate_id`] and
    /// use [`AdmissionHold::replay_token`] instead (#110).
    #[must_use]
    pub const fn raw_token(&self) -> u64 {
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
/// strictly by [`AdmissionGate::new`] (or transferred to a clone via
/// [`AdmissionGate::clone_with_cap`], Claude R3-2, ADR 0004 §2).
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
    /// Optional host-supplied deterministic logical gate identifier for cross-process
    /// journal replay via [`ReplayToken`] (#110).
    ///
    /// Without `logical_gate_id` (`None`, the default), every unbound gate accepts every
    /// other unbound gate's [`ReplayToken`] and raw token (because `None == None` and raw
    /// slot-generation tokens start at `(1 << 24) | 0` on every gate).
    ///
    /// Setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs: [`AdmissionHold::replay_token`] stamps `Some(id)`,
    /// [`AdmissionGate::rollback_replay_token`] and
    /// [`AdmissionGate::rebind_replay_token`] verify `token.logical_gate_id() == Some(id)`
    /// before settling or rebinding, and the unbound raw-token APIs
    /// ([`AdmissionGate::rollback_replayed_token`] and [`AdmissionGate::rebind_token`])
    /// refuse all calls (`false` / `None`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub logical_gate_id: Option<u64>,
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
            logical_gate_id: None,
        }
    }
}

impl AdmissionGateConfig {
    /// Creates a default configuration pre-sized for `initial_order_capacity` concurrent
    /// live orders, accounts, instrument lines, and pending holds (**I10**).
    #[must_use]
    pub const fn with_capacities(initial_order_capacity: usize) -> Self {
        Self {
            fill_subset_semantics: FillSubsetSemantics::WorstCaseFillSubset,
            fee_treatment: FeeTreatment::RestingFeesIncluded,
            option_buyback_policy: OptionBuybackPolicy::CollateralDelta,
            cash_quantum: 1,
            enable_privileged_cap: true,
            initial_order_capacity,
            logical_gate_id: None,
        }
    }

    /// Builder helper setting `initial_order_capacity` on this configuration.
    #[must_use]
    pub const fn with_initial_order_capacity(mut self, initial_order_capacity: usize) -> Self {
        self.initial_order_capacity = initial_order_capacity;
        self
    }

    /// Builder helper setting an explicit deterministic `logical_gate_id` on this configuration.
    #[must_use]
    pub const fn with_logical_gate_id(mut self, logical_gate_id: u64) -> Self {
        self.logical_gate_id = Some(logical_gate_id);
        self
    }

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

/// Internal live committed order tracked in an intrusive per-line doubly-linked list until `release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveOrder {
    order_id: OrderId,
    account: AccountId,
    acct_slot: usize,
    line_slot: usize,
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
    buyback_reserved_cash: i128,
    booked_cash_and_fees: i128,
    initial_reserved_total: i128,
    mark_seq: u64,
    pending_cancel: bool,
    pending_resize_head: Option<usize>,
    active: bool,
    prev_in_line: Option<usize>,
    next_in_line: Option<usize>,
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
    next_gen: u64,
    account: AccountId,
    acct_slot: usize,
    instrument: InstrumentId,
    line_slot: usize,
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
    buyback_reserved_cash: i128,
    replaces_order: Option<OrderId>,
    delta_open_orders: u32,
    reserved_cash: i128,
    reserved_base: u128,
    delta_reserved_cash: i128,
    delta_reserved_base: u128,
    delta_spot_res_cash: i128,
    delta_buyback_cash: i128,
    delta_buys: u64,
    delta_sells: u64,
    delta_frag_loss: i128,
    delta_raw_loss_pos: i128,
    delta_cash_buy: i128,
    delta_cash_sell: i128,
    mark_seq: u64,
    applied_scope_notional: u128,
    inst_lots_slots: [usize; 6],
    in_pending_scope_ledger: bool,
    active: bool,
    prev_in_line: Option<usize>,
    next_in_line: Option<usize>,
    prev_resize_for_live: Option<usize>,
    next_resize_for_live: Option<usize>,
    linked_live_slot: Option<usize>,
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

#[inline]
const fn scope_key_parts(scope: ScopeKey) -> (u8, u64) {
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
struct PendingScopeLedger {
    global: PendingScopeStats,
    venues: Vec<PendingScopeStats>,
    accounts: Vec<PendingScopeStats>,
    strategies: Vec<PendingScopeStats>,
    underlyings: Vec<PendingScopeStats>,
    instruments: Vec<PendingScopeStats>,
    sparse_stats: Vec<PendingScopeStats>,
    sparse_stats_map: SlotHashTable<(u64, u64)>,
    global_inst: Vec<PendingScopeInstLots>,
    instruments_inst: Vec<PendingScopeInstLots>,
    inst_lots_vec: Vec<PendingScopeInstLots>,
    inst_lots_map: SlotHashTable<(u8, u64, u64)>,
}

impl PendingScopeLedger {
    fn with_capacity(sparse_scopes: usize, inst_lots_cap: usize) -> Self {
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

    fn reserve(&mut self, additional_sparse_scopes: usize, additional_inst_lots: usize) {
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
        let (tag, id) = scope_key_parts(scope);
        self.sparse_stats_map
            .get((u64::from(tag), id))
            .map(|slot| &self.sparse_stats[slot])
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
        let (tag, id) = scope_key_parts(scope);
        self.inst_lots_map
            .get((tag, id, instrument.0))
            .map(|slot| &self.inst_lots_vec[slot])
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
                        if let Ok(idx) = usize::try_from(instrument.0) {
                            if idx < DENSE_LIMIT {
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
                    }
                    ScopeKey::Instrument(id) if id == instrument => {
                        if let Ok(idx) = usize::try_from(id.0) {
                            if idx < DENSE_LIMIT {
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
    fn sub_pending(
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

    #[allow(clippy::too_many_arguments)]
    fn adjust_inst_lots(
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
                    if let Ok(idx) = usize::try_from(instrument.0) {
                        if idx < DENSE_LIMIT {
                            if idx >= self.global_inst.len() {
                                self.global_inst
                                    .resize(idx + 1, PendingScopeInstLots::default());
                            }
                            let e = &mut self.global_inst[idx];
                            e.buy_lots =
                                e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
                            e.sell_lots = e
                                .sell_lots
                                .saturating_sub(old_sells)
                                .saturating_add(new_sells);
                            continue;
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
                            let e = &mut self.instruments_inst[idx];
                            e.buy_lots =
                                e.buy_lots.saturating_sub(old_buys).saturating_add(new_buys);
                            e.sell_lots = e
                                .sell_lots
                                .saturating_sub(old_sells)
                                .saturating_add(new_sells);
                            continue;
                        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AccountAdmissionState {
    account: AccountId,
    reserved_cash: i128,
    reserved_base: u128,
    spot_res_cash: i128,
    committed_buyback_cash: i128,
    pending_reserved_cash: i128,
    pending_reserved_base: u128,
    pending_spot_res_cash: i128,
    pending_buyback_cash: i128,
    pending_open_orders: u32,
    head_line: Option<usize>,
    head_dirty_line: Option<usize>,
    last_line: Option<(InstrumentId, usize)>,
    cached_total_req: i128,
    cached_total_valid: bool,
    non_zero_pos_count: usize,
    eval_gen: u64,
    last_positions_version: Option<u64>,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AcctLineState {
    account: AccountId,
    acct_slot: usize,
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
    pos_only_req: i128,
    pos_only_req_valid: bool,
    last_seen_gen: u64,
    last_host_pos_mark: u128,
    last_host_pos_index: u128,
    last_mark_seq: u64,
    head_order_in_line: Option<usize>,
    head_pending_in_line: Option<usize>,
    prev_line: Option<usize>,
    next_line: Option<usize>,
    prev_in_inst: Option<usize>,
    next_in_inst: Option<usize>,
    inst_watch: InstWatchState,
    mark_dirty: bool,
    prev_dirty_line: Option<usize>,
    next_dirty_line: Option<usize>,
    pre_registered: bool,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum InstWatchState {
    #[default]
    Unlinked,
    Clean,
    Dirty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MarkEntry {
    mark_price_ticks: u128,
    index_price_ticks: u128,
    seq: u64,
    set: bool,
    clean_head_line: Option<usize>,
    dirty_head_line: Option<usize>,
}

const DEFAULT_RULE_CACHE_SETS: usize = 512;
const RULE_CACHE_WAYS: usize = 4;
const DEFAULT_RULE_CACHE_BODY_CAP: usize = 64;
const RULE_BODY_NOOP: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
#[repr(C)]
struct RuleCacheTag {
    ctx: RiskContext,
    cache_gen: u64,
    epoch: u64,
    body_idx: u32,
    valid: u8,
}

const _: () = assert!(core::mem::size_of::<RuleCacheTag>() <= 64);

impl Default for RuleCacheTag {
    fn default() -> Self {
        Self {
            ctx: RiskContext {
                venue: VenueId(0),
                account: AccountId(0),
                strategy: StrategyId(0),
                underlying: UnderlyingId(0),
                instrument: InstrumentId(0),
            },
            cache_gen: 0,
            epoch: 0,
            body_idx: RULE_BODY_NOOP,
            valid: 0,
        }
    }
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

    /// Reserves collateral/limits for a candidate new order, skipping the host
    /// `open_positions` sweep when `positions_version` matches the last synced version.
    ///
    /// Default implementation forwards to [`AdmissionEngine::reserve`].
    #[allow(clippy::too_many_arguments)]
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
        _positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.reserve(
            ctx,
            order,
            account_exposure,
            scope_exposure,
            fee_model,
            oracle,
            quote,
            now,
        )
    }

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

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`,
    /// skipping the host `open_positions` sweep when `positions_version` matches the
    /// last synced version.
    ///
    /// Default implementation forwards to [`AdmissionEngine::resize`].
    #[allow(clippy::too_many_arguments)]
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
        _positions_version: u64,
    ) -> Result<AdmissionHold, RejectReason> {
        self.resize(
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
        )
    }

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
    gate_id: u64,
    config: AdmissionGateConfig,
    tier_table: LinearTierTable,
    hierarchy: HierarchicalGate,
    scope_orders: ScopeOrderLedger,
    pending_scope_ledger: PendingScopeLedger,
    accounts: Vec<AccountAdmissionState>,
    account_map: SlotHashTable<u64>,
    last_acct: Option<(AccountId, usize)>,
    live_orders: Vec<LiveOrder>,
    free_slots: Vec<usize>,
    dense_order_slots: Vec<Option<usize>>,
    order_map: SlotHashTable<u64>,
    pending_holds: Vec<PendingHold>,
    free_pending_slots: Vec<usize>,
    active_pending_count: usize,
    unflushed_pending_slot: Option<usize>,
    acct_lines: Vec<AcctLineState>,
    free_line_slots: Vec<usize>,
    line_map: SlotHashTable<(u64, u64)>,
    dense_marks: Vec<MarkEntry>,
    sparse_marks: Vec<MarkEntry>,
    sparse_mark_map: SlotHashTable<u64>,
    next_mark_seq: u64,
    resting_scratch: Vec<RestingOrderExposure>,
    rule_cache_tags: Vec<RuleCacheTag>,
    rule_cache_lru: Vec<u8>,
    rule_cache_mask: usize,
    rule_cache_bodies: Vec<CompiledScopeRule>,
    rule_cache_bodies_len: usize,
    rule_cache_free_bodies: Vec<u32>,
    rule_cache_generation: u64,
    rule_cache_body_epoch: u64,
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
            tier_table: self.tier_table.clone(),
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
            tier_table,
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
    fn get_account_slot(&self, account: AccountId) -> Option<usize> {
        if let Some((cached_id, slot)) = self.last_acct {
            if cached_id == account {
                return Some(slot);
            }
        }
        self.account_map.get(account.0)
    }

    #[inline]
    fn get_or_create_account_slot(&mut self, account: AccountId) -> usize {
        if let Some((cached_id, slot)) = self.last_acct {
            if cached_id == account {
                return slot;
            }
        }
        if let Some(slot) = self.account_map.get(account.0) {
            self.last_acct = Some((account, slot));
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
        self.last_acct = Some((account, slot));
        slot
    }

    #[inline]
    fn get_line_slot_for_acct(&self, acct_slot: usize, instrument: InstrumentId) -> Option<usize> {
        if let Some((cached_inst, ls)) = self.accounts[acct_slot].last_line {
            if cached_inst == instrument {
                return Some(ls);
            }
        }
        let account = self.accounts[acct_slot].account;
        self.line_map.get((account.0, instrument.0))
    }

    #[inline]
    fn get_line_slot(&self, account: AccountId, instrument: InstrumentId) -> Option<usize> {
        self.line_map.get((account.0, instrument.0))
    }

    #[inline]
    const fn is_line_non_empty(l: &AcctLineState) -> bool {
        l.pos_lots != 0
            || l.live_order_count != 0
            || l.pending_order_count != 0
            || l.committed_base != 0
            || l.pending_base != 0
    }

    #[inline]
    fn get_or_create_mark_entry_mut(&mut self, instrument: InstrumentId) -> &mut MarkEntry {
        if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                return &mut self.dense_marks[u];
            }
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
    fn get_mark_entry_mut(&mut self, instrument: InstrumentId) -> Option<&mut MarkEntry> {
        if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                return Some(&mut self.dense_marks[u]);
            }
        }
        self.sparse_mark_map
            .get(instrument.0)
            .map(|slot| &mut self.sparse_marks[slot])
    }

    #[inline]
    fn unlink_line_from_inst(&mut self, line_slot: usize) {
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
    fn link_line_to_inst(&mut self, line_slot: usize, dirty: bool) {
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
    fn sync_line_inst_watch(&mut self, line_slot: usize) {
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
        if let Some((cached_inst, ls)) = self.accounts[acct_slot].last_line {
            if cached_inst == instrument {
                return ls;
            }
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
    fn mark_line_dirty_acct_only(&mut self, acct_slot: usize, line_slot: usize) {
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
    fn mark_line_dirty(&mut self, acct_slot: usize, line_slot: usize) {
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
    fn clear_line_dirty(&mut self, acct_slot: usize, line_slot: usize) {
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
    fn maybe_free_line(&mut self, acct_slot: usize, line_slot: usize) {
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
        let acct_slot = self.get_or_create_account_slot(account);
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
        let acct_slot = self.get_or_create_account_slot(account);
        if instruments.is_empty() {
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
        let _ = self.get_or_create_account_slot(account);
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
    fn get_mark(&self, instrument: InstrumentId) -> Option<&MarkEntry> {
        if let Ok(u) = usize::try_from(instrument.0) {
            if u < DENSE_LIMIT {
                let entry = &self.dense_marks[u];
                return entry.set.then_some(entry);
            }
        }
        self.sparse_mark_map
            .get(instrument.0)
            .map(|slot| &self.sparse_marks[slot])
            .filter(|e| e.set)
    }

    #[inline]
    fn get_mark_copy(&self, instrument: InstrumentId) -> Option<MarkEntry> {
        self.get_mark(instrument).copied()
    }

    #[inline]
    fn record_mark(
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
    fn record_sparse_mark(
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
        if let Ok(u) = usize::try_from(order_id.0) {
            if u < DENSE_LIMIT {
                return self.dense_order_slots[u];
            }
        }
        self.order_map.get(order_id.0)
    }

    #[inline]
    fn insert_order_slot(&mut self, order_id: OrderId, slot: usize) {
        if let Ok(u) = usize::try_from(order_id.0) {
            if u < DENSE_LIMIT {
                self.dense_order_slots[u] = Some(slot);
                return;
            }
        }
        self.order_map.insert(order_id.0, slot);
    }

    #[inline]
    fn remove_order_slot(&mut self, order_id: OrderId) -> Option<usize> {
        if let Ok(u) = usize::try_from(order_id.0) {
            if u < DENSE_LIMIT {
                return self.dense_order_slots[u].take();
            }
        }
        self.order_map.remove(order_id.0)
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
    /// `order_id` is already live (unless `hold` is an in-place resize of `order_id`),
    /// if `hold` belongs to a different [`AdmissionGate`] (#46), or if the target order
    /// of a resize is no longer active (#47).
    ///
    /// # Errors
    /// Returns [`RejectReason::InvalidState`] on foreign gate hold, duplicate live
    /// `order_id`, or missing/inactive target order during a resize.
    pub fn try_commit(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<(), RejectReason> {
        match self.try_commit_or_return(hold, order_id) {
            Ok(()) => Ok(()),
            Err((hold_opt, reason)) => {
                if let Some(foreign_hold) = hold_opt {
                    core::mem::forget(foreign_hold);
                }
                Err(reason)
            }
        }
    }

    /// Commits a settled [`AdmissionHold`] into resting state under `order_id`,
    /// returning `Err((Some(hold), RejectReason::InvalidState))` untouched if `hold`
    /// belongs to a different [`AdmissionGate`] (#70), or rolling back `hold` on `self`
    /// and returning `Err((None, RejectReason::InvalidState))` if `hold` is stale, its
    /// resize target is inactive, or `order_id` is already live.
    ///
    /// # Errors
    /// Returns `(Some(hold), RejectReason::InvalidState)` on foreign gate mismatch, or
    /// `(None, RejectReason::InvalidState)` on same-gate state validation errors.
    #[allow(clippy::result_large_err)]
    pub fn try_commit_or_return(
        &mut self,
        hold: AdmissionHold,
        order_id: OrderId,
    ) -> Result<(), (Option<AdmissionHold>, RejectReason)> {
        if hold.gate_id != self.gate_id {
            return Err((Some(hold), RejectReason::InvalidState));
        }
        let pslot = hold.pending_slot;
        let is_valid_pending = self
            .pending_holds
            .get(pslot)
            .is_some_and(|p| p.active && p.token == hold.token);
        if !is_valid_pending {
            core::mem::forget(hold);
            return Err((None, RejectReason::InvalidState));
        }
        if let Some(target_id) = hold.replaces_order {
            let linked_slot = self.pending_holds[pslot].linked_live_slot;
            let target_ok = self
                .find_slot(target_id)
                .is_some_and(|s| self.live_orders[s].active && linked_slot == Some(s));
            if !target_ok {
                self.rollback(hold);
                return Err((None, RejectReason::InvalidState));
            }
        }
        if hold.replaces_order != Some(order_id) && self.find_slot(order_id).is_some() {
            self.rollback(hold);
            return Err((None, RejectReason::InvalidState));
        }
        self.commit(hold, order_id);
        Ok(())
    }

    /// Rolls back an unsettled [`AdmissionHold`] if it belongs to this [`AdmissionGate`],
    /// returning `Err((hold, RejectReason::InvalidState))` untouched on foreign `gate_id`
    /// mismatch (#70).
    ///
    /// # Errors
    /// Returns `(hold, RejectReason::InvalidState)` when `hold` was issued by a different gate.
    #[allow(clippy::result_large_err)]
    pub fn try_rollback(
        &mut self,
        hold: AdmissionHold,
    ) -> Result<(), (AdmissionHold, RejectReason)> {
        if hold.gate_id != self.gate_id {
            return Err((hold, RejectReason::InvalidState));
        }
        self.rollback(hold);
        Ok(())
    }

    /// Rolls back an unsettled pending hold on this [`AdmissionGate`] identified by its
    /// process-local [`HoldToken`], returning `true` if a matching active pending hold on
    /// this gate was found and settled (`O(1)` via self-locating gate-bound token;
    /// **I10**: 0 heap allocations, #70, #78, #92, #94, #110).
    ///
    /// Returns `false` immediately without touching local holds when `token.gate_id()`
    /// does not match `self.gate_id()`.
    ///
    /// Because `HoldToken::from_parts` is `pub(crate)` (and [`HoldToken`] fields are
    /// private without a `Deserialize` impl), external callers cannot construct a raw
    /// [`HoldToken`] directly and must obtain one from [`AdmissionHold::token`],
    /// [`AdmissionGate::rebind_token`], or [`AdmissionGate::rebind_replay_token`].
    /// Meanwhile, [`ReplayToken::from_parts`] (and [`ReplayToken`]'s `Deserialize` impl
    /// under `serde`) is intentionally public so hosts can persist and reconstruct durable
    /// journal entries; therefore [`AdmissionGateConfig::logical_gate_id`] binding guards
    /// against misrouted journal entries and accidental cross-gate replays rather than
    /// adversarial callers that deliberately construct or relabel a [`ReplayToken`] (#110).
    pub fn rollback_token(&mut self, token: HoldToken) -> bool {
        if token.gate_id != self.gate_id {
            return false;
        }
        self.rollback_raw_token_inner(token.raw_token)
    }

    /// Rolls back an unsettled pending hold on this [`AdmissionGate`] identified by its
    /// durable [`ReplayToken`], returning `true` if a matching active pending hold on this
    /// gate was found and settled (`O(1)`, zero heap allocations, #110).
    ///
    /// Checks `token.logical_gate_id() == self.config.logical_gate_id` **first** before
    /// inspecting any pending slot, returning `false` immediately on logical gate mismatch.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token (`None == None`),
    /// whereas setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs. Because [`ReplayToken::from_parts`] (and
    /// [`ReplayToken`]'s `Deserialize` impl under `serde`) is intentionally public so
    /// hosts can persist and reconstruct durable journal entries (unlike
    /// `HoldToken::from_parts`, which is `pub(crate)`), this binding guards against
    /// misrouted journal entries and accidental cross-gate replays rather than adversarial
    /// callers that deliberately construct or relabel a [`ReplayToken`].
    pub fn rollback_replay_token(&mut self, token: ReplayToken) -> bool {
        if token.logical_gate_id != self.config.logical_gate_id {
            return false;
        }
        self.rollback_raw_token_inner(token.raw_token)
    }

    /// Rolls back an unsettled pending hold on an **unbound single-gate replica** using a
    /// pure history-only `raw_token` (`(slot_gen << 24) | pslot`) (#110).
    ///
    /// Returns `false` immediately whenever [`AdmissionGateConfig::logical_gate_id`] is
    /// `Some(_)`, enforcing logical gate binding across all rollback and rebind APIs.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token; multi-gate hosts
    /// should configure [`AdmissionGateConfig::logical_gate_id`] and use [`ReplayToken`]
    /// with [`AdmissionGate::rollback_replay_token`] or
    /// [`AdmissionGate::rebind_replay_token`].
    pub fn rollback_replayed_token(&mut self, raw_token: u64) -> bool {
        if self.config.logical_gate_id.is_some() {
            return false;
        }
        self.rollback_raw_token_inner(raw_token)
    }

    #[inline]
    fn rollback_raw_token_inner(&mut self, raw_token: u64) -> bool {
        let pslot = (raw_token & 0x00FF_FFFF) as usize;
        if !self
            .pending_holds
            .get(pslot)
            .is_some_and(|p| p.active && p.token == raw_token)
        {
            return false;
        }
        self.settle_pending_hold(pslot, raw_token, true, true)
    }

    /// Binds an unbound replayed `raw_token` to this gate's process-local `gate_id` so it
    /// can be passed to [`AdmissionGate::rollback_token`] (#110).
    ///
    /// Returns `None` immediately whenever [`AdmissionGateConfig::logical_gate_id`] is
    /// `Some(_)`, and returns `Some(HoldToken::from_parts(self.gate_id, raw_token))`
    /// only when `self.config.logical_gate_id` is `None`.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token; multi-gate hosts
    /// should configure [`AdmissionGateConfig::logical_gate_id`] and use [`ReplayToken`]
    /// with [`AdmissionGate::rollback_replay_token`] or
    /// [`AdmissionGate::rebind_replay_token`].
    #[must_use]
    pub const fn rebind_token(&self, raw_token: u64) -> Option<HoldToken> {
        if self.config.logical_gate_id.is_some() {
            return None;
        }
        Some(HoldToken::from_parts(self.gate_id, raw_token))
    }

    /// Binds a durable [`ReplayToken`] to this gate's process-local `gate_id` so it can
    /// be passed to [`AdmissionGate::rollback_token`], verifying logical gate binding
    /// (#110).
    ///
    /// Checks `token.logical_gate_id() == self.config.logical_gate_id` **first**; returns
    /// `Some(HoldToken::from_parts(self.gate_id, token.raw_token()))` on match, else
    /// `None`.
    ///
    /// Without [`AdmissionGateConfig::logical_gate_id`] (`None`), every unbound gate
    /// accepts every other unbound gate's [`ReplayToken`] and raw token (`None == None`),
    /// whereas setting `logical_gate_id: Some(id)` enforces logical gate binding across all
    /// rollback and rebind APIs. Because [`ReplayToken::from_parts`] (and
    /// [`ReplayToken`]'s `Deserialize` impl under `serde`) is intentionally public so
    /// hosts can persist and reconstruct durable journal entries (unlike
    /// `HoldToken::from_parts`, which is `pub(crate)`), this binding guards against
    /// misrouted journal entries and accidental cross-gate replays rather than adversarial
    /// callers that deliberately construct or relabel a [`ReplayToken`].
    #[must_use]
    pub const fn rebind_replay_token(&self, token: ReplayToken) -> Option<HoldToken> {
        let matches = match (self.config.logical_gate_id, token.logical_gate_id) {
            (Some(expected), Some(actual)) => expected == actual,
            (None, None) => true,
            _ => false,
        };
        if matches {
            Some(HoldToken::from_parts(self.gate_id, token.raw_token))
        } else {
            None
        }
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
    /// Walks only the intrusive lists on `line_slot` (`O(R_line)` instead of `O(R_account)`, #27).
    fn refresh_line_orders_for_mark(
        &mut self,
        acct_slot: usize,
        line_slot: usize,
        new_mark: u128,
        new_index: u128,
        new_mark_seq: u64,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        let (inst, live_cnt, pend_cnt, head_order, head_pending) = {
            let l = &self.acct_lines[line_slot];
            (
                l.instrument_id,
                l.live_order_count,
                l.pending_order_count,
                l.head_order_in_line,
                l.head_pending_in_line,
            )
        };
        if live_cnt == 0 && pend_cnt == 0 {
            {
                let l = &mut self.acct_lines[line_slot];
                l.resting_frag_loss = 0;
                l.resting_raw_loss_pos = 0;
                l.pending_frag_loss = 0;
                l.pending_raw_loss_pos = 0;
                l.mark_price_ticks = new_mark;
                l.index_price_ticks = new_index;
                l.last_mark_seq = new_mark_seq;
                l.pos_only_req_valid = false;
            }
            self.clear_line_dirty(acct_slot, line_slot);
            return Ok(());
        }

        let mut rest_frag = 0_i128;
        let mut rest_raw_pos = 0_i128;
        let mut cursor = head_order;
        while let Some(slot) = cursor {
            let (
                next_in_line,
                active,
                kind,
                side,
                remaining_lots,
                limit_price_ticks,
                cur_mark,
                cur_index,
                lot_size,
                contract_num,
                contract_den,
                per_lot_fee_slack,
                sell_fee_bound,
                old_d_lot,
                old_frag,
                old_raw,
            ) = {
                let ord = &self.live_orders[slot];
                (
                    ord.next_in_line,
                    ord.active,
                    ord.order.kind,
                    ord.order.side,
                    ord.remaining_lots,
                    ord.order.limit_price_ticks,
                    ord.order.mark_price_ticks,
                    ord.order.index_price_ticks,
                    ord.order.lot_size,
                    ord.order.contract_num,
                    ord.order.contract_den,
                    ord.per_lot_fee_slack,
                    ord.sell_fee_bound,
                    ord.d_lot,
                    ord.frag_loss_quanta,
                    ord.raw_loss_quanta,
                )
            };
            cursor = next_in_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            let (d_lot, frag, raw) = if cur_mark == new_mark && cur_index == new_index {
                self.live_orders[slot].mark_seq = new_mark_seq;
                (old_d_lot, old_frag, old_raw)
            } else {
                let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                    inst,
                    kind,
                    side,
                    remaining_lots,
                    limit_price_ticks,
                    new_mark,
                    new_index,
                    lot_size,
                    contract_num,
                    contract_den,
                    per_lot_fee_slack,
                    sell_fee_bound,
                    fee_model,
                ) {
                    Ok(res) => res,
                    Err(e) => {
                        self.acct_lines[line_slot].cached_req_valid = false;
                        self.accounts[acct_slot].cached_total_valid = false;
                        return Err(e);
                    }
                };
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

        // Refresh pending holds on this instrument (both new and resize holds, #6).
        let mut pend_frag = 0_i128;
        let mut pend_raw_pos = 0_i128;
        let mut pcursor = head_pending;
        while let Some(pslot) = pcursor {
            let (
                next_in_line,
                active,
                kind,
                side,
                qty_lots,
                limit_price_ticks,
                cur_mark,
                cur_index,
                lot_size,
                contract_num,
                contract_den,
                per_lot_fee_slack,
                sell_fee_bound,
                old_d_lot,
                old_frag,
                old_raw,
                is_new,
                delta_frag,
                delta_raw,
                linked_live_slot,
            ) = {
                let ph = &self.pending_holds[pslot];
                (
                    ph.next_in_line,
                    ph.active,
                    ph.kind,
                    ph.side,
                    ph.qty_lots,
                    ph.limit_price_ticks,
                    ph.mark_price_ticks,
                    ph.index_price_ticks,
                    ph.lot_size,
                    ph.contract_num,
                    ph.contract_den,
                    ph.per_lot_fee_slack,
                    ph.sell_fee_bound,
                    ph.d_lot,
                    ph.frag_loss_quanta,
                    ph.raw_loss_quanta,
                    ph.replaces_order.is_none(),
                    ph.delta_frag_loss,
                    ph.delta_raw_loss_pos,
                    ph.linked_live_slot,
                )
            };
            pcursor = next_in_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            if is_new {
                let (d_lot, frag, raw) = if cur_mark == new_mark && cur_index == new_index {
                    self.pending_holds[pslot].mark_seq = new_mark_seq;
                    (old_d_lot, old_frag, old_raw)
                } else {
                    let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                        inst,
                        kind,
                        side,
                        qty_lots,
                        limit_price_ticks,
                        new_mark,
                        new_index,
                        lot_size,
                        contract_num,
                        contract_den,
                        per_lot_fee_slack,
                        sell_fee_bound,
                        fee_model,
                    ) {
                        Ok(res) => res,
                        Err(e) => {
                            self.acct_lines[line_slot].cached_req_valid = false;
                            self.accounts[acct_slot].cached_total_valid = false;
                            return Err(e);
                        }
                    };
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
                let (new_df, new_dr) = if cur_mark == new_mark && cur_index == new_index {
                    self.pending_holds[pslot].mark_seq = new_mark_seq;
                    (delta_frag, delta_raw)
                } else {
                    let (d_lot, frag, raw) = match self.recompute_order_loss_at_mark(
                        inst,
                        kind,
                        side,
                        qty_lots,
                        limit_price_ticks,
                        new_mark,
                        new_index,
                        lot_size,
                        contract_num,
                        contract_den,
                        per_lot_fee_slack,
                        sell_fee_bound,
                        fee_model,
                    ) {
                        Ok(res) => res,
                        Err(e) => {
                            self.acct_lines[line_slot].cached_req_valid = false;
                            self.accounts[acct_slot].cached_total_valid = false;
                            return Err(e);
                        }
                    };
                    let (new_df, new_dr) = if let Some(live_slot) = linked_live_slot {
                        if self.live_orders[live_slot].active {
                            let live = &self.live_orders[live_slot];
                            if side == live.order.side {
                                (
                                    frag.checked_sub(live.frag_loss_quanta)
                                        .map_or(0, |v| v.max(0)),
                                    raw.max(0)
                                        .checked_sub(live.raw_loss_quanta.max(0))
                                        .map_or(0, |v| v.max(0)),
                                )
                            } else {
                                (frag, raw.max(0))
                            }
                        } else {
                            (delta_frag, delta_raw)
                        }
                    } else {
                        (delta_frag, delta_raw)
                    };
                    let mut_ph = &mut self.pending_holds[pslot];
                    mut_ph.d_lot = d_lot;
                    mut_ph.frag_loss_quanta = frag;
                    mut_ph.raw_loss_quanta = raw;
                    mut_ph.delta_frag_loss = new_df;
                    mut_ph.delta_raw_loss_pos = new_dr;
                    mut_ph.mark_price_ticks = new_mark;
                    mut_ph.index_price_ticks = new_index;
                    mut_ph.mark_seq = new_mark_seq;
                    (new_df, new_dr)
                };
                pend_frag = pend_frag
                    .checked_add(new_df)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                pend_raw_pos = pend_raw_pos
                    .checked_add(new_dr)
                    .ok_or(RejectReason::ArithmeticOverflow)?;
            }
        }

        {
            let line = &mut self.acct_lines[line_slot];
            line.resting_frag_loss = rest_frag;
            line.resting_raw_loss_pos = rest_raw_pos;
            line.pending_frag_loss = pend_frag;
            line.pending_raw_loss_pos = pend_raw_pos;
            line.mark_price_ticks = new_mark;
            line.index_price_ticks = new_index;
            line.last_mark_seq = new_mark_seq;
            line.pos_only_req_valid = false;
        }
        self.clear_line_dirty(acct_slot, line_slot);
        Ok(())
    }

    #[inline]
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
                let worst_im = if q_lots >= 0 && buys > 0 && sells == 0 {
                    let qb = q
                        .checked_add(i128::from(buys))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    self.tier_table
                        .im_for_lots(qb, mark_price_ticks, lot_size, contract_num, contract_den)
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                } else if q_lots <= 0 && sells > 0 && buys == 0 {
                    let qs = q
                        .checked_sub(i128::from(sells))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    self.tier_table
                        .im_for_lots(qs, mark_price_ticks, lot_size, contract_num, contract_den)
                        .map_err(|_| RejectReason::ArithmeticOverflow)?
                } else {
                    let im_q = if q_lots == 0 {
                        0
                    } else {
                        self.tier_table
                            .im_for_lots(q, mark_price_ticks, lot_size, contract_num, contract_den)
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let im_b = if buys == 0 {
                        im_q
                    } else {
                        let qb = q
                            .checked_add(i128::from(buys))
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        self.tier_table
                            .im_for_lots(qb, mark_price_ticks, lot_size, contract_num, contract_den)
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    let im_s = if sells == 0 {
                        im_q
                    } else {
                        let qs = q
                            .checked_sub(i128::from(sells))
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        self.tier_table
                            .im_for_lots(qs, mark_price_ticks, lot_size, contract_num, contract_den)
                            .map_err(|_| RejectReason::ArithmeticOverflow)?
                    };
                    im_q.max(im_b).max(im_s)
                };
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
                let im_net = self
                    .tier_table
                    .im_for_lots(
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
        if line.live_order_count == 0 && line.pending_order_count == 0 && line.pos_only_req_valid {
            return Ok(line.pos_only_req);
        }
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

    #[inline]
    fn update_line_cached_req(&mut self, acct_slot: usize, line_slot: usize) {
        let (active, prev_valid, prev_req, is_pos_only, pos_only_valid, pos_only_req) = {
            let l = &self.acct_lines[line_slot];
            (
                l.active,
                l.cached_req_valid,
                l.cached_req,
                l.live_order_count == 0 && l.pending_order_count == 0,
                l.pos_only_req_valid,
                l.pos_only_req,
            )
        };
        if !active {
            return;
        }
        let new_req = if is_pos_only && pos_only_valid {
            pos_only_req
        } else {
            let Ok(r) = self.compute_stored_line_req(&self.acct_lines[line_slot]) else {
                self.acct_lines[line_slot].cached_req_valid = false;
                self.accounts[acct_slot].cached_total_valid = false;
                return;
            };
            r
        };
        if prev_valid && self.accounts[acct_slot].cached_total_valid {
            if let Some(updated_total) = self.accounts[acct_slot]
                .cached_total_req
                .checked_sub(prev_req)
                .and_then(|v| v.checked_add(new_req))
            {
                self.accounts[acct_slot].cached_total_req = updated_total;
            } else {
                self.accounts[acct_slot].cached_total_valid = false;
            }
        } else {
            self.accounts[acct_slot].cached_total_valid = false;
        }
        let l_mut = &mut self.acct_lines[line_slot];
        l_mut.cached_req = new_req;
        l_mut.cached_req_valid = true;
        if is_pos_only && !pos_only_valid {
            l_mut.pos_only_req = new_req;
            l_mut.pos_only_req_valid = true;
        }
    }

    #[inline]
    fn ensure_account_total_valid(&mut self, acct_slot: usize) -> Result<i128, RejectReason> {
        if self.accounts[acct_slot].cached_total_valid {
            return Ok(self.accounts[acct_slot].cached_total_req);
        }
        let mut total = 0_i128;
        let mut cursor = self.accounts[acct_slot].head_line;
        while let Some(line_slot) = cursor {
            let (next_line, active, kind, cached_valid, cached_req) = {
                let l = &self.acct_lines[line_slot];
                (
                    l.next_line,
                    l.active,
                    l.kind,
                    l.cached_req_valid,
                    l.cached_req,
                )
            };
            cursor = next_line;
            if !active || kind == InstrumentKind::Spot {
                continue;
            }
            let req = if cached_valid {
                cached_req
            } else {
                let r = self.compute_stored_line_req(&self.acct_lines[line_slot])?;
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

    /// Flushes only the instrument lines on `acct_slot` whose mark changed since last evaluation (#27 N2).
    fn flush_dirty_lines(
        &mut self,
        acct_slot: usize,
        fee_model: &dyn FeeModel,
    ) -> Result<(), RejectReason> {
        while let Some(line_slot) = self.accounts[acct_slot].head_dirty_line {
            self.clear_line_dirty(acct_slot, line_slot);
            if !self.acct_lines[line_slot].active {
                continue;
            }
            let inst = self.acct_lines[line_slot].instrument_id;
            if let Some(me) = self.get_mark_copy(inst) {
                let needs_refresh = {
                    let l = &self.acct_lines[line_slot];
                    l.mark_price_ticks != me.mark_price_ticks
                        || l.index_price_ticks != me.index_price_ticks
                        || l.last_mark_seq != me.seq
                };
                if needs_refresh {
                    if let Err(e) = self.refresh_line_orders_for_mark(
                        acct_slot,
                        line_slot,
                        me.mark_price_ticks,
                        me.index_price_ticks,
                        me.seq,
                        fee_model,
                    ) {
                        self.mark_line_dirty(acct_slot, line_slot);
                        return Err(e);
                    }
                    self.update_line_cached_req(acct_slot, line_slot);
                }
            }
            self.maybe_free_line(acct_slot, line_slot);
        }
        Ok(())
    }

    /// Synchronizes `positions` and any changed instrument marks into `acct_slot`'s lines.
    #[allow(clippy::too_many_arguments)]
    fn sync_account_lines(
        &mut self,
        acct_slot: usize,
        account: AccountId,
        positions: &[PositionEntry],
        cand_inst: InstrumentId,
        cand_line_slot_opt: Option<usize>,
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
            let line_slot = if pos.instrument_id == cand_inst {
                if let Some(ls) = cand_line_slot_opt {
                    ls
                } else {
                    self.get_or_create_line_slot(
                        acct_slot,
                        account,
                        pos.instrument_id,
                        pos.kind,
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                        pos.lot_size,
                        pos.contract_num,
                        pos.contract_den,
                    )
                }
            } else {
                self.get_or_create_line_slot(
                    acct_slot,
                    account,
                    pos.instrument_id,
                    pos.kind,
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                    pos.lot_size,
                    pos.contract_num,
                    pos.contract_den,
                )
            };
            let (
                prev_seen_gen,
                prev_host_mark,
                prev_host_index,
                prev_mark,
                prev_index,
                prev_seq,
                prev_pos_lots,
                prev_kind,
                prev_lot_size,
                prev_contract_num,
                prev_contract_den,
                prev_cached_valid,
            ) = {
                let l = &mut self.acct_lines[line_slot];
                let out = (
                    l.last_seen_gen,
                    l.last_host_pos_mark,
                    l.last_host_pos_index,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.pos_lots,
                    l.kind,
                    l.lot_size,
                    l.contract_num,
                    l.contract_den,
                    l.cached_req_valid,
                );
                l.last_seen_gen = eval_gen;
                out
            };

            if pos.position_lots != 0 && prev_seen_gen != eval_gen {
                visited_non_zero += 1;
            }

            let (eff_mark, eff_index, eff_seq) = if pos.instrument_id == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if pos.mark_price_ticks != prev_host_mark
                || pos.index_price_ticks != prev_host_index
            {
                let seq = self.record_mark(
                    pos.instrument_id,
                    pos.mark_price_ticks,
                    pos.index_price_ticks,
                );
                (pos.mark_price_ticks, pos.index_price_ticks, seq)
            } else if let Some(me) = self.get_mark(pos.instrument_id) {
                if me.seq >= prev_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (pos.mark_price_ticks, pos.index_price_ticks, prev_seq)
                }
            } else {
                (pos.mark_price_ticks, pos.index_price_ticks, prev_seq)
            };

            {
                let l = &mut self.acct_lines[line_slot];
                if l.last_host_pos_mark != pos.mark_price_ticks
                    || l.last_host_pos_index != pos.index_price_ticks
                {
                    l.last_host_pos_mark = pos.mark_price_ticks;
                    l.last_host_pos_index = pos.index_price_ticks;
                }
            }

            if prev_pos_lots == 0 && pos.position_lots != 0 {
                self.accounts[acct_slot].non_zero_pos_count += 1;
            } else if prev_pos_lots != 0 && pos.position_lots == 0 {
                self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                    .non_zero_pos_count
                    .saturating_sub(1);
            }

            let mark_changed =
                eff_mark != prev_mark || eff_index != prev_index || eff_seq != prev_seq;
            let specs_changed = prev_pos_lots != pos.position_lots
                || prev_kind != pos.kind
                || prev_lot_size != pos.lot_size
                || prev_contract_num != pos.contract_num
                || prev_contract_den != pos.contract_den;

            if mark_changed {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, eff_mark, eff_index, eff_seq, fee_model,
                )?;
            }
            if specs_changed || mark_changed || !prev_cached_valid {
                let line_mut = &mut self.acct_lines[line_slot];
                line_mut.pos_lots = pos.position_lots;
                line_mut.kind = pos.kind;
                line_mut.lot_size = pos.lot_size;
                line_mut.contract_num = pos.contract_num;
                line_mut.contract_den = pos.contract_den;
                line_mut.mark_price_ticks = eff_mark;
                line_mut.index_price_ticks = eff_index;
                line_mut.last_mark_seq = eff_seq;
                if specs_changed || mark_changed {
                    line_mut.pos_only_req_valid = false;
                }
                self.sync_line_inst_watch(line_slot);
                self.update_line_cached_req(acct_slot, line_slot);
            }
        }

        // Only walk account's line list when a position was dropped from host's slice.
        if visited_non_zero != self.accounts[acct_slot].non_zero_pos_count {
            let mut cursor = self.accounts[acct_slot].head_line;
            while let Some(line_slot) = cursor {
                let (next_line, active, kind, pos_lots, seen_gen) = {
                    let l = &self.acct_lines[line_slot];
                    (l.next_line, l.active, l.kind, l.pos_lots, l.last_seen_gen)
                };
                cursor = next_line;
                if !active || kind == InstrumentKind::Spot {
                    continue;
                }
                if pos_lots != 0 && seen_gen != eval_gen {
                    self.acct_lines[line_slot].pos_lots = 0;
                    self.acct_lines[line_slot].pos_only_req_valid = false;
                    self.accounts[acct_slot].non_zero_pos_count = self.accounts[acct_slot]
                        .non_zero_pos_count
                        .saturating_sub(1);
                    self.update_line_cached_req(acct_slot, line_slot);
                    self.maybe_free_line(acct_slot, line_slot);
                }
            }
        }

        // Flush only dirty lines subscribed to marks that actually changed (#27 N2).
        if self.accounts[acct_slot].head_dirty_line.is_some() {
            self.flush_dirty_lines(acct_slot, fee_model)?;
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
        let account = self.accounts[acct_slot].account;
        for pos in positions {
            if pos.instrument_id != cand_inst {
                let line_opt = self.get_line_slot(account, pos.instrument_id);
                let host_changed = line_opt.is_none_or(|ls| {
                    let l = &self.acct_lines[ls];
                    pos.mark_price_ticks != l.last_host_pos_mark
                        || pos.index_price_ticks != l.last_host_pos_index
                });
                if host_changed {
                    self.record_mark(
                        pos.instrument_id,
                        pos.mark_price_ticks,
                        pos.index_price_ticks,
                    );
                    if let Some(ls) = line_opt {
                        let l = &mut self.acct_lines[ls];
                        l.last_host_pos_mark = pos.mark_price_ticks;
                        l.last_host_pos_index = pos.index_price_ticks;
                    }
                }
            }
        }

        let mut lcursor = self.accounts[acct_slot].head_line;
        while let Some(line_slot) = lcursor {
            let (next_line, line_active, line_inst, line_mark, line_index, line_seq, line_dirty) = {
                let l = &self.acct_lines[line_slot];
                (
                    l.next_line,
                    l.active,
                    l.instrument_id,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.mark_dirty,
                )
            };
            lcursor = next_line;
            if !line_active {
                continue;
            }
            let (eff_mark, eff_index, eff_seq) = if line_inst == cand_inst {
                (cand_mark, cand_index, cand_mark_seq)
            } else if let Some(me) = self.get_mark_copy(line_inst) {
                if me.seq >= line_seq {
                    (me.mark_price_ticks, me.index_price_ticks, me.seq)
                } else {
                    (line_mark, line_index, line_seq)
                }
            } else {
                (line_mark, line_index, line_seq)
            };
            if line_dirty || eff_seq > line_seq || line_mark != eff_mark || line_index != eff_index
            {
                self.refresh_line_orders_for_mark(
                    acct_slot, line_slot, eff_mark, eff_index, eff_seq, fee_model,
                )?;
                self.update_line_cached_req(acct_slot, line_slot);
            }

            let (head_order, head_pending) = {
                let l = &self.acct_lines[line_slot];
                (l.head_order_in_line, l.head_pending_in_line)
            };

            let mut cursor = head_order;
            while let Some(slot) = cursor {
                let ord = &self.live_orders[slot];
                cursor = ord.next_in_line;
                if !ord.active || skip_order == Some(ord.order_id) {
                    continue;
                }
                self.resting_scratch.push(RestingOrderExposure {
                    instrument_id: line_inst,
                    kind: ord.order.kind,
                    side: ord.order.side,
                    qty_lots: ord.remaining_lots,
                    limit_price_ticks: ord.order.limit_price_ticks,
                    mark_price_ticks: ord.order.mark_price_ticks,
                    index_price_ticks: ord.order.index_price_ticks,
                    lot_size: ord.order.lot_size,
                    contract_num: ord.order.contract_num,
                    contract_den: ord.order.contract_den,
                    tick_size: ord.order.tick_size,
                    frag_loss_quanta: ord.frag_loss_quanta,
                    raw_loss_quanta: ord.raw_loss_quanta,
                    res_excluded: ord.res_excluded,
                    res_quanta: ord.reserved_cash,
                });
            }

            let mut pcursor = head_pending;
            while let Some(pslot) = pcursor {
                let ph = &self.pending_holds[pslot];
                pcursor = ph.next_in_line;
                if !ph.active || (skip_order.is_some() && ph.replaces_order == skip_order) {
                    continue;
                }
                if ph.replaces_order.is_none() {
                    self.resting_scratch.push(RestingOrderExposure {
                        instrument_id: line_inst,
                        kind: ph.kind,
                        side: ph.side,
                        qty_lots: ph.qty_lots,
                        limit_price_ticks: ph.limit_price_ticks,
                        mark_price_ticks: ph.mark_price_ticks,
                        index_price_ticks: ph.index_price_ticks,
                        lot_size: ph.lot_size,
                        contract_num: ph.contract_num,
                        contract_den: ph.contract_den,
                        tick_size: ph.tick_size,
                        frag_loss_quanta: ph.frag_loss_quanta,
                        raw_loss_quanta: ph.raw_loss_quanta,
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
                        instrument_id: line_inst,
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
        }

        Ok(())
    }

    /// Checks aggregate scope limits combining committed `ScopeOrderLedger` and
    /// unsettled `pending_holds` when `pending_holds` is non-empty.
    #[allow(clippy::too_many_arguments)]
    fn check_pending_scope_aggregates(
        pending_scope_ledger: &PendingScopeLedger,
        scope_orders: &ScopeOrderLedger,
        live_orders: &[LiveOrder],
        rule: &CompiledScopeRule,
        ctx: &RiskContext,
        order: &NewOrderInput,
        scope_exposure: &dyn ScopeExposureView,
        quote: Option<&ReferenceQuote>,
        old_slot_opt: Option<usize>,
    ) -> Result<(), RejectReason> {
        let order_notional = compute_order_notional_with_ref(order, quote)?;
        let replaces_existing = old_slot_opt.is_some();

        for &(scope_key, ref thr, _) in rule.aggregates.as_slice() {
            let (pend_open, pend_buy_notional, pend_sell_notional) =
                pending_scope_ledger.scope_totals(scope_key);
            let (pend_inst_buys, pend_inst_sells) =
                pending_scope_ledger.inst_lots(scope_key, order.instrument_id);

            if !order.is_cancel
                && !replaces_existing
                && thr.max_open_orders.is_some_and(|max| {
                    scope_orders
                        .open_orders(scope_key)
                        .saturating_add(pend_open)
                        >= max
                })
            {
                return Err(RejectReason::MaxOpenOrdersExceeded);
            }

            let old_live_opt = old_slot_opt.and_then(|s| {
                let o = &live_orders[s];
                (o.active && o.scope_chain.contains(&scope_key)).then_some(o)
            });

            let mut cached_scope_red: Option<bool> = None;
            let query_scope_pos = || -> Result<(i64, u64, u64, bool), RejectReason> {
                let s_pos = scope_exposure
                    .scope_position_lots(scope_key, order.instrument_id)
                    .map_err(|_| RejectReason::InvalidState)?;
                let (mut rest_b, mut rest_s) =
                    scope_orders.resting_lots(scope_key, order.instrument_id);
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
                let (mut rest_buy, mut rest_sell) = scope_orders.scope_resting_notionals(scope_key);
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
                let (mut rest_buy, mut rest_sell) = scope_orders.scope_resting_notionals(scope_key);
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
        positions_version: Option<u64>,
        prefetched_positions: Option<&[PositionEntry]>,
    ) -> Result<AdmissionHold, RejectReason> {
        if order.is_cancel || ctx.instrument != order.instrument_id {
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

        let existing_acct_slot = self.get_account_slot(ctx.account);
        let can_skip_positions_read = oracle.is_none()
            && positions_version.is_some_and(|ver| {
                existing_acct_slot
                    .is_some_and(|s| self.accounts[s].last_positions_version == Some(ver))
            });
        let positions_opt = if can_skip_positions_read {
            None
        } else if let Some(prefetched) = prefetched_positions {
            Some(prefetched)
        } else {
            Some(
                account_exposure
                    .open_positions(ctx.account)
                    .map_err(|_| RejectReason::InvalidState)?,
            )
        };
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
        let acct_slot = match existing_acct_slot {
            Some(s) => s,
            None => self.get_or_create_account_slot(ctx.account),
        };

        let old_slot_opt = if let Some(old_id) = replaces_order {
            let Some(old_slot) = self.find_slot(old_id) else {
                return Err(RejectReason::InvalidState);
            };
            let old = &self.live_orders[old_slot];
            if !old.active || old.has_pending_resize() {
                return Err(RejectReason::InvalidState);
            }
            Some(old_slot)
        } else {
            None
        };

        // Compute existing spot-buy reservation (committed + pending, excluding replaced live order if Spot Buy).
        let old_spot_res = old_slot_opt.map_or(0, |s| {
            let o = &self.live_orders[s];
            if o.res_excluded && o.order.kind == InstrumentKind::Spot && o.order.side == Side::Buy {
                o.reserved_cash
            } else {
                0
            }
        });
        let existing_res = self.accounts[acct_slot]
            .spot_res_cash
            .checked_add(self.accounts[acct_slot].pending_spot_res_cash)
            .and_then(|v| v.checked_sub(old_spot_res))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        let old_buyback_res = old_slot_opt.map_or(0, |s| self.live_orders[s].buyback_reserved_cash);
        let existing_buyback_res = self.accounts[acct_slot]
            .committed_buyback_cash
            .checked_add(self.accounts[acct_slot].pending_buyback_cash)
            .and_then(|v| v.checked_sub(old_buyback_res))
            .ok_or(RejectReason::ArithmeticOverflow)?;

        // Compute resting reducing lots for `order.instrument_id` in O(1) from AcctLineState!
        let mut cand_line_slot_opt = self.get_line_slot_for_acct(acct_slot, order.instrument_id);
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
            if let Some(old_slot) = old_slot_opt {
                let old = &self.live_orders[old_slot];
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

        let body_idx_opt = self.get_or_compile_rule(ctx);
        let (rule_kill_switch, rule_is_noop, rule_has_aggregates) = match body_idx_opt {
            None => (KillSwitchMode::Active, true, false),
            Some(body_idx) => {
                let rule = &self.rule_cache_bodies[body_idx];
                (
                    rule.scalar.kill_switch,
                    false,
                    !rule.aggregates.as_slice().is_empty(),
                )
            }
        };

        if !is_privileged && !rule_is_noop {
            if let (Some(scope_view), Some(body_idx)) = (scope_exposure, body_idx_opt) {
                let replaced_info = old_slot_opt.map(|s| {
                    let o = &self.live_orders[s];
                    (o.order.side, o.remaining_lots, o.remaining_notional)
                });
                let verdict = self.hierarchy.evaluate_compiled_with_replaced(
                    ctx,
                    &self.rule_cache_bodies[body_idx],
                    order,
                    i128::from(cur_pos),
                    resting_reducing,
                    scope_view,
                    &self.scope_orders,
                    quote,
                    now,
                    replaced_info,
                );
                if let crate::types::RiskVerdict::Rejected(reason) = verdict {
                    return Err(reason);
                }
                if self.active_pending_count > 0 && rule_has_aggregates {
                    self.flush_unflushed_pending_to_scope_ledger();
                    Self::check_pending_scope_aggregates(
                        &self.pending_scope_ledger,
                        &self.scope_orders,
                        &self.live_orders,
                        &self.rule_cache_bodies[body_idx],
                        ctx,
                        order,
                        scope_view,
                        quote,
                        old_slot_opt,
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
        let d_lot = cand_raw_loss / i128::from(order.qty_lots);
        let sell_fee_bound = if order.side == Side::Sell && order.kind != InstrumentKind::Spot {
            fee_model.sell_fee_bound(order.instrument_id)
        } else {
            SellFeeBound::NonIncreasing
        };
        let per_lot_fee_slack = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => {
                let fee_ind = cand_fee_term / i128::from(order.qty_lots);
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
        let mut cand_buyback_res = 0_i128;
        if is_short_option_buyback {
            if let OptionBuybackPolicy::StrictCash(policy) = self.config.option_buyback_policy {
                let exempt = match policy {
                    StrictCashDefaultPolicy::AllowPrivilegedOnly => is_privileged,
                    StrictCashDefaultPolicy::AllowInReduceOnly => {
                        is_privileged || rule_kill_switch == KillSwitchMode::ReduceOnly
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
                    let free_cash = cash
                        .checked_sub(existing_res)
                        .and_then(|v| v.checked_sub(existing_buyback_res))
                        .ok_or(RejectReason::ArithmeticOverflow)?;
                    if free_cash < cash_needed {
                        return Err(RejectReason::InsufficientCash);
                    }
                    cand_buyback_res = cash_needed;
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
                .and_then(|v| v.checked_sub(existing_buyback_res))
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if free_cash < cand_res {
                return Err(RejectReason::InsufficientCash);
            }
            if !is_privileged {
                let avail_after_spot_res = collateral
                    .checked_sub(existing_res)
                    .and_then(|v| v.checked_sub(cand_res))
                    .ok_or(RejectReason::ArithmeticOverflow)?;
                if let Some(oracle_impl) = oracle {
                    let positions = positions_opt.unwrap_or(&[]);
                    self.accounts[acct_slot].last_positions_version = None;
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
                    let query = MarginQuery {
                        account: ctx.account,
                        collateral_quanta: collateral,
                        fee_treatment: self.config.fee_treatment,
                        positions,
                        resting_orders: &self.resting_scratch,
                        candidate: None,
                    };
                    let res = oracle_impl
                        .evaluate_margin(&query)
                        .map_err(|_| RejectReason::InvalidState)?;
                    if avail_after_spot_res < res.required_with_orders {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                } else {
                    if let Some(positions) = positions_opt {
                        self.sync_account_lines(
                            acct_slot,
                            ctx.account,
                            positions,
                            order.instrument_id,
                            cand_line_slot_opt,
                            order.mark_price_ticks,
                            order.index_price_ticks,
                            cand_mark_seq,
                            fee_model,
                        )?;
                        self.accounts[acct_slot].last_positions_version = positions_version;
                        cand_line_slot_opt = cand_line_slot_opt
                            .filter(|&ls| {
                                let l = &self.acct_lines[ls];
                                l.active
                                    && l.account == ctx.account
                                    && l.instrument_id == order.instrument_id
                            })
                            .or_else(|| self.get_line_slot(ctx.account, order.instrument_id));
                    } else if self.accounts[acct_slot].head_dirty_line.is_some() {
                        self.flush_dirty_lines(acct_slot, fee_model)?;
                        cand_line_slot_opt = cand_line_slot_opt.filter(|&ls| {
                            let l = &self.acct_lines[ls];
                            l.active
                                && l.account == ctx.account
                                && l.instrument_id == order.instrument_id
                        });
                    }
                    let acct_req_total = self.ensure_account_total_valid(acct_slot)?;
                    if avail_after_spot_res < acct_req_total {
                        return Err(RejectReason::InsufficientCollateral);
                    }
                }
            }
        }
        if is_spot_sell {
            let base_needed = u128::from(order.qty_lots)
                .checked_mul(order.lot_size)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            let base_avail = account_exposure
                .base_quanta(ctx.account, order.instrument_id.0)
                .map_err(|_| RejectReason::InvalidState)?;
            let old_base = old_slot_opt.map_or(0, |s| {
                let o = &self.live_orders[s];
                if o.order.kind == InstrumentKind::Spot
                    && o.order.side == Side::Sell
                    && o.order.instrument_id == order.instrument_id
                {
                    o.reserved_base
                } else {
                    0
                }
            });
            let already_res = cand_line_slot_opt
                .map_or(0, |ls| {
                    let l = &self.acct_lines[ls];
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
                let positions = positions_opt.unwrap_or(&[]);
                self.accounts[acct_slot].last_positions_version = None;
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

                if let Some(positions) = positions_opt {
                    self.sync_account_lines(
                        acct_slot,
                        ctx.account,
                        positions,
                        order.instrument_id,
                        cand_line_slot_opt,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        cand_mark_seq,
                        fee_model,
                    )?;
                    self.accounts[acct_slot].last_positions_version = positions_version;
                    cand_line_slot_opt = cand_line_slot_opt
                        .filter(|&ls| {
                            let l = &self.acct_lines[ls];
                            l.active
                                && l.account == ctx.account
                                && l.instrument_id == order.instrument_id
                        })
                        .or_else(|| self.get_line_slot(ctx.account, order.instrument_id));
                } else if self.accounts[acct_slot].head_dirty_line.is_some() {
                    self.flush_dirty_lines(acct_slot, fee_model)?;
                    cand_line_slot_opt = cand_line_slot_opt.filter(|&ls| {
                        let l = &self.acct_lines[ls];
                        l.active
                            && l.account == ctx.account
                            && l.instrument_id == order.instrument_id
                    });
                }

                if !exempt_additive {
                    let (cand_req_total, new_line_req) = self.eval_additive_candidate_req(
                        acct_slot,
                        cand_line_slot_opt,
                        order,
                        cand_mark_seq,
                        cand_frag_loss,
                        cand_raw_loss,
                        old_slot_opt,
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
        let cand_cash_move = if !is_spot_buy
            && !is_spot_sell
            && self.config.fill_subset_semantics == FillSubsetSemantics::AllOrdersFilled
        {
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
        ) = if let Some(old_slot) = old_slot_opt {
            let (
                old_reserved_cash,
                old_reserved_base,
                old_kind,
                old_side,
                old_rem_lots,
                old_limit_ticks,
                old_mark_ticks,
                old_index_ticks,
                old_lot_size,
                old_contract_num,
                old_contract_den,
                old_per_lot_slack,
                old_sell_bound,
                old_d_lot,
                old_frag,
                old_raw,
                old_cash_net,
            ) = {
                let o = &self.live_orders[old_slot];
                (
                    o.reserved_cash,
                    o.reserved_base,
                    o.order.kind,
                    o.order.side,
                    o.remaining_lots,
                    o.order.limit_price_ticks,
                    o.order.mark_price_ticks,
                    o.order.index_price_ticks,
                    o.order.lot_size,
                    o.order.contract_num,
                    o.order.contract_den,
                    o.per_lot_fee_slack,
                    o.sell_fee_bound,
                    o.d_lot,
                    o.frag_loss_quanta,
                    o.raw_loss_quanta,
                    o.cash_net_quanta,
                )
            };
            let d_cash = reserved_cash
                .checked_sub(old_reserved_cash)
                .map_or(0, |v| v.max(0));
            let d_base = reserved_base.saturating_sub(old_reserved_base);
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
                let (_, old_frag_at_cur, old_raw_at_cur) = if old_mark_ticks
                    == order.mark_price_ticks
                    && old_index_ticks == order.index_price_ticks
                {
                    (old_d_lot, old_frag, old_raw)
                } else {
                    self.recompute_order_loss_at_mark(
                        order.instrument_id,
                        old_kind,
                        old_side,
                        old_rem_lots,
                        old_limit_ticks,
                        order.mark_price_ticks,
                        order.index_price_ticks,
                        old_lot_size,
                        old_contract_num,
                        old_contract_den,
                        old_per_lot_slack,
                        old_sell_bound,
                        fee_model,
                    )?
                };
                if order.side == old_side {
                    let db = if order.side == Side::Buy {
                        order.qty_lots.saturating_sub(old_rem_lots)
                    } else {
                        0
                    };
                    let ds = if order.side == Side::Sell {
                        order.qty_lots.saturating_sub(old_rem_lots)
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
                            .checked_sub(old_cash_net)
                            .ok_or(RejectReason::ArithmeticOverflow)?;
                        match order.side {
                            Side::Buy => (
                                if order.qty_lots > old_rem_lots {
                                    diff
                                } else {
                                    diff.min(0)
                                },
                                0,
                            ),
                            Side::Sell => (
                                0,
                                if order.qty_lots > old_rem_lots {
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

        let delta_buyback_cash = if old_slot_opt.is_some() {
            cand_buyback_res
                .checked_sub(old_buyback_res)
                .map_or(0, |v| v.max(0))
        } else {
            cand_buyback_res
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
            let _ = acct
                .committed_buyback_cash
                .checked_add(acct.pending_buyback_cash)
                .and_then(|v| v.checked_add(delta_buyback_cash))
                .ok_or(RejectReason::ArithmeticOverflow)?;
        }

        let line_slot = match cand_line_slot_opt {
            Some(ls) => ls,
            None => self.get_or_create_line_slot(
                acct_slot,
                ctx.account,
                order.instrument_id,
                order.kind,
                order.mark_price_ticks,
                order.index_price_ticks,
                order.lot_size,
                order.contract_num,
                order.contract_den,
            ),
        };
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

        let next_pslot = self
            .free_pending_slots
            .last()
            .copied()
            .unwrap_or(self.pending_holds.len());
        let (token, next_gen) = self.mint_token(next_pslot)?;

        // Apply pending hold deltas and register in pending_holds (#5).
        {
            let acct = &mut self.accounts[acct_slot];
            acct.pending_reserved_cash += delta_reserved_cash;
            acct.pending_reserved_base += delta_reserved_base;
            acct.pending_spot_res_cash += delta_spot_res_cash;
            acct.pending_buyback_cash += delta_buyback_cash;
            acct.pending_open_orders = acct.pending_open_orders.saturating_add(delta_open_orders);
        }
        let needs_line_dirty = {
            let l = &mut self.acct_lines[line_slot];
            let prev_order_count = l.live_order_count.saturating_add(l.pending_order_count);
            l.pending_buys += delta_buys;
            l.pending_sells += delta_sells;
            l.pending_frag_loss += delta_frag_loss;
            l.pending_raw_loss_pos += delta_raw_loss_pos;
            l.pending_cash_buy += delta_cash_buy;
            l.pending_cash_sell += delta_cash_sell;
            l.pending_base += delta_reserved_base;
            l.pending_order_count = l.pending_order_count.saturating_add(1);
            l.kind = order.kind;
            l.lot_size = order.lot_size;
            l.contract_num = order.contract_num;
            l.contract_den = order.contract_den;
            if prev_order_count == 0 || l.last_mark_seq == cand_mark_seq {
                l.mark_price_ticks = order.mark_price_ticks;
                l.index_price_ticks = order.index_price_ticks;
                l.last_mark_seq = cand_mark_seq;
                false
            } else {
                cand_mark_seq > l.last_mark_seq
            }
        };
        if needs_line_dirty {
            self.mark_line_dirty(acct_slot, line_slot);
        }
        self.sync_line_inst_watch(line_slot);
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
            old_slot_opt.map_or(0, |s| {
                order_notional.saturating_sub(self.live_orders[s].remaining_notional)
            })
        };
        let (scope_delta_buys, scope_delta_sells) = if replaces_order.is_none() {
            match order.side {
                Side::Buy => (order.qty_lots, 0),
                Side::Sell => (0, order.qty_lots),
            }
        } else {
            (delta_buys, delta_sells)
        };
        let old_phead = self.acct_lines[line_slot].head_pending_in_line;
        let old_rhead = old_slot_opt.and_then(|s| self.live_orders[s].pending_resize_head);
        let pending = PendingHold {
            token,
            next_gen,
            account: ctx.account,
            acct_slot,
            instrument: order.instrument_id,
            line_slot,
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
            buyback_reserved_cash: cand_buyback_res,
            replaces_order,
            delta_open_orders,
            reserved_cash,
            reserved_base,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buyback_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
            mark_seq: cand_mark_seq,
            applied_scope_notional: extra_not,
            inst_lots_slots: [usize::MAX; 6],
            in_pending_scope_ledger: false,
            active: true,
            prev_in_line: None,
            next_in_line: old_phead,
            prev_resize_for_live: None,
            next_resize_for_live: old_rhead,
            linked_live_slot: old_slot_opt,
        };
        let pslot = self.alloc_pending_slot(pending);
        debug_assert_eq!(pslot, next_pslot);
        if let Some(prev_ph) = old_phead {
            self.pending_holds[prev_ph].prev_in_line = Some(pslot);
        }
        self.acct_lines[line_slot].head_pending_in_line = Some(pslot);
        if let Some(old_slot) = old_slot_opt {
            if let Some(prev_r) = old_rhead {
                self.pending_holds[prev_r].prev_resize_for_live = Some(pslot);
            }
            self.live_orders[old_slot].pending_resize_head = Some(pslot);
        }
        if self.active_pending_count == 0 {
            self.unflushed_pending_slot = Some(pslot);
        } else {
            self.flush_unflushed_pending_to_scope_ledger();
            let inst_lots_slots = self.pending_scope_ledger.add_pending(
                &scope_chain,
                order.instrument_id,
                order.side,
                delta_open_orders,
                scope_delta_buys,
                scope_delta_sells,
                extra_not,
            );
            self.pending_holds[pslot].inst_lots_slots = inst_lots_slots;
            self.pending_holds[pslot].in_pending_scope_ledger = true;
        }
        self.active_pending_count += 1;

        Ok(AdmissionHold {
            gate_id: self.gate_id,
            logical_gate_id: self.config.logical_gate_id,
            token,
            pending_slot: pslot,
            account: ctx.account,
            acct_slot,
            instrument: order.instrument_id,
            line_slot,
            scope_chain,
            order: *order,
            reserved_cash,
            reserved_base,
            res_excluded,
            per_lot_reserved_cash,
            per_lot_fee_slack,
            sell_fee_bound,
            fee_reserve_ceiling,
            order_notional,
            buyback_reserved_cash: cand_buyback_res,
            is_resize: replaces_order.is_some(),
            replaces_order,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_strict_cash_buyback_res(
        &self,
        qty_lots: u64,
        initial_qty_lots: u64,
        limit_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        per_lot_fee_slack: i128,
        initial_fee_reserve: i128,
    ) -> Result<i128, RejectReason> {
        if qty_lots == 0 {
            return Ok(0);
        }
        let prem_raw = u128::from(qty_lots)
            .checked_mul(limit_price_ticks)
            .and_then(|v| v.checked_mul(lot_size))
            .and_then(|v| v.checked_mul(contract_num))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let premium = quantize_fee_quanta(prem_raw, contract_den, self.config.cash_quantum, true)
            .map_err(|_| RejectReason::ArithmeticOverflow)?;
        let fee_res = match self.config.fee_treatment {
            FeeTreatment::RestingFeesIncluded => i128::from(qty_lots)
                .checked_mul(per_lot_fee_slack)
                .ok_or(RejectReason::ArithmeticOverflow)?,
            FeeTreatment::Adr0014 => {
                ceil_scale_i128(initial_fee_reserve, qty_lots, initial_qty_lots)?
            }
        };
        premium
            .checked_add(fee_res)
            .ok_or(RejectReason::ArithmeticOverflow)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_additive_candidate_req(
        &mut self,
        acct_slot: usize,
        line_slot_opt: Option<usize>,
        cand: &NewOrderInput,
        cand_mark_seq: u64,
        cand_frag_loss: i128,
        cand_raw_loss: i128,
        old_slot_opt: Option<usize>,
        fee_model: &dyn FeeModel,
    ) -> Result<(i128, i128), RejectReason> {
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
            let (is_idle, line_mark, line_index, line_seq, line_dirty) = {
                let l = &self.acct_lines[ls];
                (
                    l.live_order_count == 0 && l.pending_order_count == 0 && l.pos_lots == 0,
                    l.mark_price_ticks,
                    l.index_price_ticks,
                    l.last_mark_seq,
                    l.mark_dirty,
                )
            };
            if is_idle {
                (0, 0, 0, 0, 0, 0, 0, 0)
            } else {
                if line_dirty
                    || line_mark != cand.mark_price_ticks
                    || line_index != cand.index_price_ticks
                    || line_seq != cand_mark_seq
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
                let (
                    pos_lots,
                    cached_valid,
                    cached_req,
                    r_buys,
                    p_buys,
                    r_sells,
                    p_sells,
                    r_frag,
                    p_frag,
                    r_raw,
                    p_raw,
                    r_cb,
                    p_cb,
                    r_cs,
                    p_cs,
                ) = {
                    let l = &self.acct_lines[ls];
                    (
                        l.pos_lots,
                        l.cached_req_valid,
                        l.cached_req,
                        l.resting_buys,
                        l.pending_buys,
                        l.resting_sells,
                        l.pending_sells,
                        l.resting_frag_loss,
                        l.pending_frag_loss,
                        l.resting_raw_loss_pos,
                        l.pending_raw_loss_pos,
                        l.resting_cash_buy,
                        l.pending_cash_buy,
                        l.resting_cash_sell,
                        l.pending_cash_sell,
                    )
                };
                let l_req = if cached_valid {
                    cached_req
                } else {
                    let r = self.compute_stored_line_req(&self.acct_lines[ls])?;
                    self.acct_lines[ls].cached_req = r;
                    self.acct_lines[ls].cached_req_valid = true;
                    r
                };
                (
                    pos_lots,
                    l_req,
                    r_buys
                        .checked_add(p_buys)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_sells
                        .checked_add(p_sells)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_frag
                        .checked_add(p_frag)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_raw
                        .checked_add(p_raw)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_cb.checked_add(p_cb)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                    r_cs.checked_add(p_cs)
                        .ok_or(RejectReason::ArithmeticOverflow)?,
                )
            }
        } else {
            (0, 0, 0, 0, 0, 0, 0, 0)
        };

        // Refresh total_before in case refresh_line_orders_for_mark updated cached_total_req.
        let total_before = self.ensure_account_total_valid(acct_slot)?;

        if let Some(old_slot) = old_slot_opt {
            let cur_old = &self.live_orders[old_slot];
            if cur_old.order.instrument_id == cand.instrument_id
                && cur_old.order.kind != InstrumentKind::Spot
            {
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

    #[cold]
    fn flush_unflushed_pending_to_scope_ledger(&mut self) {
        let Some(pslot) = self.unflushed_pending_slot.take() else {
            return;
        };
        let (
            active,
            in_ledger,
            scope_chain,
            instrument,
            side,
            delta_open,
            qty_lots,
            replaces_order,
            delta_buys,
            delta_sells,
            applied_notional,
        ) = {
            let ph = &self.pending_holds[pslot];
            (
                ph.active,
                ph.in_pending_scope_ledger,
                ph.scope_chain,
                ph.instrument,
                ph.side,
                ph.delta_open_orders,
                ph.qty_lots,
                ph.replaces_order,
                ph.delta_buys,
                ph.delta_sells,
                ph.applied_scope_notional,
            )
        };
        if !active || in_ledger {
            return;
        }
        let (scope_buys, scope_sells) = if replaces_order.is_none() {
            match side {
                Side::Buy => (qty_lots, 0),
                Side::Sell => (0, qty_lots),
            }
        } else {
            (delta_buys, delta_sells)
        };
        let inst_lots_slots = self.pending_scope_ledger.add_pending(
            &scope_chain,
            instrument,
            side,
            delta_open,
            scope_buys,
            scope_sells,
            applied_notional,
        );
        self.pending_holds[pslot].inst_lots_slots = inst_lots_slots;
        self.pending_holds[pslot].in_pending_scope_ledger = true;
    }

    #[inline]
    fn settle_pending_hold(
        &mut self,
        pslot: usize,
        token: u64,
        recompute_cache: bool,
        allow_free_line: bool,
    ) -> bool {
        let Some(ph_ref) = self.pending_holds.get(pslot) else {
            return false;
        };
        if !ph_ref.active || ph_ref.token != token {
            return false;
        }
        let (
            acct_slot,
            line_slot,
            instrument,
            side,
            qty_lots,
            replaces_order,
            delta_open_orders,
            delta_reserved_cash,
            delta_reserved_base,
            delta_spot_res_cash,
            delta_buyback_cash,
            delta_buys,
            delta_sells,
            delta_frag_loss,
            delta_raw_loss_pos,
            delta_cash_buy,
            delta_cash_sell,
            applied_scope_notional,
            inst_lots_slots,
            in_ledger,
            prev_in_line,
            next_in_line,
            prev_resize_for_live,
            next_resize_for_live,
            linked_live_slot,
            scope_chain,
        ) = (
            ph_ref.acct_slot,
            ph_ref.line_slot,
            ph_ref.instrument,
            ph_ref.side,
            ph_ref.qty_lots,
            ph_ref.replaces_order,
            ph_ref.delta_open_orders,
            ph_ref.delta_reserved_cash,
            ph_ref.delta_reserved_base,
            ph_ref.delta_spot_res_cash,
            ph_ref.delta_buyback_cash,
            ph_ref.delta_buys,
            ph_ref.delta_sells,
            ph_ref.delta_frag_loss,
            ph_ref.delta_raw_loss_pos,
            ph_ref.delta_cash_buy,
            ph_ref.delta_cash_sell,
            ph_ref.applied_scope_notional,
            ph_ref.inst_lots_slots,
            ph_ref.in_pending_scope_ledger,
            ph_ref.prev_in_line,
            ph_ref.next_in_line,
            ph_ref.prev_resize_for_live,
            ph_ref.next_resize_for_live,
            ph_ref.linked_live_slot,
            ph_ref.scope_chain,
        );
        if in_ledger {
            let (scope_buys, scope_sells) = if replaces_order.is_none() {
                match side {
                    Side::Buy => (qty_lots, 0),
                    Side::Sell => (0, qty_lots),
                }
            } else {
                (delta_buys, delta_sells)
            };
            self.pending_scope_ledger.sub_pending(
                &scope_chain,
                instrument,
                side,
                delta_open_orders,
                scope_buys,
                scope_sells,
                applied_scope_notional,
                &inst_lots_slots,
            );
        } else if self.unflushed_pending_slot == Some(pslot) {
            self.unflushed_pending_slot = None;
        }
        if let Some(live_slot) = linked_live_slot {
            if let Some(prev_r) = prev_resize_for_live {
                self.pending_holds[prev_r].next_resize_for_live = next_resize_for_live;
            } else {
                self.live_orders[live_slot].pending_resize_head = next_resize_for_live;
            }
            if let Some(next_r) = next_resize_for_live {
                self.pending_holds[next_r].prev_resize_for_live = prev_resize_for_live;
            }
        }
        {
            let p = &mut self.pending_holds[pslot];
            p.active = false;
            p.in_pending_scope_ledger = false;
            p.prev_in_line = None;
            p.next_in_line = None;
            p.applied_scope_notional = 0;
            p.prev_resize_for_live = None;
            p.next_resize_for_live = None;
            p.linked_live_slot = None;
        }

        if let Some(prev_s) = prev_in_line {
            self.pending_holds[prev_s].next_in_line = next_in_line;
        } else {
            self.acct_lines[line_slot].head_pending_in_line = next_in_line;
        }
        if let Some(next_s) = next_in_line {
            self.pending_holds[next_s].prev_in_line = prev_in_line;
        }

        {
            let acct = &mut self.accounts[acct_slot];
            acct.pending_reserved_cash -= delta_reserved_cash;
            acct.pending_reserved_base -= delta_reserved_base;
            acct.pending_spot_res_cash -= delta_spot_res_cash;
            acct.pending_buyback_cash -= delta_buyback_cash;
            acct.pending_open_orders = acct.pending_open_orders.saturating_sub(delta_open_orders);
        }

        {
            let l = &mut self.acct_lines[line_slot];
            l.pending_buys -= delta_buys;
            l.pending_sells -= delta_sells;
            l.pending_frag_loss -= delta_frag_loss;
            l.pending_raw_loss_pos -= delta_raw_loss_pos;
            l.pending_cash_buy -= delta_cash_buy;
            l.pending_cash_sell -= delta_cash_sell;
            l.pending_base -= delta_reserved_base;
            l.pending_order_count = l.pending_order_count.saturating_sub(1);
        }
        if recompute_cache {
            self.update_line_cached_req(acct_slot, line_slot);
        }
        if allow_free_line {
            self.maybe_free_line(acct_slot, line_slot);
        }

        self.free_pending_slots.push(pslot);
        self.active_pending_count = self.active_pending_count.saturating_sub(1);
        true
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn apply_live_order_to_line_slot(
        &mut self,
        acct_slot: usize,
        line_slot: usize,
        kind: InstrumentKind,
        side: Side,
        remaining_lots: u64,
        reserved_base: u128,
        frag_loss_quanta: i128,
        raw_loss_quanta: i128,
        cash_net_quanta: i128,
        mark_price_ticks: u128,
        index_price_ticks: u128,
        lot_size: u128,
        contract_num: u128,
        contract_den: u128,
        mark_seq: u64,
        add: bool,
        update_cache: bool,
        allow_free: bool,
    ) {
        let is_non_spot = kind != InstrumentKind::Spot;
        {
            let l = &mut self.acct_lines[line_slot];
            if add {
                let prev_order_count = l.live_order_count.saturating_add(l.pending_order_count);
                l.live_order_count = l.live_order_count.saturating_add(1);
                l.committed_base += reserved_base;
                if is_non_spot {
                    match side {
                        Side::Buy => {
                            l.resting_buys += remaining_lots;
                            l.resting_cash_buy += cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells += remaining_lots;
                            l.resting_cash_sell += cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss += frag_loss_quanta;
                    l.resting_raw_loss_pos += raw_loss_quanta.max(0);
                }
                l.kind = kind;
                l.lot_size = lot_size;
                l.contract_num = contract_num;
                l.contract_den = contract_den;
                if prev_order_count == 0 || l.last_mark_seq == mark_seq {
                    l.mark_price_ticks = mark_price_ticks;
                    l.index_price_ticks = index_price_ticks;
                    l.last_mark_seq = mark_seq;
                }
            } else {
                l.live_order_count = l.live_order_count.saturating_sub(1);
                l.committed_base = l.committed_base.saturating_sub(reserved_base);
                if is_non_spot {
                    match side {
                        Side::Buy => {
                            l.resting_buys = l.resting_buys.saturating_sub(remaining_lots);
                            l.resting_cash_buy -= cash_net_quanta;
                        }
                        Side::Sell => {
                            l.resting_sells = l.resting_sells.saturating_sub(remaining_lots);
                            l.resting_cash_sell -= cash_net_quanta;
                        }
                    }
                    l.resting_frag_loss -= frag_loss_quanta;
                    l.resting_raw_loss_pos -= raw_loss_quanta.max(0);
                }
            }
        }
        if add {
            self.sync_line_inst_watch(line_slot);
        }
        if update_cache {
            self.update_line_cached_req(acct_slot, line_slot);
        }
        if !add && allow_free {
            self.maybe_free_line(acct_slot, line_slot);
        }
    }

    #[inline]
    fn mint_token(&mut self, pslot: usize) -> Result<(u64, u64), RejectReason> {
        if pslot >= (1 << 24) {
            return Err(RejectReason::ArithmeticOverflow);
        }
        let mut slot_gen = self.pending_holds.get(pslot).map_or(1, |p| p.next_gen);
        let mut raw_token = ((slot_gen & 0x0000_00FF_FFFF_FFFF) << 24) | (pslot as u64);
        if raw_token == 0 {
            slot_gen = slot_gen.wrapping_add(1);
            raw_token = ((slot_gen & 0x0000_00FF_FFFF_FFFF) << 24) | (pslot as u64);
        }
        let next_gen = slot_gen.wrapping_add(1);
        if let Some(slot) = self.pending_holds.get_mut(pslot) {
            slot.next_gen = next_gen;
        }
        Ok((raw_token, next_gen))
    }

    #[inline]
    fn invalidate_rule_cache_bodies(&mut self, epoch: u64) {
        let next_gen = self.rule_cache_generation.wrapping_add(1);
        if next_gen == 0 {
            self.rule_cache_tags.fill(RuleCacheTag::default());
            self.rule_cache_lru.fill(0);
            self.rule_cache_generation = 1;
        } else {
            self.rule_cache_generation = next_gen;
        }
        self.rule_cache_body_epoch = epoch;
        self.rule_cache_bodies_len = 0;
        self.rule_cache_free_bodies.clear();
    }

    #[inline]
    const fn plru4_touch(state: u8, way: usize) -> u8 {
        match way {
            0 => (state & 0b100) | 0b011,
            1 => (state & 0b100) | 0b001,
            2 => (state & 0b010) | 0b100,
            _ => state & 0b010,
        }
    }

    #[inline]
    const fn plru4_victim(state: u8) -> usize {
        if (state & 1) == 0 {
            ((state >> 1) & 1) as usize
        } else {
            2 | (((state >> 2) & 1) as usize)
        }
    }

    #[inline]
    fn ctx_cache_set(ctx: &RiskContext, mask: usize) -> usize {
        let h = mix_u64(
            ctx.venue.0
                ^ mix_u64(ctx.account.0).rotate_left(13)
                ^ mix_u64(ctx.strategy.0).rotate_left(29)
                ^ mix_u64(ctx.underlying.0).rotate_left(41)
                ^ mix_u64(ctx.instrument.0).rotate_left(53),
        );
        (h as usize) & mask
    }

    #[inline]
    fn get_or_compile_rule(&mut self, ctx: &RiskContext) -> Option<usize> {
        let set = Self::ctx_cache_set(ctx, self.rule_cache_mask);
        let base = set << 2;
        let epoch = self.hierarchy.config_epoch();
        let cache_gen = self.rule_cache_generation;
        let tags = &self.rule_cache_tags[base..base + RULE_CACHE_WAYS];
        for (way, tag) in tags.iter().enumerate() {
            if tag.valid != 0 && tag.cache_gen == cache_gen && tag.epoch == epoch && tag.ctx == *ctx
            {
                self.rule_cache_lru[set] = Self::plru4_touch(self.rule_cache_lru[set], way);
                return (tag.body_idx != RULE_BODY_NOOP).then_some(tag.body_idx as usize);
            }
        }
        self.compile_and_cache_rule(ctx, set, base, epoch)
    }

    #[cold]
    #[inline(never)]
    fn compile_and_cache_rule(
        &mut self,
        ctx: &RiskContext,
        set: usize,
        base: usize,
        epoch: u64,
    ) -> Option<usize> {
        if self.rule_cache_body_epoch != epoch {
            self.invalidate_rule_cache_bodies(epoch);
        }
        let cache_gen = self.rule_cache_generation;
        let victim_way = {
            let tags = &self.rule_cache_tags[base..base + RULE_CACHE_WAYS];
            let mut free_way = None;
            for (way, tag) in tags.iter().enumerate() {
                if tag.valid == 0 || tag.cache_gen != cache_gen || tag.epoch != epoch {
                    free_way = Some(way);
                    break;
                }
            }
            free_way.unwrap_or_else(|| Self::plru4_victim(self.rule_cache_lru[set]))
        };

        let compiled = self.hierarchy.compile_rule(ctx);
        let is_noop = compiled.scalar.kill_switch == KillSwitchMode::Active
            && !compiled.scalar.restricted
            && compiled.scalar.max_order_qty.is_none()
            && compiled.scalar.max_order_notional.is_none()
            && compiled.scalar.price_band_bps.is_none()
            && compiled.scalar.max_md_age_ns.is_none()
            && compiled.aggregates.as_slice().is_empty();

        let idx = base + victim_way;
        let old_tag = self.rule_cache_tags[idx];
        let old_live_body = if old_tag.valid != 0
            && old_tag.cache_gen == cache_gen
            && old_tag.body_idx != RULE_BODY_NOOP
        {
            Some(old_tag.body_idx)
        } else {
            None
        };

        let body_idx = if is_noop {
            if let Some(old_idx) = old_live_body {
                self.rule_cache_free_bodies.push(old_idx);
            }
            RULE_BODY_NOOP
        } else if let Some(old_idx) = old_live_body {
            self.rule_cache_bodies[old_idx as usize] = compiled;
            old_idx
        } else if let Some(free_idx) = self.rule_cache_free_bodies.pop() {
            self.rule_cache_bodies[free_idx as usize] = compiled;
            free_idx
        } else {
            let slot = self.rule_cache_bodies_len;
            let idx_u32 = u32::try_from(slot).expect("rule cache body count exceeds u32::MAX - 1");
            assert!(idx_u32 != RULE_BODY_NOOP);
            if slot < self.rule_cache_bodies.len() {
                self.rule_cache_bodies[slot] = compiled;
            } else {
                self.rule_cache_bodies.push(compiled);
            }
            self.rule_cache_bodies_len = slot + 1;
            idx_u32
        };

        self.rule_cache_tags[idx] = RuleCacheTag {
            ctx: *ctx,
            cache_gen,
            epoch,
            body_idx,
            valid: 1,
        };
        self.rule_cache_lru[set] = Self::plru4_touch(self.rule_cache_lru[set], victim_way);
        if is_noop {
            None
        } else {
            Some(body_idx as usize)
        }
    }

    /// Reserves collateral/limits for a candidate new order, skipping the host
    /// `open_positions` sweep when `positions_version` matches the account's last
    /// synchronized version (**I10**, #27).
    ///
    /// # Errors
    /// Returns [`RejectReason`] when risk, collateral, or input invariants reject the order.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_with_positions_version(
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
            Some(positions_version),
            None,
        )
    }

    /// Evaluates an in-flight replace from host-supplied `old` shape to `new_shape`,
    /// skipping the host `open_positions` sweep when `positions_version` matches the
    /// account's last synchronized version (**I10**, #27).
    ///
    /// # Errors
    /// Returns [`RejectReason`] when risk, collateral, or input invariants reject the resize.
    #[allow(clippy::too_many_arguments)]
    pub fn resize_with_positions_version(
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
            Some(positions_version),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resize_inner(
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
        positions_version: Option<u64>,
    ) -> Result<AdmissionHold, RejectReason> {
        let Some(slot) = self.find_slot(order_id) else {
            return Err(RejectReason::InvalidState);
        };
        let (
            prev,
            live_active,
            has_pending_resize,
            live_acct,
            live_acct_slot,
            live_line_slot,
            live_mark_seq,
            live_rem_lots,
            live_scope_chain,
        ) = {
            let live = &self.live_orders[slot];
            (
                live.order,
                live.active,
                live.has_pending_resize(),
                live.account,
                live.acct_slot,
                live.line_slot,
                live.mark_seq,
                live.remaining_lots,
                live.scope_chain,
            )
        };
        if !live_active
            || has_pending_resize
            || ctx.account != live_acct
            || ctx.instrument != prev.instrument_id
            || ctx.scope_chain() != live_scope_chain
            || old.side != prev.side
            || old.qty_lots != live_rem_lots
            || old.limit_price_ticks != prev.limit_price_ticks
            || new_shape.qty_lots == 0
        {
            return Err(RejectReason::InvalidState);
        }

        let can_skip_positions_read = oracle.is_none()
            && positions_version.is_some_and(|ver| {
                self.accounts[live_acct_slot].last_positions_version == Some(ver)
            });
        let (cur_mark, cur_index, prefetched_positions) = if let Some(q) = quote {
            (q.mark_ticks.unwrap_or(q.index_ticks), q.index_ticks, None)
        } else if can_skip_positions_read {
            let (m, idx) = if let Some(me) = self.get_mark(prev.instrument_id) {
                (me.mark_price_ticks, me.index_price_ticks)
            } else if let Some(l) = self.acct_lines.get(live_line_slot).filter(|l| {
                l.active
                    && l.account == live_acct
                    && l.instrument_id == prev.instrument_id
                    && l.last_mark_seq >= live_mark_seq
                    && (l.kind == InstrumentKind::Option || l.mark_price_ticks != 0)
            }) {
                (l.mark_price_ticks, l.index_price_ticks)
            } else {
                (prev.mark_price_ticks, prev.index_price_ticks)
            };
            (m, idx, None)
        } else {
            let positions = account_exposure
                .open_positions(ctx.account)
                .map_err(|_| RejectReason::InvalidState)?;
            let pos_for_inst = positions
                .iter()
                .find(|p| p.instrument_id == prev.instrument_id);
            let (m, idx) = if let Some(pos) = pos_for_inst.filter(|p| {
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
            (m, idx, Some(positions))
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
            positions_version,
            prefetched_positions,
        )?;
        self.scope_orders.record_message(&ctx.scope_chain());
        Ok(hold)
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
                        if let Some(me) = self.get_mark(hold.instrument) {
                            if self.acct_lines[prev_line_slot].last_mark_seq != me.seq {
                                self.mark_line_dirty(prev_acct_slot, prev_line_slot);
                            }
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
        if let Some(me) = self.get_mark(hold.instrument) {
            if self.acct_lines[line_slot].last_mark_seq != me.seq {
                self.mark_line_dirty(acct_slot, line_slot);
            }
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
                        self.config.cash_quantum,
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
                            self.config.cash_quantum,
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
                                self.config.cash_quantum,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{ScopeAggregateThresholds, ScopeLimits};

    #[test]
    fn rule_cache_tag_size_and_compact_footprint() {
        assert!(core::mem::size_of::<RuleCacheTag>() <= 64);

        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers.clone())
            .unwrap()
            .0;
        assert_eq!(
            gate.rule_cache_tags.len(),
            DEFAULT_RULE_CACHE_SETS * RULE_CACHE_WAYS
        );
        assert_eq!(gate.rule_cache_lru.len(), DEFAULT_RULE_CACHE_SETS);
        assert!(gate.rule_cache_bodies.is_empty());
        assert_eq!(gate.rule_cache_bodies_len, 0);
        assert_eq!(gate.rule_cache_generation, 1);
        assert_eq!(
            gate.rule_cache_tags.capacity() * core::mem::size_of::<RuleCacheTag>()
                + gate.rule_cache_lru.capacity(),
            DEFAULT_RULE_CACHE_SETS * RULE_CACHE_WAYS * core::mem::size_of::<RuleCacheTag>()
                + DEFAULT_RULE_CACHE_SETS
        );

        // Configured capacities scale set count up to 4_096 sets (16_384 ways).
        let sized_gate = AdmissionGate::with_capacities(
            AdmissionGateConfig::default(),
            tiers,
            16_384,
            16_384,
            16_384,
            16_384,
        )
        .unwrap()
        .0;
        assert_eq!(sized_gate.rule_cache_lru.len(), 4_096);
        assert_eq!(sized_gate.rule_cache_tags.len(), 4_096 * RULE_CACHE_WAYS);

        gate.reserve_rule_cache_capacity(131_072);
        assert_eq!(gate.rule_cache_tags.len(), 131_072);
        assert_eq!(gate.rule_cache_lru.len(), 32_768);
        let probe_bytes = gate.rule_cache_tags.capacity() * core::mem::size_of::<RuleCacheTag>()
            + gate.rule_cache_lru.capacity();
        assert!(
            probe_bytes <= 131_072 * 64 + 32_768,
            "131k-slot rule cache probe footprint exceeded ~8 MiB: {probe_bytes} bytes"
        );
        assert!(gate.rule_cache_bodies.is_empty());

        let cloned = gate.clone();
        assert_eq!(cloned.rule_cache_tags.len(), gate.rule_cache_tags.len());
        assert_eq!(cloned.rule_cache_lru.len(), gate.rule_cache_lru.len());
        assert_eq!(cloned.rule_cache_mask, gate.rule_cache_mask);
        assert!(cloned.rule_cache_bodies.capacity() >= gate.rule_cache_bodies.capacity());
        assert!(cloned.rule_cache_free_bodies.capacity() >= gate.rule_cache_free_bodies.capacity());
        assert_eq!(cloned.rule_cache_bodies_len, 0);
        assert_eq!(cloned.rule_cache_generation, 1);
    }

    #[test]
    fn rule_cache_direct_body_reuse_pre_reserve_and_epoch_reset() {
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
            .unwrap()
            .0;
        gate.reserve_rule_cache_with_bodies(8_192, 4_096);
        assert_eq!(gate.rule_cache_tags.len(), 8_192);
        assert!(gate.rule_cache_bodies.capacity() >= 4_096);
        let bodies_ptr_before = gate.rule_cache_bodies.as_ptr();
        let bodies_cap_before = gate.rule_cache_bodies.capacity();

        // NOOP contexts store RULE_BODY_NOOP and allocate 0 bodies.
        for s in 1..=500_u64 {
            let c = RiskContext {
                venue: VenueId(1),
                account: AccountId(1),
                strategy: StrategyId(s),
                underlying: UnderlyingId(1),
                instrument: InstrumentId(1),
            };
            assert!(gate.get_or_compile_rule(&c).is_none());
        }
        assert_eq!(gate.rule_cache_bodies_len, 0);

        // First-touch contexts with distinct limits cause 0 body reallocations after reserve_rule_cache_with_bodies.
        for s in 1..=3_000_u64 {
            gate.hierarchy_mut()
                .set_scope_limits(
                    ScopeKey::Strategy(StrategyId(s)),
                    ScopeLimits {
                        aggregates: ScopeAggregateThresholds {
                            max_open_orders: Some(10),
                            ..ScopeAggregateThresholds::default()
                        },
                        ..ScopeLimits::default()
                    },
                )
                .unwrap();
        }
        for s in 1..=3_000_u64 {
            let c = RiskContext {
                venue: VenueId(1),
                account: AccountId(1),
                strategy: StrategyId(s),
                underlying: UnderlyingId(1),
                instrument: InstrumentId(1),
            };
            assert!(gate.get_or_compile_rule(&c).is_some());
        }
        let gen_before = gate.rule_cache_generation;
        assert_eq!(gate.rule_cache_bodies.as_ptr(), bodies_ptr_before);
        assert_eq!(gate.rule_cache_bodies.capacity(), bodies_cap_before);
        assert!(gate.rule_cache_bodies_len <= 3_000);

        // Epoch change bumps rule_cache_generation and resets rule_cache_bodies_len in O(1) while retaining capacity.
        gate.hierarchy_mut()
            .set_scope_limits(
                ScopeKey::Global,
                ScopeLimits {
                    max_order_qty: Some(100),
                    ..ScopeLimits::default()
                },
            )
            .unwrap();
        let c1 = RiskContext {
            venue: VenueId(1),
            account: AccountId(1),
            strategy: StrategyId(1),
            underlying: UnderlyingId(1),
            instrument: InstrumentId(1),
        };
        assert_eq!(gate.get_or_compile_rule(&c1), Some(0));
        assert_eq!(gate.rule_cache_generation, gen_before + 1);
        assert_eq!(gate.rule_cache_bodies_len, 1);
        assert_eq!(gate.rule_cache_bodies.as_ptr(), bodies_ptr_before);
        assert_eq!(gate.rule_cache_bodies.capacity(), bodies_cap_before);

        // Force heavy evictions (10,000 contexts in 8,192 slots) and alternating NOOP/non-NOOP:
        // body pool never grows beyond tag count.
        gate.hierarchy_mut()
            .set_scope_limits(ScopeKey::Global, ScopeLimits::default())
            .unwrap();
        for s in 1..=10_000_u64 {
            let c = RiskContext {
                venue: VenueId(1),
                account: AccountId(if s % 5 == 0 { 999 } else { 1 }),
                strategy: StrategyId(s),
                underlying: UnderlyingId(1),
                instrument: InstrumentId(1),
            };
            let res = gate.get_or_compile_rule(&c);
            if s <= 3_000 {
                assert!(res.is_some());
            } else {
                assert!(res.is_none());
            }
        }
        assert!(
            gate.rule_cache_bodies_len <= gate.rule_cache_tags.len(),
            "body pool grew beyond tag count: {} vs {}",
            gate.rule_cache_bodies_len,
            gate.rule_cache_tags.len()
        );
    }

    #[test]
    fn mint_token_wraps_generation_without_zero_and_encodes_slot() {
        let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
        let mut gate = AdmissionGate::new(AdmissionGateConfig::default(), tiers)
            .unwrap()
            .0;

        let (t1, ng1) = gate.mint_token(42).unwrap();
        assert_ne!(t1, 0);
        assert_eq!(t1 & 0x00FF_FFFF, 42);
        assert_eq!(t1 & 0xFFFF_FFFF_FF00_0000, 1_u64 << 24);
        assert_eq!(ng1, 2);

        // Slot >= 2^24 is rejected with ArithmeticOverflow.
        assert_eq!(
            gate.mint_token(1 << 24).unwrap_err(),
            RejectReason::ArithmeticOverflow
        );

        // Reserve and rollback once so slot 0 exists in `pending_holds`, then drive 40-bit wrap.
        gate.pending_holds.push(PendingHold {
            token: 0,
            next_gen: 0x0000_00FF_FFFF_FFFF,
            account: AccountId(1),
            acct_slot: 0,
            instrument: InstrumentId(1),
            line_slot: 0,
            kind: InstrumentKind::LinearFutureOrPerp,
            side: Side::Buy,
            qty_lots: 1,
            limit_price_ticks: 100,
            mark_price_ticks: 100,
            index_price_ticks: 100,
            lot_size: 1,
            contract_num: 1,
            contract_den: 1,
            tick_size: 1,
            order_notional: 100,
            scope_chain: RiskContext {
                venue: VenueId(1),
                account: AccountId(1),
                strategy: StrategyId(1),
                underlying: UnderlyingId(1),
                instrument: InstrumentId(1),
            }
            .scope_chain(),
            frag_loss_quanta: 0,
            raw_loss_quanta: 0,
            d_lot: 0,
            per_lot_fee_slack: 0,
            sell_fee_bound: SellFeeBound::NonIncreasing,
            res_excluded: false,
            res_quanta: 0,
            buyback_reserved_cash: 0,
            replaces_order: None,
            delta_open_orders: 0,
            reserved_cash: 0,
            reserved_base: 0,
            delta_reserved_cash: 0,
            delta_reserved_base: 0,
            delta_spot_res_cash: 0,
            delta_buyback_cash: 0,
            delta_buys: 0,
            delta_sells: 0,
            delta_frag_loss: 0,
            delta_raw_loss_pos: 0,
            delta_cash_buy: 0,
            delta_cash_sell: 0,
            mark_seq: 0,
            applied_scope_notional: 0,
            inst_lots_slots: [usize::MAX; 6],
            in_pending_scope_ledger: false,
            active: false,
            prev_in_line: None,
            next_in_line: None,
            prev_resize_for_live: None,
            next_resize_for_live: None,
            linked_live_slot: None,
        });

        let (t_max, ng_after_max) = gate.mint_token(0).unwrap();
        assert_eq!(
            t_max & 0xFFFF_FFFF_FF00_0000,
            0x0000_00FF_FFFF_FFFF_u64 << 24
        );
        assert_eq!(t_max & 0x00FF_FFFF, 0);
        assert_eq!(ng_after_max, 1_u64 << 40);

        let (t_wrap, ng_after_wrap) = gate.mint_token(0).unwrap();
        assert_ne!(t_wrap, 0);
        assert_eq!(t_wrap & 0x00FF_FFFF, 0);
        assert!(ng_after_wrap > ng_after_max);

        // Even when gen40 == 0 on slot 0, raw_token == 0 is skipped regardless of gate_id.
        gate.pending_holds[0].next_gen = 1_u64 << 40;
        let (t_nonzero, ng_nonzero) = gate.mint_token(0).unwrap();
        assert_eq!(t_nonzero, 1_u64 << 24);
        assert_eq!(ng_nonzero, (1_u64 << 40) + 2);
    }
}
