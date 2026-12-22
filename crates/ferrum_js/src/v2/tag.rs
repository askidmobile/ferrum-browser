//! Tag + payload 8-byte value: a 16-bit tag in the top half and a 48-bit
//! payload for indices and small flags. This is the classic V8/JVM style
//! alternative measured in stage 1.
//!
//! A full f64 does not fit a 48-bit payload, so non-smi numbers are boxed:
//! the payload is an index into a `DoublePool`, the counterpart of a
//! HeapNumber allocation. The pool here is a stand-in for GC-allocated
//! HeapNumbers — bump allocation into one of two buffers with a swap
//! emulating a semi-space nursery — so the benchmark measures steady-state
//! decode/encode cost, not a leak. The encoding itself only stores the
//! index; keeping boxes alive is the runtime's job (GC in the real engine,
//! `Default` pools in tests).
//!
//! Invariants:
//! - smi words have tag `0x0000` in the top 16 bits (word `0` is smi `0`);
//! - every NaN input is canonicalized to `CANON_NAN` before boxing;
//! - `-0.0` is boxed (never smi-ized), preserving its sign bit.

use crate::v2::nan::CANON_NAN;
use crate::v2::value::V2Value;

const TAG_SMI: u64 = 0x0000;
const TAG_DOUBLE: u64 = 0x0001;
const TAG_OBJECT: u64 = 0x0002;
const TAG_HEAP_REF: u64 = 0x0003;
const TAG_BOOL: u64 = 0x0004;
const TAG_UNDEFINED: u64 = 0x0005;
const TAG_NULL: u64 = 0x0006;
const TAG_HOLE: u64 = 0x0007;

const PAYLOAD: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Storage of boxed doubles for `TagPayload`. This is a stand-in for
/// GC-allocated HeapNumbers: bump allocation into one of two buffers; when
/// the current buffer fills, the pool swaps to the other (clearing it),
/// like a semi-space nursery. A boxed value stays readable for one full
/// buffer of subsequent allocations ("grace window"), which covers every
/// transient value in the workloads; genuinely long-lived doubles are the
/// runtime's GC responsibility and must not rely on the stand-in.
pub struct DoublePool {
    bufs: [Vec<f64>; 2],
    cur: usize,
    limit: usize,
}

impl Default for DoublePool {
    fn default() -> Self {
        // 2 buffers of 2^20 doubles = 16 MiB per encoding context.
        Self { bufs: [Vec::new(), Vec::new()], cur: 0, limit: 1 << 20 }
    }
}

impl DoublePool {
    /// Allocate a box holding `v`. The returned index carries the buffer
    /// (space) bit in the top position, so reads resolve even after the
    /// pool swapped buffers.
    #[inline]
    pub fn alloc(&mut self, v: f64) -> u32 {
        if self.bufs[self.cur].len() >= self.limit {
            self.cur = 1 - self.cur;
            self.bufs[self.cur].clear();
        }
        self.bufs[self.cur].push(v);
        let pos = (self.bufs[self.cur].len() - 1) as u32;
        ((self.cur as u32) << 31) | pos
    }
    #[inline]
    pub fn get(&self, idx: u32) -> f64 {
        // Reads beyond the grace window (two buffer swaps) are the caller's
        // bug, not a decoding concern: the runtime GC keeps long-lived
        // boxes alive; this stand-in does not.
        self.bufs[(idx >> 31) as usize][(idx & 0x7FFF_FFFF) as usize]
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.bufs[self.cur].len()
    }
}

/// Tag + payload value, 8 bytes on all 64-bit targets.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct TagPayload(u64);

impl TagPayload {
    /// Raw word access for checksums and tests.
    #[inline]
    pub fn bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub fn bool_(b: bool) -> Self {
        Self::with(TAG_BOOL, b as u64)
    }
    #[inline]
    pub fn smi(v: i32) -> Self {
        Self::with(TAG_SMI, v as u32 as u64)
    }
    #[inline]
    pub fn object(index: usize, html_dda: bool) -> Self {
        debug_assert!(index <= (u32::MAX as usize) >> 1, "object index overflow");
        Self::with(TAG_OBJECT, ((index as u64) << 1) | html_dda as u64)
    }
    #[inline]
    pub fn heap_ref(desc: u32) -> Self {
        Self::with(TAG_HEAP_REF, desc as u64)
    }

    #[inline]
    fn with(tag: u64, payload: u64) -> Self {
        debug_assert!(payload & !PAYLOAD == 0, "payload overflow");
        Self((tag << 48) | payload)
    }

    #[inline]
    fn tag_word(self) -> u64 {
        self.0 >> 48
    }

