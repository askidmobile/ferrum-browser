//! Most lexical scopes and objects have only a handful of names.
//! Store those in contiguous memory with a bounded linear search and an
//! embedded `shape: u32` for monomorphic inline caching. Promote once to an
//! indexed `FxHashMap` + contiguous slot vector when a script adds many
//! properties. The vector keeps slot indices stable across updates so inline
//! caches remain usable.
//!
//! The handle itself is a single nullable pointer so empty property tables
//! cost nothing inside large object slots (arrays and plain objects dominate
//! the arena). An empty table implicitly represents the root shape; an
//! explicit non-root shape is kept in the boxed state.

use crate::value::fxhash::{FxHashMap, fx_hash_map_with_capacity};
use std::borrow::Borrow;
use std::hash::Hash;
use std::ops::Index;

pub(crate) const SMALL: usize = 40;
/// Shape id of the empty layout every fresh ordinary object starts at.
const ROOT_SHAPE: u32 = 1;

#[derive(Clone, Debug)]
pub struct Slots<V, K = String>(Option<Box<SlotsData<V, K>>>);

#[derive(Clone, Debug)]
struct SlotsData<V, K> {
    shape: u32,
    entries: Vec<(K, V)>,
    index: Option<FxHashMap<K, usize>>,
}

impl<V, K: Clone + Eq + Hash> SlotsData<V, K> {
    fn rebuild_index(&mut self) {
        let mut index = fx_hash_map_with_capacity(self.entries.len().max(1) * 2);
        for (i, (key, _)) in self.entries.iter().enumerate() {
            index.insert(key.clone(), i);
        }
        self.index = Some(index);
    }

    #[inline]
    fn grow_to_cover(&mut self, _extra: usize) {
        if self.entries.capacity() == self.entries.len() {
            let target = (self.entries.len() * 2).clamp(4, SMALL);
            self.entries.reserve_exact(target - self.entries.len());
        }
    }
}

impl<V, K: Borrow<str> + Eq + Hash> SlotsData<V, K> {
    #[inline]
    fn get(&self, k: &str) -> Option<&V> {
        if let Some(index) = &self.index {
            let &i = index.get(k)?;
            return self.entries.get(i).map(|(_, v)| v);
        }
        self.entries
            .iter()
            .find(|(key, _)| key.borrow() == k)
            .map(|(_, v)| v)
    }

    #[inline]
    fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        if let Some(index) = &self.index {
            let &i = index.get(k)?;
            return self.entries.get_mut(i).map(|(_, v)| v);
        }
        self.entries
            .iter_mut()
            .find(|(key, _)| key.borrow() == k)
            .map(|(_, v)| v)
    }

    #[inline]
    fn index_of(&self, k: &str) -> Option<usize> {
        if let Some(index) = &self.index {
            return index.get(k).copied();
        }
        self.entries.iter().position(|(key, _)| key.borrow() == k)
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.entries
            .capacity()
            .max(self.index.as_ref().map_or(0, FxHashMap::capacity))
    }
}

impl<V, K> Default for Slots<V, K> {
    #[inline]
    fn default() -> Self {
        Self(None)
    }
}

pub struct Iter<'a, V, K> {
    inner: std::slice::Iter<'a, (K, V)>,
}

impl<'a, V, K> Iterator for Iter<'a, V, K> {
    type Item = (&'a K, &'a V);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, v)| (k, v))
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<V, K> ExactSizeIterator for Iter<'_, V, K> {}
impl<V, K> DoubleEndedIterator for Iter<'_, V, K> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(k, v)| (k, v))
    }
}

impl<'a, V, K: Borrow<str> + Eq + Hash> IntoIterator for &'a Slots<V, K> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, V, K>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<V, K: Borrow<str> + Eq + Hash> Index<&str> for Slots<V, K> {
    type Output = V;
    #[inline]
    fn index(&self, k: &str) -> &V {
        self.get(k).expect("missing property")
    }
}

impl<V, K: Borrow<str> + Eq + Hash> Slots<V, K> {
    pub fn with_small_capacity(cap: usize) -> Self {
        if cap == 0 {
            return Self::default();
        }
        Self(Some(Box::new(SlotsData {
            shape: ROOT_SHAPE,
            entries: Vec::with_capacity(cap.min(SMALL)),
            index: None,
        })))
    }

    #[inline]
    pub fn is_small(&self) -> bool {
        self.0.as_deref().is_none_or(|data| data.index.is_none())
    }

