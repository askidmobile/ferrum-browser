//! Chunked object arena. Slots keep their stable linear indices (`ObjId`),
//! but storage is paged so whole dead pages can be released back to the
//! allocator after a collection instead of being retained behind a single
//! long-lived object at the top of the heap.
//!
//! Each chunk holds `CHUNK_SIZE` slots plus an occupancy bitmap. Allocation
//! reuses free slots in existing chunks first; chunks released by the
//! collector are skipped. Pages without live objects are dropped as a unit,
//! either synchronously through explicit collections or incrementally through
//! the runtime reclaim queue for automatic collections.

use super::{JsObject, ObjectKind};

pub const CHUNK_SHIFT: u32 = 10;
pub const CHUNK_SIZE: usize = 1 << CHUNK_SHIFT;
const CHUNK_MASK: usize = CHUNK_SIZE - 1;
const WORDS: usize = CHUNK_SIZE / 64;

pub struct HeapChunk {
    pub(crate) slots: Vec<JsObject>,
    /// One bit per slot; set means the slot is occupied.
    pub(crate) used: [u64; WORDS],
    pub(crate) used_count: u16,
}

impl HeapChunk {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(CHUNK_SIZE);
        for _ in 0..CHUNK_SIZE {
            let mut slot = JsObject::new(None, ObjectKind::Ordinary);
            slot.alive = false;
            slots.push(slot);
        }
        Self {
            slots,
            used: [0; WORDS],
            used_count: 0,
        }
    }

    #[inline]
    fn set_used(&mut self, off: usize) {
        self.used[off >> 6] |= 1u64 << (off & 63);
    }

    fn first_free(&self) -> Option<usize> {
        for (wi, &word) in self.used.iter().enumerate() {
            if word != u64::MAX {
                let bit = (!word).trailing_zeros() as usize;
                return Some((wi << 6) + bit);
            }
        }
        None
    }
}

pub struct HeapArena {
    pub(crate) chunks: Vec<Option<Box<HeapChunk>>>,
    /// Chunk ids that may contain a free slot (lazy validation on pop).
    partial: Vec<u32>,
    /// Chunk ids released by the collector or trailing trim (lazy validation).
    empty: Vec<u32>,
    /// Occupied slots (including not-yet-swept dead cells).
    live: usize,
    /// Present chunks, i.e. allocated pages.
    present: usize,
    /// High-water occupied slots since the arena was created.
    peak_live: usize,
    /// High-water allocated pages since the arena was created.
    peak_present: usize,
}

/// Snapshot of the object arena's structural usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeapArenaStats {
    /// Physical chunks (pages) currently allocated.
    pub pages: usize,
    /// Physical slots currently allocated (`pages * CHUNK_SIZE`).
    pub slots: usize,
    /// Logical slot span (`chunks.len() * CHUNK_SIZE`), including released
    /// pages kept as index placeholders.
    pub span_slots: usize,
    /// Occupied slots (not-yet-swept dead cells included).
    pub live_slots: usize,
    /// High-water occupied slots since the runtime started.
    pub peak_live_slots: usize,
    /// High-water allocated pages since the runtime started.
    pub peak_pages: usize,
    /// Bytes owned by the allocated pages: slot storage plus chunk metadata.
    pub page_bytes: u64,
}

impl Default for HeapArena {
    fn default() -> Self {
        Self::new()
    }
}