    #[cfg(test)]
    #[inline]
    fn double_idx(self) -> Option<u32> {
        if self.tag_word() == TAG_DOUBLE {
            Some((self.0 & u32::MAX as u64) as u32)
        } else {
            None
        }
    }
}

impl V2Value for TagPayload {
    type Ctx = DoublePool;

    #[inline]
    fn from_f64(v: f64, ctx: &mut DoublePool) -> Self {
        let v = if v.is_nan() { f64::from_bits(CANON_NAN) } else { v };
        Self::with(TAG_DOUBLE, ctx.alloc(v) as u64)
    }
    #[inline]
    fn from_smi(v: i32) -> Self {
        Self::smi(v)
    }
    #[inline]
    fn as_f64(&self, ctx: &DoublePool) -> Option<f64> {
        let t = self.tag_word();
        if t == TAG_DOUBLE {
            Some(ctx.get((self.0 & u32::MAX as u64) as u32))
        } else if t == TAG_SMI {
            Some(self.0 as u32 as i32 as f64)
        } else {
            None
        }
    }
    #[inline]
    fn as_smi(&self) -> Option<i32> {
        if self.tag_word() == TAG_SMI {
            Some(self.0 as u32 as i32)
        } else {
            None
        }
    }
    #[inline]
    fn as_bool(&self) -> Option<bool> {
        if self.tag_word() == TAG_BOOL {
            Some(self.0 & PAYLOAD != 0)
        } else {
            None
        }
    }

    #[inline]
    fn add(self, rhs: Self, ctx: &mut DoublePool) -> Self {
        let a = self.0;
        let b = rhs.0;
        if a >> 48 == TAG_SMI && b >> 48 == TAG_SMI {
            let (x, y) = (a as u32 as i32, b as u32 as i32);
            return match x.checked_add(y) {
                Some(s) => Self::smi(s),
                // i32 + i32 is exact in f64, so the overflow path is lossless.
                None => Self::from_f64(x as f64 + y as f64, ctx),
            };
        }
        let (Some(x), Some(y)) = (self.as_f64(ctx), rhs.as_f64(ctx)) else {
            panic!("TagPayload::add on non-number");
        };
        Self::from_f64(x + y, ctx)
    }

    #[inline]
    fn mul(self, rhs: Self, ctx: &mut DoublePool) -> Self {
        let a = self.0;
        let b = rhs.0;
        if a >> 48 == TAG_SMI && b >> 48 == TAG_SMI {
            let (x, y) = (a as u32 as i32, b as u32 as i32);
            let p = x as i64 * y as i64;
            if p >= i32::MIN as i64 && p <= i32::MAX as i64 {
                // A zero product keeps the f64 sign: 0 * -1 is -0 in JS.
                if p != 0 {
                    return Self::smi(p as i32);
                }
                return Self::from_f64(x as f64 * y as f64, ctx);
            }
            return Self::from_f64(p as f64, ctx);
        }
        let (Some(x), Some(y)) = (self.as_f64(ctx), rhs.as_f64(ctx)) else {
            panic!("TagPayload::mul on non-number");
        };
        Self::from_f64(x * y, ctx)
    }

    #[inline]
    fn lt(self, rhs: Self, ctx: &DoublePool) -> Self {
        if self.0 >> 48 == TAG_SMI && rhs.0 >> 48 == TAG_SMI {
            let (x, y) = (self.0 as u32 as i32, rhs.0 as u32 as i32);
            return Self::bool_(x < y);
        }
        let (Some(x), Some(y)) = (self.as_f64(ctx), rhs.as_f64(ctx)) else {
            panic!("TagPayload::lt on non-number");
        };
        Self::bool_(x < y)
    }

