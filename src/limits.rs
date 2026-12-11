//! Hierarchical limits, scalar vs scope-aggregated rules, price bands/LULD,
//! admission-owned `ScopeOrderLedger`, and short-locate borrow tracking (ADR 0004).

use std::collections::BTreeMap;

use crate::rate_limit::{OtrConfig, check_otr};
use crate::traits::AccountExposureView;
use crate::types::{
    AccountId, AssetId, InstrumentId, KillSwitchMode, NewOrderInput, ReferenceQuote, RejectReason,
    RiskError, ScopeKey, Side, TimestampNs,
};

#[inline]
pub(crate) const fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(crate) trait SlotKey: Copy + Eq {
    fn hash_u64(self) -> u64;
}

impl SlotKey for u64 {
    #[inline]
    fn hash_u64(self) -> u64 {
        mix_u64(self)
    }
}

impl SlotKey for ScopeKey {
    #[inline]
    fn hash_u64(self) -> u64 {
        let (tag, id) = match self {
            Self::Global => (0_u64, 0_u64),
            Self::Venue(v) => (1, v.0),
            Self::Account(a) => (2, a.0),
            Self::Strategy(s) => (3, s.0),
            Self::Underlying(u) => (4, u.0),
            Self::Instrument(i) => (5, i.0),
        };
        mix_u64(id ^ tag.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }
}

impl SlotKey for (ScopeKey, InstrumentId) {
    #[inline]
    fn hash_u64(self) -> u64 {
        mix_u64(self.0.hash_u64() ^ mix_u64(self.1.0).rotate_left(17))
    }
}

const EMPTY_FREE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
enum Bucket<K> {
    Empty,
    Occupied { key: K, slot: u32 },
}

#[derive(Debug, Clone, Copy)]
enum SlabSlot<V> {
    Occupied(V),
    Free { next_free: u32 },
}

/// Deterministic SplitMix64 open-addressing hash map backed by a dense slab with
/// an intrusive free list and tombstone-free backward-shift deletion.
#[derive(Debug, Clone)]
pub(crate) struct SlotMap<K: SlotKey, V> {
    buckets: Vec<Bucket<K>>,
    slab: Vec<SlabSlot<V>>,
    free_head: u32,
    len: usize,
}

impl<K: SlotKey, V> Default for SlotMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: SlotKey, V: PartialEq> PartialEq for SlotMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len {
            return false;
        }
        self.iter().all(|(k, v)| other.get(*k) == Some(v))
    }
}

impl<K: SlotKey, V: Eq> Eq for SlotMap<K, V> {}