impl HeapArena {
    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            partial: Vec::new(),
            empty: Vec::new(),
            live: 0,
            present: 0,
            peak_live: 0,
            peak_present: 0,
        }
    }

    /// Bytes owned by one physical page: the chunk struct and its slot buffer.
    pub const fn page_allocation_bytes() -> usize {
        std::mem::size_of::<HeapChunk>() + CHUNK_SIZE * std::mem::size_of::<JsObject>()
    }

    /// Structural snapshot (pages, physical/logical slots, peaks, page bytes).
    pub fn stats(&self) -> HeapArenaStats {
        HeapArenaStats {
            pages: self.present,
            slots: self.present * CHUNK_SIZE,
            span_slots: self.len(),
            live_slots: self.live,
            peak_live_slots: self.peak_live,
            peak_pages: self.peak_present,
            page_bytes: (self.present as u64) * (Self::page_allocation_bytes() as u64),
        }
    }

    /// Visits each alive object in every present page (used by heap accounting).
    pub fn for_each_live(&self, mut f: impl FnMut(usize, &JsObject)) {
        for (cid, chunk) in self.chunks.iter().enumerate() {
            let Some(chunk) = chunk.as_deref() else { continue };
            let base = cid * CHUNK_SIZE;
            for (wi, &word) in chunk.used.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let off = (wi << 6) + bit;
                    let obj = &chunk.slots[off];
                    if obj.alive {
                        f(base + off, obj);
                    }
                }
            }
        }
    }

    /// Logical slot span: slots with index `< len()` lie in the chunk range.
    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len() * CHUNK_SIZE
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Physical slot capacity of allocated chunks.
    pub fn capacity(&self) -> usize {
        self.present * CHUNK_SIZE
    }

    /// Number of currently occupied slots.
    #[inline]
    pub fn live_slots(&self) -> usize {
        self.live
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&JsObject> {
        let cid = index >> CHUNK_SHIFT;
        let chunk = self.chunks.get(cid)?.as_ref()?;
        Some(&chunk.slots[index & CHUNK_MASK])
    }

    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut JsObject> {
        let cid = index >> CHUNK_SHIFT;
        let chunk = self.chunks.get_mut(cid)?.as_mut()?;
        Some(&mut chunk.slots[index & CHUNK_MASK])
    }

    /// Borrows several slots mutably after verifying that all indices are
    /// in-bounds, present and distinct (mirrors `Vec::get_disjoint_mut`).
    pub fn get_disjoint_mut<const N: usize>(&mut self, indices: [usize; N]) -> Option<[&mut JsObject; N]> {
        for (i, &index) in indices.iter().enumerate() {
            if index >= self.len() || self.chunks.get(index >> CHUNK_SHIFT)?.is_none() {
                return None;
            }
            if indices[..i].contains(&index) {
                return None;
            }
        }
        let mut raw: [*mut JsObject; N] = [std::ptr::null_mut(); N];
        for (i, &index) in indices.iter().enumerate() {
            let chunk = self.chunks[index >> CHUNK_SHIFT].as_mut()?;
            raw[i] = &mut chunk.slots[index & CHUNK_MASK] as *mut JsObject;
        }
        // SAFETY: indices are distinct and point into live chunk allocations
        // that are not resized while these references exist.
        Some(raw.map(|ptr| unsafe { &mut *ptr }))
    }

    /// Reserve a slot for a new object, reusing holes before growing pages.
    pub fn allocate(&mut self) -> usize {
        while let Some(cid) = self.partial.pop() {
            let Some(chunk) = self.chunks.get_mut(cid as usize).and_then(Option::as_mut) else {
                continue;
            };
            if (chunk.used_count as usize) >= CHUNK_SIZE {
                continue;
            }
            let Some(off) = chunk.first_free() else {
                continue;
            };
            chunk.set_used(off);
            chunk.used_count += 1;
            if (chunk.used_count as usize) < CHUNK_SIZE {
                self.partial.push(cid);
            }
            self.live += 1;
            self.peak_live = self.peak_live.max(self.live);
            return (cid as usize) * CHUNK_SIZE + off;
        }
        while let Some(cid) = self.empty.pop() {
            if (cid as usize) >= self.chunks.len() || self.chunks[cid as usize].is_some() {
                continue;
            }
            let mut chunk = Box::new(HeapChunk::new());
            chunk.set_used(0);
            chunk.used_count = 1;
            self.chunks[cid as usize] = Some(chunk);
            self.present += 1;
            self.peak_present = self.peak_present.max(self.present);
            self.live += 1;
            self.peak_live = self.peak_live.max(self.live);
            self.partial.push(cid);
            return (cid as usize) * CHUNK_SIZE;
        }
        let cid = self.chunks.len() as u32;
        let mut chunk = Box::new(HeapChunk::new());
        chunk.set_used(0);
        chunk.used_count = 1;
        self.chunks.push(Some(chunk));
        self.present += 1;
        self.peak_present = self.peak_present.max(self.present);
        self.live += 1;
        self.peak_live = self.peak_live.max(self.live);
        self.partial.push(cid);
        (cid as usize) * CHUNK_SIZE
    }

    /// Clears per-cycle free-page hints before the collector rebuilds them.
    pub(crate) fn begin_sweep(&mut self) {
        self.partial.clear();
        self.empty.clear();
        for (cid, chunk) in self.chunks.iter().enumerate() {
            if chunk.is_none() {
                self.empty.push(cid as u32);
            }
        }
    }

    pub(crate) fn take_dead_chunk(&mut self, cid: usize) -> Option<Box<HeapChunk>> {
        let chunk = self.chunks.get_mut(cid)?.take()?;
        self.present = self.present.saturating_sub(1);
        self.live = self.live.saturating_sub(chunk.used_count as usize);
        self.empty.push(cid as u32);
        Some(chunk)
    }

    pub(crate) fn note_swept_chunk(&mut self, cid: usize, old_used: usize, new_used: usize) {
        self.live = self.live.saturating_sub(old_used.saturating_sub(new_used));
        if new_used < CHUNK_SIZE {
            self.partial.push(cid as u32);
        }
    }

    pub(crate) fn trim_trailing_empty(&mut self) {
        while matches!(self.chunks.last(), Some(None)) {
            self.chunks.pop();
        }
    }

    pub(crate) fn chunk(&self, cid: usize) -> Option<&HeapChunk> {
        self.chunks.get(cid)?.as_deref()
    }

    pub(crate) fn chunk_mut(&mut self, cid: usize) -> Option<&mut HeapChunk> {
        self.chunks.get_mut(cid)?.as_deref_mut()
    }

    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Iterates all slots of existing chunks in index order, including
    /// recycled placeholders inside partially used chunks.
    pub fn iter(&self) -> HeapIter<'_> {
        HeapIter {
            chunks: self.chunks.iter(),
            current: None,
            slot: 0,
        }
    }

    pub fn iter_mut(&mut self) -> HeapIterMut<'_> {
        HeapIterMut {
            chunks: self.chunks.iter_mut(),
            current: None,
        }
    }
}

