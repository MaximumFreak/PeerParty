//! Bounded generic LRU map backed by a `BTreeMap` and monotonic access counter.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

/// Bounded LRU map (`K -> (last_used, T)`) providing O(log N) lookup and in-place LRU
/// timestamp updates without shifting a `Vec`.
pub(super) struct LruTable<K, T> {
    entries: BTreeMap<K, (u64, T)>,
    clock: u64,
    cap: usize,
}

impl<K: Ord + Copy, T> LruTable<K, T> {
    pub(super) const fn new(cap: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            clock: 0,
            cap,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn contains(&self, key: K) -> bool {
        self.entries.contains_key(&key)
    }

    pub(super) fn any(&self, mut pred: impl FnMut(&T) -> bool) -> bool {
        self.entries.values().any(|(_, v)| pred(v))
    }

    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.values().map(|(_, v)| v)
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.values_mut().map(|(_, v)| v)
    }

    pub(super) fn get(&self, key: K) -> Option<&T> {
        self.entries.get(&key).map(|(_, v)| v)
    }

    pub(super) fn get_mut(&mut self, key: K) -> Option<&mut T> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(&key)?;
        entry.0 = tick;
        Some(&mut entry.1)
    }

    pub(super) fn peek_mut(&mut self, key: K) -> Option<&mut T> {
        self.entries.get_mut(&key).map(|(_, v)| v)
    }

    fn evict_oldest_if_full(&mut self, key: K) -> Option<T> {
        if self.entries.len() < self.cap || self.entries.contains_key(&key) {
            return None;
        }
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, (last_used, _))| *last_used)
            .map(|(k, _)| *k)?;
        self.entries.remove(&oldest).map(|(_, v)| v)
    }

    pub(super) fn insert(&mut self, key: K, value: T, evicted: &mut Vec<T>) -> &mut T {
        let tick = self.next_tick();
        if let Some(old) = self.evict_oldest_if_full(key) {
            evicted.push(old);
        }
        match self.entries.entry(key) {
            Entry::Occupied(o) => {
                let entry = o.into_mut();
                entry.0 = tick;
                let old = std::mem::replace(&mut entry.1, value);
                evicted.push(old);
                &mut entry.1
            }
            Entry::Vacant(v) => &mut v.insert((tick, value)).1,
        }
    }

    /// Inserts `(key, value)`, returning `(evicted, replaced)` where `evicted` is the
    /// oldest entry dropped to stay within `cap` and `replaced` is any previous entry
    /// stored under `key`.
    pub(super) fn insert_replacing(&mut self, key: K, value: T) -> (Option<T>, Option<T>) {
        let evicted = self.evict_oldest_if_full(key);
        let tick = self.next_tick();
        let replaced = self.entries.insert(key, (tick, value)).map(|(_, v)| v);
        (evicted, replaced)
    }

    pub(super) fn touch_or_insert(
        &mut self,
        key: K,
        make: impl FnOnce() -> T,
        evicted: &mut Vec<T>,
    ) -> &mut T {
        let tick = self.next_tick();
        if let Some(old) = self.evict_oldest_if_full(key) {
            evicted.push(old);
        }
        match self.entries.entry(key) {
            Entry::Occupied(o) => {
                let entry = o.into_mut();
                entry.0 = tick;
                &mut entry.1
            }
            Entry::Vacant(v) => &mut v.insert((tick, make())).1,
        }
    }

    pub(super) fn remove(&mut self, key: K) -> Option<T> {
        self.entries.remove(&key).map(|(_, v)| v)
    }

    pub(super) fn remove_where(&mut self, mut pred: impl FnMut(&T) -> bool) -> Vec<T> {
        let doomed: Vec<K> = self
            .entries
            .iter()
            .filter_map(|(k, (_, v))| pred(v).then_some(*k))
            .collect();
        doomed
            .into_iter()
            .filter_map(|k| self.entries.remove(&k).map(|(_, v)| v))
            .collect()
    }
}
