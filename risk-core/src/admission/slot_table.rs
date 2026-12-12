//! Deterministic open-addressing hash table and gate-ID counter.

use std::sync::atomic::AtomicU64;

pub(super) const DENSE_LIMIT: usize = 4_096;

pub(super) static NEXT_GATE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(super) const fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(super) trait SlotKey: Copy + Eq {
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
pub(super) struct SlotHashTable<K: SlotKey> {
    pub(super) entries: Vec<Option<(K, usize)>>,
    pub(super) len: usize,
}

impl<K: SlotKey> SlotHashTable<K> {
    pub(super) fn with_capacity(expected_items: usize) -> Self {
        let cap = expected_items.max(16).saturating_mul(4).next_power_of_two();
        Self {
            entries: vec![None; cap],
            len: 0,
        }
    }

    #[inline]
    pub(super) fn get(&self, key: K) -> Option<usize> {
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
    pub(super) fn rehash_to(&mut self, new_cap: usize) {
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
    pub(super) fn grow_and_rehash(&mut self) {
        let new_cap = (self.entries.len() * 2).max(64);
        self.rehash_to(new_cap);
    }

    pub(super) fn reserve(&mut self, total_expected: usize) {
        let needed_cap = total_expected.max(16).saturating_mul(4).next_power_of_two();
        if needed_cap > self.entries.len() {
            self.rehash_to(needed_cap);
        }
    }

    #[inline]
    pub(super) fn insert(&mut self, key: K, slot: usize) -> Option<usize> {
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
    pub(super) fn remove(&mut self, key: K) -> Option<usize> {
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
