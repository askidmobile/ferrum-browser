//! Descriptor table for heap-held kinds (strings, symbols, bigints).
//!
//! Today these kinds live inline inside `JsVal` as `JsString`/`Rc<str>`/
//! `BigInt` payloads, which is why `JsVal` is 24 bytes. A compact 8-byte
//! value stores only a 32-bit descriptor index into this table.
//!
//! Alternatives considered for the reference payload:
//! 1. **Descriptor table (chosen).** Access cost: one extra load of the
//!    table slot before the `Rc`/`Arc` dereference; slots are dense and
//!    cache-friendly. GC: the table strongly owns every entry, indices are
//!    stable across sweeps (freelist reuse), and a moving collector can
//!    update the interior of a slot without rewriting any value word.
//!    Interning gives O(1) equality: equal strings and equal bigints share
//!    one descriptor, so strict equality is a payload compare with no
//!    unpacking.
//! 2. **Raw pointer in the payload.** Fastest access (no table load) and
//!    no table to sweep, but 48-bit virtual-address assumptions leak into
//!    the encoding, no dedup/interning is possible (equality needs content
//!    compares), and a moving GC would have to find and rewrite every live
//!    value word (exact stack maps + barriers everywhere).
//! 3. **Per-type tables.** Same indirection as (1) with better locality per
//!    type but two tags to dispatch instead of one; revisit if profiling
//!    shows descriptor loads are hot.
//!
//! Ownership: the table holds strong `Rc`/`Arc`/`JsString` clones. Entries
//! stay alive until the v2 GC marks reachability (`mark`) and sweeps
//! (`sweep`); unmarked slots go to the freelist and are reused. Intern maps
//! are rebuilt from surviving slots on sweep. Symbol identity is preserved
//! by keying on the `Rc` pointer: two `Symbol('a')` values never share a
//! descriptor, while `1n === 1n` holds because bigints are interned by value.

use crate::value::fxhash::{fx_hash_map, FxHashMap};
use crate::value::{BigInt, JsString, JsVal};
use crate::v2::value::js_string_hash;
use std::rc::Rc;

pub(crate) enum HeapEntry {
    Str(JsString),
    Symbol(Rc<str>),
    BigInt(BigInt),
}

pub struct HeapTable {
    slots: Vec<Option<HeapEntry>>,
    free: Vec<u32>,
    marks: Vec<bool>,
    /// Fresh allocations since the last sweep: the v2 interpreter uses it
    /// to trigger mid-execution reclamation of dead string descriptors.
    allocs_since_sweep: usize,
    // Hash-bucket -> candidate slots; exact content equality decides hits,
    // so distinct strings never collide even when their textual keys do
    // (ill-formed `Wide` strings share a lossy view).
    str_map: FxHashMap<u64, Vec<u32>>,
    // Rc pointer address -> slot: same Rc maps to the same descriptor.
    sym_map: FxHashMap<usize, u32>,
    big_map: FxHashMap<BigInt, u32>,
}

