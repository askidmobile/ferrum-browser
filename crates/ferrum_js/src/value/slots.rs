//! Most lexical scopes and objects have only a handful of names.
//! Store those in contiguous memory with a bounded linear search and an
//! embedded zero-overhead `shape: u32` for monomorphic inline caching.
//! Promote once to an indexed `FxHashMap` + contiguous slot vector when a
//! script adds many properties. The vector keeps slot indices stable across
//! updates so inline caches remain usable.

use crate::value::fxhash::{FxHashMap, fx_hash_map_with_capacity};
use std::borrow::Borrow;
use std::hash::Hash;
use std::ops::Index;

pub(crate) const SMALL: usize = 40;

#[derive(Clone, Debug)]
pub struct Slots<V, K = String>(Store<V, K>);

#[derive(Clone, Debug)]
struct LargeStore<V, K> {
    entries: Vec<(K, V)>,
    index: FxHashMap<K, usize>,
}

impl<V, K: Borrow<str> + Eq + Hash> LargeStore<V, K> {
    #[inline]
    fn get(&self, k: &str) -> Option<&V> {
        let &i = self.index.get(k)?;
        self.entries.get(i).map(|(_, v)| v)
    }
    #[inline]
    fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        let &i = self.index.get(k)?;
        self.entries.get_mut(i).map(|(_, v)| v)
    }
    #[inline]
    fn index_of(&self, k: &str) -> Option<usize> {
        self.index.get(k).copied()
    }
    fn capacity(&self) -> usize {
        self.entries.capacity().max(self.index.capacity())
    }
}
impl<V, K: Borrow<str> + Eq + Hash + Clone> LargeStore<V, K> {
    fn from_vec(entries: Vec<(K, V)>) -> Self {
        let mut index = fx_hash_map_with_capacity(entries.len() * 2);
        for (i, (k, _)) in entries.iter().enumerate() {
            index.insert(k.clone(), i);
        }
        Self { entries, index }
    }
    fn insert(&mut self, k: K, value: V) -> Option<V> {
        if let Some(&i) = self.index.get(k.borrow()) {
            return Some(std::mem::replace(&mut self.entries[i].1, value));
        }
        let i = self.entries.len();
        self.index.insert(k.clone(), i);
        self.entries.push((k, value));
        None
    }
    fn remove(&mut self, k: &str) -> Option<V> {
        let i = self.index.remove(k)?;
        let (_, value) = self.entries.swap_remove(i);
        if i < self.entries.len() {
            let moved = self.entries[i].0.clone();
            self.index.insert(moved, i);
        }
        Some(value)
    }
}

#[derive(Clone, Debug)]
enum Store<V, K> {
    /// Embedded `u32` shape fits inside existing enum padding (zero size growth!).
    /// `0` means unshaped/uncacheable; non-zero identifies exact key sequence & order.
    Small(u32, Vec<(K, V)>),
    Large(Box<LargeStore<V, K>>),
}

impl<V, K> Default for Slots<V, K> {
    #[inline]
    fn default() -> Self {
        Self(Store::Small(0, Vec::new()))
    }
}

pub enum Iter<'a, V, K> {
    Small(std::slice::Iter<'a, (K, V)>),
    Large(std::slice::Iter<'a, (K, V)>),
}
impl<'a, V, K> Iterator for Iter<'a, V, K> {
    type Item = (&'a K, &'a V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Small(v) | Self::Large(v) => v.next().map(|(k, v)| (k, v)),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Small(v) | Self::Large(v) => v.size_hint(),
        }
    }
}
impl<V, K> ExactSizeIterator for Iter<'_, V, K> {}
impl<'a, V, K: Borrow<str> + Eq + Hash> IntoIterator for &'a Slots<V, K> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, V, K>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<V, K: Borrow<str> + Eq + Hash> Index<&str> for Slots<V, K> {
    type Output = V;
    fn index(&self, k: &str) -> &V {
        self.get(k).expect("missing property")
    }
}
impl<V, K: Borrow<str> + Eq + Hash> Slots<V, K> {
    pub fn with_small_capacity(cap: usize) -> Self {
        Self(Store::Small(0, Vec::with_capacity(cap.min(SMALL))))
    }

    #[inline]
    pub fn is_small(&self) -> bool {
        matches!(self.0, Store::Small(..))
    }

    /// Clears all entries, retaining a small backing buffer (`cap <= max_small_cap`)
    /// only when `retain_small` is true; otherwise drops any heap storage.
    #[inline]
    pub fn reset_for_pool(&mut self, retain_small: bool, max_small_cap: usize) {
        if retain_small && self.is_small() && self.capacity() <= max_small_cap {
            if !self.is_empty() {
                self.clear();
            }
        } else if !self.is_small() || self.capacity() > 0 {
            *self = Self::default();
        }
    }

    #[inline]
    pub(crate) fn shape(&self) -> u32 {
        match &self.0 {
            Store::Small(shape, _) => *shape,
            Store::Large(_) => 0,
        }
    }

    #[inline]
    pub(crate) fn set_shape(&mut self, new_shape: u32) {
        if let Store::Small(shape, _) = &mut self.0 {
            *shape = new_shape;
        }
    }