impl<K: SlotKey, V> SlotMap<K, V> {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            buckets: Vec::new(),
            slab: Vec::new(),
            free_head: EMPTY_FREE,
            len: 0,
        }
    }

    #[cfg_attr(not(feature = "serde"), allow(dead_code))]
    #[must_use]
    pub(crate) fn with_capacity(expected_items: usize) -> Self {
        let mut map = Self::new();
        map.reserve(expected_items);
        map
    }

    #[inline]
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    #[must_use]
    pub(crate) fn slab_len(&self) -> usize {
        self.slab.len()
    }

    pub(crate) fn reserve(&mut self, additional: usize) {
        let target_len = self.len.saturating_add(additional);
        if target_len == 0 {
            return;
        }
        let required_buckets = target_len.saturating_mul(2).max(16).next_power_of_two();
        if self.buckets.len() < required_buckets {
            self.rehash(required_buckets);
        }
        let free_slots = self.slab.len().saturating_sub(self.len);
        if additional > free_slots {
            self.slab.reserve(additional - free_slots);
        }
    }

    #[cold]
    fn rehash(&mut self, new_cap: usize) {
        let cap = new_cap.max(16).next_power_of_two();
        let mask = cap - 1;
        let mut new_buckets = vec![Bucket::Empty; cap];
        for b in &self.buckets {
            if let Bucket::Occupied { key, slot } = *b {
                let mut idx = (key.hash_u64() as usize) & mask;
                while !matches!(new_buckets[idx], Bucket::Empty) {
                    idx = (idx + 1) & mask;
                }
                new_buckets[idx] = Bucket::Occupied { key, slot };
            }
        }
        self.buckets = new_buckets;
    }

    fn alloc_slot(&mut self, value: V) -> u32 {
        if self.free_head != EMPTY_FREE {
            let slot = self.free_head;
            if let SlabSlot::Free { next_free } = self.slab[slot as usize] {
                self.free_head = next_free;
                self.slab[slot as usize] = SlabSlot::Occupied(value);
                return slot;
            }
        }
        let slot = u32::try_from(self.slab.len()).unwrap_or(EMPTY_FREE - 1);
        self.slab.push(SlabSlot::Occupied(value));
        slot
    }

    #[inline]
    pub(crate) fn get(&self, key: K) -> Option<&V> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
        loop {
            match self.buckets[idx] {
                Bucket::Occupied { key: k, slot } if k == key => {
                    return match &self.slab[slot as usize] {
                        SlabSlot::Occupied(v) => Some(v),
                        SlabSlot::Free { .. } => None,
                    };
                }
                Bucket::Occupied { .. } => idx = (idx + 1) & mask,
                Bucket::Empty => return None,
            }
        }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, key: K) -> Option<&mut V> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.buckets.len() - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
        let slot = loop {
            match self.buckets[idx] {
                Bucket::Occupied { key: k, slot } if k == key => break slot as usize,
                Bucket::Occupied { .. } => idx = (idx + 1) & mask,
                Bucket::Empty => return None,
            }
        };
        match &mut self.slab[slot] {
            SlabSlot::Occupied(v) => Some(v),
            SlabSlot::Free { .. } => None,
        }
    }

    pub(crate) fn insert(&mut self, key: K, value: V) -> Option<V> {
        if !self.buckets.is_empty() {
            let mask = self.buckets.len() - 1;
            let mut idx = (key.hash_u64() as usize) & mask;
            let mut found_slot = None;
            loop {
                match self.buckets[idx] {
                    Bucket::Occupied { key: k, slot } if k == key => {
                        found_slot = Some(slot as usize);
                        break;
                    }
                    Bucket::Occupied { .. } => idx = (idx + 1) & mask,
                    Bucket::Empty => break,
                }
            }
            if let Some(slot) = found_slot {
                let prev = core::mem::replace(&mut self.slab[slot], SlabSlot::Occupied(value));
                return match prev {
                    SlabSlot::Occupied(v) => Some(v),
                    SlabSlot::Free { .. } => None,
                };
            }
        }
        if self.buckets.is_empty() || (self.len + 1).saturating_mul(2) > self.buckets.len() {
            let new_cap = (self.buckets.len() * 2).max(16);
            self.rehash(new_cap);
        }
        let mask = self.buckets.len() - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
        while !matches!(self.buckets[idx], Bucket::Empty) {
            idx = (idx + 1) & mask;
        }
        let slot = self.alloc_slot(value);
        self.buckets[idx] = Bucket::Occupied { key, slot };
        self.len += 1;
        None
    }

    #[inline]
    pub(crate) fn get_or_insert_with(
        &mut self,
        key: K,
        make_default: impl FnOnce() -> V,
    ) -> &mut V {
        let found_slot = if !self.buckets.is_empty() {
            let mask = self.buckets.len() - 1;
            let mut idx = (key.hash_u64() as usize) & mask;
            loop {
                match self.buckets[idx] {
                    Bucket::Occupied { key: k, slot } if k == key => break Some(slot as usize),
                    Bucket::Occupied { .. } => idx = (idx + 1) & mask,
                    Bucket::Empty => break None,
                }
            }
        } else {
            None
        };

        let slot = if let Some(slot) = found_slot {
            slot
        } else {
            if self.buckets.is_empty() || (self.len + 1).saturating_mul(2) > self.buckets.len() {
                let new_cap = (self.buckets.len() * 2).max(16);
                self.rehash(new_cap);
            }
            let mask = self.buckets.len() - 1;
            let mut idx = (key.hash_u64() as usize) & mask;
            while !matches!(self.buckets[idx], Bucket::Empty) {
                idx = (idx + 1) & mask;
            }
            let new_slot = self.alloc_slot(make_default());
            self.buckets[idx] = Bucket::Occupied {
                key,
                slot: new_slot,
            };
            self.len += 1;
            new_slot as usize
        };

        match &mut self.slab[slot] {
            SlabSlot::Occupied(v) => v,
            SlabSlot::Free { .. } => {
                panic!("occupied bucket must point to occupied slab slot")
            }
        }
    }

    pub(crate) fn remove(&mut self, key: K) -> Option<V> {
        if self.buckets.is_empty() {
            return None;
        }
        let cap = self.buckets.len();
        let mask = cap - 1;
        let mut idx = (key.hash_u64() as usize) & mask;
        let removed_slot = loop {
            match self.buckets[idx] {
                Bucket::Occupied { key: k, slot } if k == key => break slot,
                Bucket::Occupied { .. } => idx = (idx + 1) & mask,
                Bucket::Empty => return None,
            }
        };
        self.buckets[idx] = Bucket::Empty;
        self.len -= 1;

        let mut hole = idx;
        let mut cur = (hole + 1) & mask;
        while let Bucket::Occupied { key: k, slot } = self.buckets[cur] {
            let natural = (k.hash_u64() as usize) & mask;
            let dist_hole = hole.wrapping_sub(natural) & mask;
            let dist_cur = cur.wrapping_sub(natural) & mask;
            if dist_hole < dist_cur {
                self.buckets[hole] = Bucket::Occupied { key: k, slot };
                self.buckets[cur] = Bucket::Empty;
                hole = cur;
            }
            cur = (cur + 1) & mask;
        }

        let prev = core::mem::replace(
            &mut self.slab[removed_slot as usize],
            SlabSlot::Free {
                next_free: self.free_head,
            },
        );
        self.free_head = removed_slot;
        match prev {
            SlabSlot::Occupied(v) => Some(v),
            SlabSlot::Free { .. } => None,
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.buckets.iter().filter_map(|b| match b {
            Bucket::Occupied { key, slot } => match &self.slab[*slot as usize] {
                SlabSlot::Occupied(v) => Some((key, v)),
                SlabSlot::Free { .. } => None,
            },
            Bucket::Empty => None,
        })
    }
}