    #[inline]
    fn data_mut(&mut self) -> &mut SlotsData<V, K> {
        self.0.get_or_insert_with(|| {
            Box::new(SlotsData {
                shape: ROOT_SHAPE,
                entries: Vec::new(),
                index: None,
            })
        })
    }

    /// Clears all entries, retaining a small backing buffer (`cap <= max_small_cap`)
    /// only when `retain_small` is true; otherwise drops any heap storage.
    #[inline]
    pub fn reset_for_pool(&mut self, retain_small: bool, max_small_cap: usize) {
        if retain_small {
            if let Some(data) = self.0.as_deref_mut() {
                if data.index.is_none() && data.entries.capacity() <= max_small_cap {
                    data.shape = 0;
                    data.entries.clear();
                    return;
                }
            } else {
                return;
            }
        }
        self.0 = None;
    }

    #[inline]
    pub(crate) fn shape(&self) -> u32 {
        self.0.as_deref().map_or(ROOT_SHAPE, |data| data.shape)
    }

    #[inline]
    pub(crate) fn set_shape(&mut self, new_shape: u32) {
        if let Some(data) = self.0.as_deref_mut() {
            data.shape = if data.index.is_some() { 0 } else { new_shape };
        } else if new_shape != ROOT_SHAPE {
            self.0 = Some(Box::new(SlotsData {
                shape: new_shape,
                entries: Vec::new(),
                index: None,
            }));
        }
    }

    #[inline]
    pub(crate) fn small_at(&self, idx: usize) -> Option<&(K, V)> {
        self.0.as_deref().and_then(|data| data.entries.get(idx))
    }

    #[inline]
    pub(crate) fn small_at_mut(&mut self, idx: usize) -> Option<&mut (K, V)> {
        self.0
            .as_deref_mut()
            .and_then(|data| data.entries.get_mut(idx))
    }

    #[inline]
    pub(crate) fn small_index(&self, k: &str) -> Option<usize> {
        self.0.as_deref().and_then(|data| data.index_of(k))
    }

    #[inline]
    pub fn reserve_small(&mut self, cap: usize) {
        if cap == 0 {
            return;
        }
        let data = self.data_mut();
        if data.index.is_none() {
            let want = cap.min(SMALL);
            if data.entries.capacity() < want {
                data.entries.reserve_exact(want - data.entries.len());
            }
        }
    }

    #[inline]
    pub fn get(&self, k: &str) -> Option<&V> {
        self.0.as_deref().and_then(|data| data.get(k))
    }

    #[inline]
    pub fn get_with_index(&self, k: &str) -> Option<(Option<usize>, &V)> {
        let data = self.0.as_deref()?;
        if let Some(index) = &data.index {
            let &i = index.get(k)?;
            return data.entries.get(i).map(|(_, v)| (Some(i), v));
        }
        data.entries
            .iter()
            .enumerate()
            .find(|(_, (key, _))| key.borrow() == k)
            .map(|(i, (_, v))| (Some(i), v))
    }

    #[inline]
    pub fn get_mut(&mut self, k: &str) -> Option<&mut V> {
        self.0.as_deref_mut().and_then(|data| data.get_mut(k))
    }