    #[inline]
    pub(crate) fn small_at(&self, idx: usize) -> Option<&(K, V)> {
        match &self.0 {
            Store::Small(_, v) => v.get(idx),
            Store::Large(h) => h.entries.get(idx),
        }
    }

    #[inline]
    pub(crate) fn small_at_mut(&mut self, idx: usize) -> Option<&mut (K, V)> {
        match &mut self.0 {
            Store::Small(_, v) => v.get_mut(idx),
            Store::Large(h) => h.entries.get_mut(idx),
        }
    }

    #[inline]
    pub(crate) fn small_index(&self, k: &str) -> Option<usize> {
        match &self.0 {
            Store::Small(_, v) => v.iter().position(|(key, _)| key.borrow() == k),
            Store::Large(h) => h.index_of(k),
        }
    }

    #[inline]
    pub fn reserve_small(&mut self, cap: usize) {
        if let Store::Small(_, v) = &mut self.0 {
            let want = cap.min(SMALL);
            if v.capacity() < want {
                v.reserve_exact(want - v.len());
            }
        }
    }

    #[inline]
    pub fn get(&self, k: &str) -> Option<&V> {
        match &self.0 {
            Store::Small(_, v) => v.iter().find(|(key, _)| key.borrow() == k).map(|(_, v)| v),
            Store::Large(h) => h.get(k),
        }
    }

    #[inline]
    pub fn get_with_index(&self, k: &str) -> Option<(Option<usize>, &V)> {
        match &self.0 {
            Store::Small(_, v) => v.iter().enumerate().find(|(_, (key, _))| key.borrow() == k).map(|(i, (_, v))| (Some(i), v)),
            Store::Large(h) => {
                let &i = h.index.get(k)?;
                h.entries.get(i).map(|(_, v)| (Some(i), v))
            }
        }
    }