#[cfg(feature = "serde")]
impl<K, V> serde::Serialize for SlotMap<K, V>
where
    K: SlotKey + Ord + serde::Serialize,
    V: serde::Serialize,
{
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries: Vec<(&K, &V)> = self.iter().collect();
        entries.sort_unstable_by_key(|(ka, _)| *ka);
        serializer.collect_seq(entries)
    }
}

#[cfg(feature = "serde")]
impl<'de, K, V> serde::Deserialize<'de> for SlotMap<K, V>
where
    K: SlotKey + serde::Deserialize<'de>,
    V: serde::Deserialize<'de>,
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries = <Vec<(K, V)> as serde::Deserialize>::deserialize(deserializer)?;
        let mut map = Self::with_capacity(entries.len());
        for (k, v) in entries {
            map.insert(k, v);
        }
        Ok(map)
    }
}

#[cfg(feature = "serde")]
pub(crate) mod map_as_vec {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, K, V>(map: &BTreeMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K: Serialize,
        V: Serialize,
    {
        serializer.collect_seq(map.iter())
    }

    pub fn deserialize<'de, D, K, V>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        D: Deserializer<'de>,
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
    {
        let entries = Vec::<(K, V)>::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

const BPS_SCALE: u128 = 10_000;

/// Per-order and per-scope thresholds assignable at any level of the 6-level hierarchy.
///
/// Contains NO override flag so child scopes can never relax stricter parent limits (**I6**).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeLimits {
    /// Operational mode at this scope.
    pub kill_switch: KillSwitchMode,
    /// Per-order scalar limits (`min`-composed down the hierarchy).
    pub max_order_qty: Option<u64>,
    /// Maximum single-order notional in quote quanta (`min`-composed).
    pub max_order_notional: Option<u128>,
    /// Price band deviation limit around reference price in basis points (`< 10_000`, `min`-composed).
    pub price_band_bps: Option<u32>,
    /// Maximum allowed market-data age in nanoseconds (`min`-composed).
    pub max_md_age_ns: Option<u64>,
    /// Scope-aggregated thresholds (checked independently per scope against that scope's totals).
    pub aggregates: ScopeAggregateThresholds,
    /// Optional OTR cap for non-exempt messages at this scope.
    pub otr: Option<OtrConfig>,
    /// When `true`, all non-cancel orders at this scope are blocked unless allowlisted.
    pub restricted: bool,
}

impl ScopeLimits {
    /// Validates static configuration invariants (e.g. `price_band_bps < 10_000`).
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] if `price_band_bps >= 10_000`.
    pub const fn validate(&self) -> Result<(), RiskError> {
        if let Some(band) = self.price_band_bps {
            if band >= 10_000 {
                return Err(RiskError::InvalidConfig(
                    "price_band_bps must be strictly less than 10_000",
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` if this scope declares at least one scope-aggregated limit.
    #[must_use]
    pub const fn has_aggregates(&self) -> bool {
        self.aggregates.max_open_orders.is_some()
            || self.aggregates.max_position_abs.is_some()
            || self.aggregates.max_gross_notional.is_some()
            || self.aggregates.max_net_notional.is_some()
            || self.aggregates.max_leverage_bps.is_some()
            || self.otr.is_some()
    }
}

/// Exposure thresholds evaluated against a specific scope's own aggregated state
/// rather than merged with `min` across levels (Codex #5, ADR 0004 §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeAggregateThresholds {
    /// Maximum concurrent resting orders allowed across this scope.
    pub max_open_orders: Option<u32>,
    /// Maximum absolute signed position on the target instrument within this scope.
    pub max_position_abs: Option<i128>,
    /// Maximum gross notional across all positions in this scope (quote quanta).
    pub max_gross_notional: Option<u128>,
    /// Maximum absolute net notional across all positions in this scope (quote quanta).
    pub max_net_notional: Option<u128>,
    /// Maximum leverage ratio in basis points (`10_000 == 1.0x`, `50_000 == 5.0x`).
    pub max_leverage_bps: Option<u32>,
}

/// Scalar limits merged by `min` / `stricter` along a 6-level `RiskContext` chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EffectiveOrderRule {
    /// Stricter `KillSwitchMode` across all 6 scopes.
    pub kill_switch: KillSwitchMode,
    /// Tightest `max_order_qty`.
    pub max_order_qty: Option<u64>,
    /// Tightest `max_order_notional`.
    pub max_order_notional: Option<u128>,
    /// Tightest `price_band_bps`.
    pub price_band_bps: Option<u32>,
    /// Tightest `max_md_age_ns`.
    pub max_md_age_ns: Option<u64>,
    /// True if any parent/instrument scope marked `restricted`.
    pub restricted: bool,
}

#[inline]
const fn min_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
const fn min_opt_u128(a: Option<u128>, b: Option<u128>) -> Option<u128> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[inline]
const fn min_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x < y { x } else { y }),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

impl EffectiveOrderRule {
    /// Merges a scope's scalar controls into `self` using `min` / `stricter` (**I6**).
    #[inline]
    pub const fn merge_scope(&mut self, scope: &ScopeLimits) {
        self.kill_switch = self.kill_switch.stricter(scope.kill_switch);
        self.max_order_qty = min_opt_u64(self.max_order_qty, scope.max_order_qty);
        self.max_order_notional = min_opt_u128(self.max_order_notional, scope.max_order_notional);
        self.price_band_bps = min_opt_u32(self.price_band_bps, scope.price_band_bps);
        self.max_md_age_ns = min_opt_u64(self.max_md_age_ns, scope.max_md_age_ns);
        self.restricted |= scope.restricted;
    }
}

/// Stack-allocated list of up to 6 `(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>)` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeThresholdList {
    entries: [(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>); 6],
    len: usize,
}

impl Default for ScopeThresholdList {
    fn default() -> Self {
        let dummy = (ScopeKey::Global, ScopeAggregateThresholds::default(), None);
        Self {
            entries: [dummy; 6],
            len: 0,
        }
    }
}

impl ScopeThresholdList {
    /// Appends a scope's aggregate thresholds and OTR rule if present.
    #[inline]
    pub fn push(
        &mut self,
        key: ScopeKey,
        thresholds: ScopeAggregateThresholds,
        otr: Option<OtrConfig>,
    ) {
        if self.len < 6 {
            self.entries[self.len] = (key, thresholds, otr);
            self.len += 1;
        }
    }

    /// Returns active scope threshold entries as a stack slice.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[(ScopeKey, ScopeAggregateThresholds, Option<OtrConfig>)] {
        &self.entries[..self.len]
    }
}

/// Compiled 6-level hierarchical risk rule (`Copy`, zero heap allocation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompiledScopeRule {
    /// Merged scalar controls along the hierarchy.
    pub scalar: EffectiveOrderRule,
    /// Per-scope aggregate thresholds evaluated individually per scope.
    pub aggregates: ScopeThresholdList,
    /// Gate configuration epoch when this rule was compiled.
    pub epoch: u64,
}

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
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < SCOPE_DENSE_LIMIT {
                return vec_ref.get(idx);
            }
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
        if let Ok(idx) = usize::try_from(raw_id) {
            if idx < SCOPE_DENSE_LIMIT {
                if idx >= vec_ref.len() {
                    vec_ref.resize(idx + 1, ScopeOrderStats::default());
                }
                return &mut vec_ref[idx];
            }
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
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        return self.global_inst.get(idx);
                    }
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        return self.instruments_inst.get(idx);
                    }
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
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        if idx >= self.global_inst.len() {
                            self.global_inst
                                .resize(idx + 1, ScopeInstrumentExposure::default());
                        }
                        return &mut self.global_inst[idx];
                    }
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        if idx >= self.instruments_inst.len() {
                            self.instruments_inst
                                .resize(idx + 1, ScopeInstrumentExposure::default());
                        }
                        return &mut self.instruments_inst[idx];
                    }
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
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        if let Some(exp) = self.global_inst.get_mut(idx) {
                            exp.apply_sub(side, lots, notional);
                        }
                        return;
                    }
                }
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < SCOPE_DENSE_LIMIT {
                        if let Some(exp) = self.instruments_inst.get_mut(idx) {
                            exp.apply_sub(side, lots, notional);
                        }
                        return;
                    }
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
                if let Ok(idx) = usize::try_from(instrument.0) {
                    if idx < SCOPE_DENSE_LIMIT {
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
            }
            ScopeKey::Instrument(id) if id == instrument => {
                if let Ok(idx) = usize::try_from(id.0) {
                    if idx < SCOPE_DENSE_LIMIT {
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
        if let Some(otr_cfg) = otr {
            if !check_otr(order_messages, fills, otr_cfg, is_cancel, is_reduce_only) {
                return Err(RejectReason::OtrLimitExceeded);
            }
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

/// Checks market-data freshness and fat-finger price bands using zero-division
/// `u128` cross-multiplication (**I8**, ADR 0004 §4).
///
/// # Errors
/// Returns [`RejectReason`] if market data is look-ahead, stale, invalid, or outside `band_bps`.
pub fn check_price_band_and_freshness(
    side: Side,
    limit_price_ticks: u128,
    quote: &ReferenceQuote,
    now: TimestampNs,
    max_md_age_ns: Option<u64>,
    band_bps: Option<u32>,
) -> Result<(), RejectReason> {
    if quote.timestamp.0 > now.0 {
        return Err(RejectReason::LookAheadMarketData);
    }
    if let Some(max_age) = max_md_age_ns {
        if now.0 - quote.timestamp.0 > max_age {
            return Err(RejectReason::StaleMarketData);
        }
    }
    let Some(band) = band_bps else {
        return Ok(());
    };
    if band >= 10_000 {
        return Err(RejectReason::InvalidState);
    }
    let ref_price = quote.mark_ticks.unwrap_or(quote.index_ticks);
    if ref_price == 0 {
        return Err(RejectReason::PriceBandExceeded);
    }
    let lhs = limit_price_ticks
        .checked_mul(BPS_SCALE)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let band_u128 = u128::from(band);
    match side {
        Side::Buy => {
            let max_allowed = ref_price
                .checked_mul(BPS_SCALE + band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs > max_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
        Side::Sell => {
            let min_allowed = ref_price
                .checked_mul(BPS_SCALE - band_u128)
                .ok_or(RejectReason::ArithmeticOverflow)?;
            if lhs < min_allowed {
                return Err(RejectReason::PriceBandExceeded);
            }
        }
    }
    Ok(())
}

/// Limit-Up / Limit-Down (LULD) volatility circuit breaker using checked `u128`
/// cross-multiplication with zero division (ADR 0004 §4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LuldBreaker {
    /// Deviation threshold in basis points (`< 10_000`).
    threshold_bps: u32,
    /// Anchor rolling window in nanoseconds.
    window_ns: u64,
    /// Cooldown halt duration in nanoseconds after tripping.
    cooldown_ns: u64,
    anchor_price_ticks: u128,
    anchor_ts: TimestampNs,
    cooldown_until: Option<TimestampNs>,
}

impl LuldBreaker {
    /// Creates an initialized LULD breaker with anchor `initial_price_ticks`.
    ///
    /// # Errors
    /// Returns [`RiskError::InvalidConfig`] when `threshold_bps >= 10_000` or
    /// `initial_price_ticks == 0` or `window_ns == 0`.
    pub const fn new(
        threshold_bps: u32,
        window_ns: u64,
        cooldown_ns: u64,
        initial_price_ticks: u128,
        now: TimestampNs,
    ) -> Result<Self, RiskError> {
        if threshold_bps >= 10_000 || initial_price_ticks == 0 || window_ns == 0 {
            return Err(RiskError::InvalidConfig(
                "LULD breaker requires 0 <= threshold_bps < 10_000, window_ns > 0, and anchor > 0",
            ));
        }
        Ok(Self {
            threshold_bps,
            window_ns,
            cooldown_ns,
            anchor_price_ticks: initial_price_ticks,
            anchor_ts: now,
            cooldown_until: None,
        })
    }

    /// Returns `true` if currently inside a LULD cooldown halt at `now`.
    #[inline]
    #[must_use]
    pub const fn is_halted(&self, now: TimestampNs) -> bool {
        match self.cooldown_until {
            Some(until) => now.0 < until.0,
            None => false,
        }
    }

    /// Evaluates a new reference price tick and updates rolling anchor or trips cooldown.
    ///
    /// Returns `Ok(())` if within band and not halted, or `Err(RejectReason::CircuitBreakerTripped)`.
    pub fn observe_price(
        &mut self,
        price_ticks: u128,
        now: TimestampNs,
    ) -> Result<(), RejectReason> {
        if self.is_halted(now) {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        if price_ticks == 0 {
            return Err(RejectReason::CircuitBreakerTripped);
        }
        // Reset rolling window anchor once cooldown expired or window elapsed forward.
        let elapsed = now.0.saturating_sub(self.anchor_ts.0);
        if self.cooldown_until.is_some_and(|until| now.0 >= until.0) || elapsed >= self.window_ns {
            self.cooldown_until = None;
            self.anchor_price_ticks = price_ticks;
            self.anchor_ts = now;
            return Ok(());
        }

        let diff = price_ticks.abs_diff(self.anchor_price_ticks);
        let lhs = diff
            .checked_mul(BPS_SCALE)
            .ok_or(RejectReason::ArithmeticOverflow)?;
        let rhs = self
            .anchor_price_ticks
            .checked_mul(u128::from(self.threshold_bps))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if lhs > rhs {
            let until = now.0.saturating_add(self.cooldown_ns);
            self.cooldown_until = Some(TimestampNs(until));
            return Err(RejectReason::CircuitBreakerTripped);
        }
        Ok(())
    }
}

/// Deterministic short-locate / borrow availability tracker (ADR 0004 §5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BorrowTracker {
    #[cfg_attr(feature = "serde", serde(with = "map_as_vec"))]
    allocations: BTreeMap<(AccountId, AssetId), u64>,
}

impl BorrowTracker {
    /// Creates an empty borrow allocation tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            allocations: BTreeMap::new(),
        }
    }

    /// Sets located borrow capacity in integer units/lots for `(account, asset)`.
    pub fn set_allocated_borrow(&mut self, account: AccountId, asset: AssetId, qty: u64) {
        self.allocations.insert((account, asset), qty);
    }

    /// Returns current allocated borrow capacity for `(account, asset)`.
    #[must_use]
    pub fn allocated_borrow(&self, account: AccountId, asset: AssetId) -> u64 {
        self.allocations
            .get(&(account, asset))
            .copied()
            .unwrap_or(0)
    }

    /// Verifies that a short sell stays within allocated borrow including existing short
    /// exposure and resting short sell orders (`(-new_pos).max(0) + resting_short_sells <= borrow`).
    pub fn check_short_locate(
        &self,
        account: AccountId,
        asset: AssetId,
        current_position: i128,
        resting_short_sells: u64,
        sell_qty: u64,
    ) -> Result<(), RejectReason> {
        let borrow = u128::from(self.allocated_borrow(account, asset));
        let next_pos = current_position
            .checked_sub(i128::from(sell_qty))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if next_pos >= 0 {
            return Ok(());
        }
        let short_needed = next_pos
            .unsigned_abs()
            .checked_add(u128::from(resting_short_sells))
            .ok_or(RejectReason::ArithmeticOverflow)?;
        if short_needed > borrow {
            return Err(RejectReason::ShortLocateInsufficient);
        }
        Ok(())
    }
}

/// Returns the effective price in ticks used for order and scope notional checks.
///
/// For sell orders, returns `max(order.limit_price_ticks, reference_or_mark_price_ticks)`
/// using `quote` reference price and `order.mark_price_ticks` so low-limit aggressive sells
/// cannot bypass notional caps.
#[inline]
#[must_use]
pub fn effective_order_notional_price(
    order: &NewOrderInput,
    quote: Option<&ReferenceQuote>,
) -> u128 {
    match order.side {
        Side::Buy => order.limit_price_ticks,
        Side::Sell => {
            let ref_ticks = quote
                .map_or(0, |q| q.mark_ticks.unwrap_or(q.index_ticks))
                .max(order.mark_price_ticks);
            order.limit_price_ticks.max(ref_ticks)
        }
    }
}

/// Computes order notional `(qty * price * lot_size * contract_num) / contract_den` (ceiling),
/// using `quote` reference price + `order.mark_price_ticks` as a floor for sell orders.
///
/// # Errors
/// Returns [`RejectReason::InvalidState`] if `contract_den == 0` or
/// [`RejectReason::ArithmeticOverflow`] on `u128` overflow.
#[inline]
pub fn compute_order_notional_with_ref(
    order: &NewOrderInput,
    quote: Option<&ReferenceQuote>,
) -> Result<u128, RejectReason> {
    if order.contract_den == 0 {
        return Err(RejectReason::InvalidState);
    }
    let price = effective_order_notional_price(order, quote);
    let num = u128::from(order.qty_lots)
        .checked_mul(price)
        .and_then(|v| v.checked_mul(order.lot_size))
        .and_then(|v| v.checked_mul(order.contract_num))
        .ok_or(RejectReason::ArithmeticOverflow)?;
    let q = num / order.contract_den;
    let r = num % order.contract_den;
    if r == 0 {
        Ok(q)
    } else {
        q.checked_add(1).ok_or(RejectReason::ArithmeticOverflow)
    }
}

/// Computes order notional `(qty * price * lot_size * contract_num) / contract_den` (ceiling),
/// flooring sell order price at `order.mark_price_ticks`.
#[inline]
pub fn compute_order_notional(order: &NewOrderInput) -> Result<u128, RejectReason> {
    compute_order_notional_with_ref(order, None)
}

/// Convenience helper evaluating `max_position_abs` directly against [`AccountExposureView`].
#[inline]
pub fn check_account_position_limit(
    view: &dyn AccountExposureView,
    account: AccountId,
    instrument: crate::types::InstrumentId,
    side: Side,
    qty_lots: u64,
    max_position_abs: i128,
) -> Result<(), RejectReason> {
    let cur = view
        .position_lots(account, instrument)
        .map_err(|_| RejectReason::InvalidState)?;
    let delta = match side {
        Side::Buy => i128::from(qty_lots),
        Side::Sell => -i128::from(qty_lots),
    };
    let next = i128::from(cur)
        .checked_add(delta)
        .ok_or(RejectReason::ArithmeticOverflow)?;
    if max_position_abs < 0 || next.unsigned_abs() > max_position_abs.unsigned_abs() {
        return Err(RejectReason::PositionLimitExceeded);
    }
    Ok(())
}