impl Default for HeapTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HeapTable {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            marks: Vec::new(),
            allocs_since_sweep: 0,
            str_map: fx_hash_map(),
            sym_map: fx_hash_map(),
            big_map: fx_hash_map(),
        }
    }

    /// Fresh allocations since the last sweep.
    pub fn allocations_since_sweep(&self) -> usize {
        self.allocs_since_sweep
    }

    /// Heap bytes owned by the v2 descriptor table (slots, freelist, marks,
    /// interning maps and the string/symbol payloads they hold).
    pub fn accounted_bytes(&self) -> usize {
        let mut bytes = self
            .slots
            .capacity()
            .saturating_mul(std::mem::size_of::<Option<HeapEntry>>())
            .saturating_add(self.free.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .saturating_add(self.marks.capacity())
            .saturating_add(self.str_map.capacity().saturating_mul(32))
            .saturating_add(self.sym_map.capacity().saturating_mul(24))
            .saturating_add(self.big_map.capacity().saturating_mul(48));
        for entry in self.slots.iter().flatten() {
            bytes = bytes.saturating_add(match entry {
                HeapEntry::Str(s) => s.buffer_bytes(),
                HeapEntry::Symbol(s) => 2 * std::mem::size_of::<usize>() + s.len(),
                HeapEntry::BigInt(_) => 2 * std::mem::size_of::<usize>(),
            });
        }
        bytes
    }

    /// Allocate (or reuse) a slot holding `entry`.
    fn alloc(&mut self, entry: HeapEntry) -> u32 {
        self.allocs_since_sweep += 1;
        if let Some(idx) = self.free.pop() {
            self.slots[idx as usize] = Some(entry);
            self.marks[idx as usize] = false;
            return idx;
        }
        let idx = self.slots.len() as u32;
        self.slots.push(Some(entry));
        self.marks.push(false);
        idx
    }

    /// Intern a string by content: equal content shares one descriptor, so
    /// string equality is a payload compare (no unpacking).
    pub fn intern_str(&mut self, s: &JsString) -> u32 {
        let h = js_string_hash(s);
        if let Some(candidates) = self.str_map.get(&h) {
            for &idx in candidates {
                if let Some(HeapEntry::Str(existing)) = &self.slots[idx as usize] {
                    if existing == s {
                        return idx;
                    }
                }
            }
        }
        let idx = self.alloc(HeapEntry::Str(s.clone()));
        self.str_map.entry(h).or_default().push(idx);
        idx
    }

    /// Intern a symbol by identity: the same `Rc` maps to the same slot;
    /// distinct symbols with equal descriptions stay distinct.
    pub fn intern_symbol(&mut self, s: &Rc<str>) -> u32 {
        let key = Rc::as_ptr(s) as *const u8 as usize;
        if let Some(&idx) = self.sym_map.get(&key) {
            return idx;
        }
        let idx = self.alloc(HeapEntry::Symbol(s.clone()));
        self.sym_map.insert(key, idx);
        idx
    }

    /// Intern a bigint by value: equal values share one descriptor, which
    /// matches JS `===` semantics for BigInt primitives (`1n === 1n`).
    pub fn intern_bigint(&mut self, b: &BigInt) -> u32 {
        if let Some(&idx) = self.big_map.get(b) {
            return idx;
        }
        let idx = self.alloc(HeapEntry::BigInt(b.clone()));
        self.big_map.insert(b.clone(), idx);
        idx
    }

    /// Decode a descriptor into the `JsVal` it represents.
    pub fn to_js(&self, idx: u32) -> JsVal {
        match self.slots[idx as usize].as_ref().expect("dangling heap descriptor") {
            HeapEntry::Str(s) => JsVal::Str(s.clone()),
            HeapEntry::Symbol(s) => JsVal::Symbol(s.clone()),
            HeapEntry::BigInt(b) => JsVal::BigInt(b.clone()),
        }
    }

    /// Strict equality of two descriptors. Interned strings and bigints are
    /// equal exactly when their indices match; bigints with distinct indices
    /// fall back to a content compare (rare path).
    pub fn strict_eq(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        match (&self.slots[a as usize], &self.slots[b as usize]) {
            (Some(HeapEntry::BigInt(x)), Some(HeapEntry::BigInt(y))) => x == y,
            _ => false,
        }
    }

    /// JS truthiness of a descriptor: the empty string is falsy, `0n` is
    /// falsy, other symbols and bigints are truthy (used by the v2
    /// interpreter's branch ops without unpacking the value into a `JsVal`).
    pub fn is_truthy(&self, idx: u32) -> bool {
        match &self.slots[idx as usize] {
            Some(HeapEntry::Str(s)) => !s.is_empty(),
            Some(HeapEntry::Symbol(_)) => true,
            Some(HeapEntry::BigInt(b)) => !b.zero(),
            None => false,
        }
    }

    /// Mark a descriptor as reachable for the next sweep.
    pub fn mark(&mut self, idx: u32) {
        self.marks[idx as usize] = true;
    }

    /// Free every unmarked slot since the last sweep, rebuilding intern maps
    /// from the survivors. Returns the number of freed slots.
    pub fn sweep(&mut self) -> usize {
        let mut freed = 0;
        self.allocs_since_sweep = 0;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.is_some() && !self.marks[i] {
                *slot = None;
                self.free.push(i as u32);
                freed += 1;
            }
            if self.marks[i] {
                self.marks[i] = false;
            }
        }
        self.rebuild_maps();
        freed
    }

    fn rebuild_maps(&mut self) {
        self.str_map = fx_hash_map();
        self.sym_map = fx_hash_map();
        self.big_map = fx_hash_map();
        for (i, slot) in self.slots.iter().enumerate() {
            match slot {
                Some(HeapEntry::Str(s)) => {
                    self.str_map.entry(js_string_hash(s)).or_default().push(i as u32);
                }
                Some(HeapEntry::Symbol(s)) => {
                    self.sym_map.insert(Rc::as_ptr(s) as *const u8 as usize, i as u32);
                }
                Some(HeapEntry::BigInt(b)) => {
                    self.big_map.insert(b.clone(), i as u32);
                }
                None => {}
            }
        }
    }

    /// Number of live (allocated) descriptors.
    pub fn live(&self) -> usize {
        self.slots.len() - self.free.len()
    }

    /// Capacity of the descriptor arena (live + free slots).
    pub fn slots_len(&self) -> usize {
        self.slots.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_str(s: &str) -> JsString {
        assert!(s.len() > 14, "use a payload that leaves the inline storage");
        JsString::from(s)
    }

    #[test]
    fn string_interning_and_equality() {
        let mut t = HeapTable::new();
        let a = long_str("the quick brown fox jumps over");
        let b = long_str("the quick brown fox jumps over");
        let c = long_str("the quick brown fox jumps oveX");
        let ia = t.intern_str(&a);
        let ib = t.intern_str(&b);
        let ic = t.intern_str(&c);
        assert_eq!(ia, ib, "equal content must share one descriptor");
        assert_ne!(ia, ic);
        assert_eq!(t.live(), 2);
        assert!(t.strict_eq(ia, ib));
        assert!(!t.strict_eq(ia, ic));
        // Empty and short strings go through the same path.
        let e1 = t.intern_str(&JsString::from(""));
        let e2 = t.intern_str(&JsString::from(""));
        assert_eq!(e1, e2);
    }

    #[test]
    fn symbol_identity_preserved() {
        let mut t = HeapTable::new();
        let s1: Rc<str> = Rc::from("alpha");
        let s2: Rc<str> = Rc::from("alpha");
        let i1 = t.intern_symbol(&s1.clone());
        let i1_again = t.intern_symbol(&s1);
        let i2 = t.intern_symbol(&s2);
        assert_eq!(i1, i1_again, "same Rc -> same descriptor");
        assert_ne!(i1, i2, "distinct symbols never share a descriptor");
        assert!(!t.strict_eq(i1, i2));
    }

    #[test]
    fn bigint_value_interning() {
        let mut t = HeapTable::new();
        let a = BigInt::signed(123456789);
        let b = BigInt::signed(123456789);
        let c = BigInt::signed(1234567890);
        let ia = t.intern_bigint(&a);
        let ib = t.intern_bigint(&b);
        let ic = t.intern_bigint(&c);
        assert_eq!(ia, ib);
        assert_ne!(ia, ic);
        assert!(t.strict_eq(ia, ib));
    }

    #[test]
    fn descriptors_survive_gc_and_sweep_reclaims_unmarked() {
        let mut t = HeapTable::new();
        let keep = long_str("kept across garbage collections");
        let drop_me = long_str("garbage string awaiting collection");
        let ik = t.intern_str(&keep);
        let id = t.intern_str(&drop_me);
        assert_ne!(ik, id);

        // The v2 GC traces roots and marks reachable descriptors.
        t.mark(ik);
        let freed = t.sweep();
        assert_eq!(freed, 1);
        assert_eq!(t.live(), 1);
        assert_eq!(t.slots_len(), 2);

        // The survivor keeps its content and its index.
        match t.to_js(ik) {
            JsVal::Str(s) => assert_eq!(&*s, &*keep),
            other => panic!("expected the surviving string, got {other:?}"),
        }
        assert!(t.strict_eq(ik, ik));

        // The freed slot is reused for the next allocation.
        let fresh = long_str("a brand new string allocation");
        let ifr = t.intern_str(&fresh);
        assert_eq!(ifr, id, "freelist slot must be reused");
        assert_eq!(t.live(), 2);

        // Sweeping everything (no marks) frees all live descriptors.
        let freed = t.sweep();
        assert_eq!(freed, 2);
        assert_eq!(t.live(), 0);
    }

    #[test]
    fn intern_maps_rebuilt_after_sweep() {
        let mut t = HeapTable::new();
        let s = long_str("intern map survives sweeping");
        let i1 = t.intern_str(&s);
        t.mark(i1);
        t.sweep();
        let i2 = t.intern_str(&s);
        assert_eq!(i1, i2, "re-interning a survivor must hit the map");
        let other = long_str("another string after sweeping");
        let io = t.intern_str(&other);
        assert_ne!(i1, io);
        assert!(t.strict_eq(io, io));
    }
}