    #[inline]
    pub fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        match &mut self.0 {
            Store::Small(_, v) => v
                .iter_mut()
                .find(|(key, _)| key.borrow() == k)
                .map(|(_, v)| v),
            Store::Large(h) => h.get_mut(k),
        }
    }

    #[inline]
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    pub fn insert(&mut self, k: K, value: V) -> Option<V> where K: Clone {
        match &mut self.0 {
            Store::Small(shape, v) => {
                if let Some((_, prior)) = v.iter_mut().find(|(key, _)| key == &k) {
                    return Some(std::mem::replace(prior, value));
                }
                *shape = 0;
                if v.len() < SMALL {
                    if v.capacity() == v.len() {
                        let target = (v.len() * 2).clamp(4, SMALL);
                        v.reserve_exact(target - v.len());
                    }
                    v.push((k, value));
                } else {
                    let mut large = LargeStore::from_vec(std::mem::take(v));
                    large.insert(k, value);
                    self.0 = Store::Large(Box::new(large));
                }
                None
            }
            Store::Large(h) => h.insert(k, value),
        }
    }

    /// Insert a key already known to be absent (avoids a second linear scan).
    pub fn insert_unique(&mut self, k: K, value: V) where K: Clone {
        self.insert_unique_shaped(k, value, 0);
    }

    /// Insert an absent key and transition the embedded shape atomically.
    #[inline]
    pub(crate) fn insert_unique_shaped(&mut self, k: K, value: V, next_shape: u32) where K: Clone {
        match &mut self.0 {
            Store::Small(shape, v) => {
                if v.len() < SMALL {
                    if v.capacity() == v.len() {
                        let target = (v.len() * 2).clamp(4, SMALL);
                        v.reserve_exact(target - v.len());
                    }
                    v.push((k, value));
                    *shape = next_shape;
                } else {
                    let mut large = LargeStore::from_vec(std::mem::take(v));
                    large.insert(k, value);
                    self.0 = Store::Large(Box::new(large));
                }
            }
            Store::Large(h) => {
                h.insert(k, value);
            }
        }
    }

    pub fn remove(&mut self, k: &str) -> Option<V> where K: Clone {
        match &mut self.0 {
            Store::Small(shape, v) => {
                let pos = v.iter().position(|(key, _)| key.borrow() == k)?;
                *shape = 0;
                Some(v.swap_remove(pos).1)
            }
            Store::Large(h) => h.remove(k),
        }
    }

    pub fn iter(&self) -> Iter<'_, V, K> {
        match &self.0 {
            Store::Small(_, v) => Iter::Small(v.iter()),
            Store::Large(h) => Iter::Large(h.entries.iter()),
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, v)| v)
    }

    /// Visits every `(key, value)` entry; used by GC marking and heap
    /// accounting (key strings are part of the accounted payload).
    #[inline]
    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&K, &V)) {
        match &self.0 {
            Store::Small(_, v) => {
                for (key, val) in v {
                    f(key, val);
                }
            }
            Store::Large(h) => {
                for (key, val) in &h.entries {
                    f(key, val);
                }
            }
        }
    }

    /// Heap bytes owned outside the inline `Slots` value (the backing entry
    /// vector and, after promotion, the hash index). Mirrors the exact
    /// capacities rather than the number of live entries so memory retained
    /// by grown-but-emptied tables is accounted too.
    pub(crate) fn accounted_bytes(&self) -> usize {
        match &self.0 {
            Store::Small(_, v) => v.capacity().saturating_mul(std::mem::size_of::<(K, V)>()),
            Store::Large(h) => {
                let entries = h
                    .entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(K, V)>());
                // hashbrown stores one control byte per bucket and keeps
                // capacity at ~7/8 of buckets. Count one entry-sized slot plus
                // the control byte per bucket, rounded up.
                let buckets = h
                    .index
                    .capacity()
                    .saturating_mul(8)
                    .div_ceil(7)
                    .max(usize::from(!h.index.is_empty()));
                let index = buckets.saturating_mul(std::mem::size_of::<(K, usize)>() + 1);
                std::mem::size_of::<LargeStore<V, K>>()
                    .saturating_add(entries)
                    .saturating_add(index)
            }
        }
    }

    pub(crate) fn for_each_mut(&mut self, f: impl FnMut(&mut V)) {
        match &mut self.0 {
            Store::Small(_, v) => v.iter_mut().map(|(_, v)| v).for_each(f),
            Store::Large(h) => h.entries.iter_mut().map(|(_, v)| v).for_each(f),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            Store::Small(_, v) => v.len(),
            Store::Large(h) => h.entries.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        match &self.0 {
            Store::Small(_, v) => v.capacity(),
            Store::Large(h) => h.capacity(),
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        match &mut self.0 {
            Store::Small(shape, v) => {
                *shape = 0;
                v.clear();
            }
            Store::Large(h) => {
                h.entries.clear();
                h.index.clear();
            }
        }
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) where K: Clone {
        match &mut self.0 {
            Store::Small(shape, v) => {
                let before = v.len();
                v.retain_mut(|(k, v)| f(k, v));
                if v.len() != before {
                    *shape = 0;
                }
            }
            Store::Large(h) => {
                h.entries.retain_mut(|(k, v)| f(k, v));
                h.index.clear();
                for (i, (k, _)) in h.entries.iter().enumerate() {
                    h.index.insert(k.clone(), i);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lexical_keys_remain_searchable_after_promotion() {
        use crate::value::JsString;
        let mut entries = Slots::default();
        let names = [
            "n",
            "y",
            "x",
            "функция",
            "local",
            "outer",
            "Θ",
            "p",
            "🌍",
            "outside_the_inline_capacity",
        ];
        for (i, k) in names.into_iter().enumerate() {
            entries.insert(JsString::from(k), i);
        }
        for (i, k) in names.into_iter().enumerate() {
            assert_eq!(entries.get(k), Some(&i));
            assert_eq!(entries.remove(k), Some(i));
        }
        assert!(entries.is_empty());
    }

    #[test]
    fn updates_and_iteration_before_and_after_promotion() {
        let mut entries = Slots::default();
        for n in 0..24 {
            let key = format!("k{}", n);
            assert_eq!(entries.insert(key.clone(), n), None);
            assert_eq!(entries.insert(key.clone(), n + 1), Some(n));
            assert_eq!(entries.remove(&key), Some(n + 1));
            assert_eq!(entries.insert(key, n), None);
            assert_eq!(entries.len(), n + 1);
            assert_eq!(entries.values().sum::<usize>(), n * (n + 1) / 2);
        }
        entries.retain(|_, v| *v % 2 == 0);
        let mut other = entries.clone();
        other.clear();
        assert!(other.is_empty());
        entries.for_each_mut(|v| *v += 1);
        assert_eq!(entries["k22"], 23);
        assert_eq!(entries.len(), 12);
    }

    #[test]
    fn promoted_store_keeps_indices_and_values_consistent() {
        use crate::value::JsString;
        let mut entries = Slots::default();
        for n in 0..96 {
            entries.insert(JsString::from(format!("k{n}")), n);
        }
        assert!(!entries.is_small());
        for n in 0..96 {
            let key = format!("k{n}");
            let (idx, value) = entries.get_with_index(&key).unwrap();
            let idx = idx.expect("promoted slots expose stable indices");
            assert_eq!(*value, n);
            assert_eq!(&*entries.small_at(idx).unwrap().0, key);
            assert_eq!(*entries.get(&key).unwrap(), n);
        }
        assert_eq!(entries.small_index("k42"), Some(42));
        assert_eq!(entries.remove("k10"), Some(10));
        assert_eq!(entries.get("k10"), None);
        // Swap-removal moved the last slot into position 10 and reindexed it.
        assert_eq!(entries.small_index("k95"), Some(10));
        assert_eq!(&*entries.small_at(10).unwrap().0, "k95");
        assert_eq!(*entries.get("k95").unwrap(), 95);
        *entries.get_mut("k95").unwrap() = 100;
        assert_eq!(entries.small_at(10).unwrap().1, 100);
        entries.retain(|k, _| &**k != "k20");
        assert_eq!(entries.get("k20"), None);
        assert_eq!(entries.len(), 94);
        for (i, (k, _)) in entries.iter().enumerate() {
            assert_eq!(entries.small_index(k), Some(i));
        }
    }
}