    #[inline]
    fn undefined() -> Self {
        Self::with(TAG_UNDEFINED, 0)
    }
    #[inline]
    fn null() -> Self {
        Self::with(TAG_NULL, 0)
    }
    #[inline]
    fn hole() -> Self {
        Self::with(TAG_HOLE, 0)
    }
    #[inline]
    fn from_bool(b: bool) -> Self {
        Self::bool_(b)
    }
    #[inline]
    fn is_undefined(&self) -> bool {
        self.tag_word() == TAG_UNDEFINED
    }
    #[inline]
    fn is_null(&self) -> bool {
        self.tag_word() == TAG_NULL
    }
    #[inline]
    fn is_hole(&self) -> bool {
        self.tag_word() == TAG_HOLE
    }
    #[inline]
    fn is_number(&self) -> bool {
        let t = self.tag_word();
        t == TAG_SMI || t == TAG_DOUBLE
    }
    #[inline]
    fn is_object(&self) -> bool {
        self.tag_word() == TAG_OBJECT
    }
    #[inline]
    fn from_object(index: usize, html_dda: bool) -> Self {
        Self::object(index, html_dda)
    }
    #[inline]
    fn as_object(&self) -> Option<(usize, bool)> {
        if self.tag_word() == TAG_OBJECT {
            let p = self.0 & PAYLOAD;
            Some(((p >> 1) as usize, p & 1 != 0))
        } else {
            None
        }
    }
    #[inline]
    fn from_heap_ref(desc: u32) -> Self {
        Self::heap_ref(desc)
    }
    #[inline]
    fn as_heap_ref(&self) -> Option<u32> {
        if self.tag_word() == TAG_HEAP_REF {
            Some((self.0 & u32::MAX as u64) as u32)
        } else {
            None
        }
    }
    #[inline]
    fn digest(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_domains() {
        assert_eq!(std::mem::size_of::<TagPayload>(), 8);
        assert_eq!(TagPayload::smi(0).bits(), 0);
        let mut pool = DoublePool::default();
        for v in [-0.0f64, 1.5, -1e300, f64::INFINITY, f64::MIN] {
            let boxed = TagPayload::from_f64(v, &mut pool);
            assert!(boxed.as_smi().is_none());
            assert_eq!(boxed.as_f64(&pool).unwrap().to_bits(), v.to_bits());
        }
    }

    #[test]
    fn nan_canonicalization() {
        let mut pool = DoublePool::default();
        for bits in [
            0x7FF8_0000_0000_0001u64,
            0xFFF8_0000_0000_0002,
            0x7FF0_0000_0000_0003,
        ] {
            let v = f64::from_bits(bits);
            assert!(v.is_nan());
            let boxed = TagPayload::from_f64(v, &mut pool);
            assert!(boxed.as_f64(&pool).unwrap().is_nan());
            assert_eq!(boxed.as_f64(&pool).unwrap().to_bits(), 0x7FF8_0000_0000_0000);
        }
    }

    #[test]
    fn smi_boundaries() {
        for i in [i32::MIN, -(1 << 30) - 1, -(1 << 30), 0, 1 << 30, (1 << 30) + 1, i32::MAX] {
            assert_eq!(TagPayload::smi(i).as_smi(), Some(i));
        }
        let mut pool = DoublePool::default();
        let over = TagPayload::from_f64(i32::MAX as f64 + 1.0, &mut pool);
        assert!(over.as_smi().is_none());
        assert_eq!(over.as_f64(&pool).unwrap(), i32::MAX as f64 + 1.0);
    }

    #[test]
    fn neg_zero_and_arithmetic() {
        let mut pool = DoublePool::default();
        let z = TagPayload::from_f64(-0.0, &mut pool);
        let idx = z.double_idx().unwrap();
        assert_eq!(pool.get(idx).to_bits(), 0x8000_0000_0000_0000);

        let s = TagPayload::smi(i32::MAX).add(TagPayload::smi(1), &mut pool);
        assert!(s.as_smi().is_none(), "overflow must leave the smi domain");
        assert_eq!(s.as_f64(&pool).unwrap(), i32::MAX as f64 + 1.0);

        let before = pool.len();
        // Pure smi arithmetic must not allocate boxes.
        let _ = TagPayload::smi(2).add(TagPayload::smi(3), &mut pool);
        assert_eq!(pool.len(), before, "smi fast path must not allocate");

        assert_eq!(
            TagPayload::smi(2).lt(TagPayload::smi(3), &pool).as_bool(),
            Some(true)
        );

        // JS signed zero: 0 * -1 is -0, matching the f64 baseline.
        let z = TagPayload::smi(0).mul(TagPayload::smi(-1), &mut pool);
        assert_eq!(z.as_f64(&pool).unwrap().to_bits(), 0x8000_0000_0000_0000);
        let z = TagPayload::smi(-1).mul(TagPayload::smi(0), &mut pool);
        assert_eq!(z.as_f64(&pool).unwrap().to_bits(), 0x8000_0000_0000_0000);
    }

    #[test]
    fn sentinel_kinds_are_distinct() {
        let vals = [
            TagPayload::undefined(),
            TagPayload::null(),
            TagPayload::hole(),
            TagPayload::bool_(false),
            TagPayload::bool_(true),
            TagPayload::smi(0),
            TagPayload::object(7, false),
            TagPayload::object(7, true),
            TagPayload::heap_ref(9),
        ];
        for (i, a) in vals.iter().enumerate() {
            for (j, b) in vals.iter().enumerate() {
                assert_eq!(a == b, i == j, "{a:?} vs {b:?}");
            }
        }
        assert_eq!(TagPayload::object(7, false).as_object(), Some((7, false)));
        assert_eq!(TagPayload::heap_ref(9).as_heap_ref(), Some(9));
    }
}