    #[inline]
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }

    pub fn insert(&mut self, k: K, value: V) -> Option<V> where K: Clone + Borrow<str> {
        let data = self.data_mut();
        if let Some(index) = &data.index {
            if let Some(&i) = index.get(k.borrow()) {
                return Some(std::mem::replace(&mut data.entries[i].1, value));
            }
            let i = data.entries.len();
            data.entries.push((k.clone(), value));
            data.index.as_mut().unwrap().insert(k, i);
            return None;
        }
        if let Some((_, prior)) = data.entries.iter_mut().find(|(key, _)| key == &k) {
            return Some(std::mem::replace(prior, value));
        }
        data.shape = 0;
        if data.entries.len() < SMALL {
            data.grow_to_cover(1);
            data.entries.push((k, value));
        } else {
            data.entries.push((k, value));
            data.rebuild_index();
        }
        None
    }

    /// Insert a key already known to be absent (avoids a second linear scan).
    pub fn insert_unique(&mut self, k: K, value: V) where K: Clone {
        self.insert_unique_shaped(k, value, 0);
    }

    /// Insert an absent key and transition the embedded shape atomically.
    #[inline]
    pub(crate) fn insert_unique_shaped(&mut self, k: K, value: V, next_shape: u32) where K: Clone {
        let data = self.data_mut();
        if data.index.is_some() {
            let i = data.entries.len();
            data.entries.push((k.clone(), value));
            data.index.as_mut().unwrap().insert(k, i);
            return;
        }
        if data.entries.len() < SMALL {
            data.grow_to_cover(1);
            data.entries.push((k, value));
            data.shape = next_shape;
        } else {
            data.entries.push((k, value));
            data.shape = 0;
            data.rebuild_index();
        }
    }

    pub fn remove(&mut self, k: &str) -> Option<V> where K: Clone {
        let data = self.0.as_deref_mut()?;
        if let Some(index) = &mut data.index {
            let i = index.remove(k)?;
            let (_, value) = data.entries.swap_remove(i);
            if i < data.entries.len() {
                let moved = data.entries[i].0.clone();
                data.index.as_mut().unwrap().insert(moved, i);
            }
            Some(value)
        } else {
            let pos = data.entries.iter().position(|(key, _)| key.borrow() == k)?;
            data.shape = 0;
            Some(data.entries.swap_remove(pos).1)
        }
    }

    pub fn iter(&self) -> Iter<'_, V, K> {
        let entries = self
            .0
            .as_deref()
            .map_or(&[][..], |data| data.entries.as_slice());
        Iter {
            inner: entries.iter(),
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
        if let Some(data) = self.0.as_deref() {
            for (key, val) in &data.entries {
                f(key, val);
            }
        }
    }

    /// Heap bytes owned outside the inline handle (the boxed header, entry
    /// vector and, after promotion, the hash index). Mirrors the exact
    /// capacities rather than the number of live entries so memory retained
    /// by grown-but-emptied tables is accounted too.
    pub(crate) fn accounted_bytes(&self) -> usize {
        let Some(data) = self.0.as_deref() else {
            return 0;
        };
        let entries = data
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(K, V)>());
        let index = data.index.as_ref().map_or(0, |h| {
            // hashbrown stores one control byte per bucket and keeps
            // capacity at ~7/8 of buckets. Count one entry-sized slot plus
            // the control byte per bucket, rounded up.
            let buckets = h
                .capacity()
                .saturating_mul(8)
                .div_ceil(7)
                .max(usize::from(!h.is_empty()));
            buckets.saturating_mul(std::mem::size_of::<(K, usize)>() + 1)
        });
        std::mem::size_of::<SlotsData<V, K>>()
            .saturating_add(entries)
            .saturating_add(index)
    }

    pub(crate) fn for_each_mut(&mut self, mut f: impl FnMut(&mut V)) {
        if let Some(data) = self.0.as_deref_mut() {
            for (_, v) in &mut data.entries {
                f(v);
            }
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.as_deref().map_or(0, |data| data.entries.len())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.as_deref().is_none_or(|data| data.entries.is_empty())
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.0.as_deref().map_or(0, SlotsData::capacity)
    }

    #[inline]
    pub fn clear(&mut self) {
        if let Some(data) = self.0.as_deref_mut() {
            data.shape = 0;
            data.entries.clear();
            if let Some(index) = &mut data.index {
                index.clear();
            }
        }
    }

    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) where K: Clone {
        let Some(data) = self.0.as_deref_mut() else {
            return;
        };
        let before = data.entries.len();
        data.entries.retain_mut(|(k, v)| f(k, v));
        if data.index.is_some() {
            data.shape = 0;
            data.rebuild_index();
        } else if data.entries.len() != before {
            data.shape = 0;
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

    #[test]
    fn empty_slots_keep_root_shape_without_allocating() {
        use crate::value::JsString;
        let mut entries = Slots::<u32, JsString>::default();
        assert_eq!(entries.shape(), ROOT_SHAPE);
        assert_eq!(entries.accounted_bytes(), 0);
        entries.set_shape(1);
        assert_eq!(entries.accounted_bytes(), 0);
        entries.set_shape(7);
        assert_eq!(entries.shape(), 7);
        assert!(entries.accounted_bytes() > 0);
        entries.insert_unique_shaped(JsString::from("a"), 1, 8);
        assert_eq!(entries.shape(), 8);
        assert_eq!(entries.get("a"), Some(&1));
        entries.remove("a");
        assert_eq!(entries.shape(), 0);
    }
}