pub struct HeapIter<'a> {
    chunks: std::slice::Iter<'a, Option<Box<HeapChunk>>>,
    current: Option<&'a HeapChunk>,
    slot: usize,
}

impl<'a> Iterator for HeapIter<'a> {
    type Item = &'a JsObject;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(chunk) = self.current {
                if self.slot < chunk.slots.len() {
                    let item = &chunk.slots[self.slot];
                    self.slot += 1;
                    return Some(item);
                }
            }
            let next = self.chunks.next()?;
            self.current = next.as_deref();
            self.slot = 0;
        }
    }
}

pub struct HeapIterMut<'a> {
    chunks: std::slice::IterMut<'a, Option<Box<HeapChunk>>>,
    current: Option<std::slice::IterMut<'a, JsObject>>,
}

impl<'a> Iterator for HeapIterMut<'a> {
    type Item = &'a mut JsObject;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(iter) = &mut self.current
                && let Some(item) = iter.next()
            {
                return Some(item);
            }
            let next = self.chunks.next()?;
            self.current = next.as_deref_mut().map(|chunk| chunk.slots.iter_mut());
        }
    }
}

impl<'a> IntoIterator for &'a HeapArena {
    type Item = &'a JsObject;
    type IntoIter = HeapIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut HeapArena {
    type Item = &'a mut JsObject;
    type IntoIter = HeapIterMut<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl std::ops::Index<usize> for HeapArena {
    type Output = JsObject;

    #[inline]
    fn index(&self, index: usize) -> &JsObject {
        let cid = index >> CHUNK_SHIFT;
        let chunk = self.chunks[cid]
            .as_ref()
            .expect("indexing a released JS heap chunk");
        &chunk.slots[index & CHUNK_MASK]
    }
}

impl std::ops::IndexMut<usize> for HeapArena {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut JsObject {
        let cid = index >> CHUNK_SHIFT;
        let chunk = self.chunks[cid]
            .as_mut()
            .expect("indexing a released JS heap chunk");
        &mut chunk.slots[index & CHUNK_MASK]
    }
}

impl std::fmt::Debug for HeapArena {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeapArena")
            .field("len", &self.len())
            .field("capacity", &self.capacity())
            .field("live", &self.live)
            .finish()
    }
}
