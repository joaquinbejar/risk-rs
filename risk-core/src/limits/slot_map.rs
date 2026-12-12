//! Deterministic SplitMix64 open-addressing slab map and serde helper.

use crate::types::{InstrumentId, ScopeKey};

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
