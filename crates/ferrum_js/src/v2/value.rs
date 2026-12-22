//! Common value interface shared by the compact v2 encodings, plus the
//! boundary conversions to/from the existing `JsVal` representation.
//!
//! Both 8-byte encodings agree on semantics:
//! - smis are 32-bit signed integers stored without boxing;
//! - non-smi doubles are raw f64 bits in `NanBox`, boxed into a pool in
//!   `TagPayload` (a 48-bit payload cannot hold a full f64 word);
//! - every NaN input is canonicalized to one bit pattern so tagged payload
//!   space can never alias a number (`NanBox`); `TagPayload` boxes the
//!   canonical NaN like any other double;
//! - `-0.0` keeps its double form and its sign bit (never smi-ized);
//! - `undefined`, `null` and the array-hole placeholder are distinct values.

use crate::value::fxhash::FxHasher;
use crate::value::{JsString, JsVal, ObjId};
use crate::v2::heap::HeapTable;
use std::hash::Hasher;
use std::rc::Rc;

/// Smi width shared by both encodings: 32-bit signed. The classic 31-bit
/// variant is a strict subset; switching widths is a constant change in the
/// two encoding modules, and the boundary tests cover both ±2^30 and ±2^31.
pub const SMI_BITS: u32 = 32;

/// True when the f64 value is exactly representable as an smi and should be
/// materialized as one at the `JsVal` boundary. `-0.0` is excluded so its
/// sign bit survives a round trip; `NaN`/`±Infinity` fail the range checks.
#[inline]
pub fn f64_is_smi(n: f64) -> bool {
    n.trunc() == n && (n != 0.0 || n.is_sign_positive())
        && n >= i32::MIN as f64 && n <= i32::MAX as f64
}

/// Encoding-neutral interface used by the v2 interpreter and the boundary
/// conversions. Numeric fast paths (smi/smi) never allocate; the double
/// paths route through `from_f64`. `Clone` instead of `Copy` so the 24-byte
/// `JsVal` baseline can implement the same interface: for the compact
/// encodings a clone is a plain 8-byte copy.
pub trait V2Value: Clone {
    /// Side state the encoding needs: empty for `JsVal`/`NanBox`, the
    /// double-box pool for `TagPayload`.
    type Ctx: Default;

    /// Store a double. NaN inputs are canonicalized by the encoding.
    fn from_f64(v: f64, ctx: &mut Self::Ctx) -> Self;
    fn from_smi(v: i32) -> Self;
    /// Decode any number (smi or double) to f64; `None` for non-numbers.
    fn as_f64(&self, ctx: &Self::Ctx) -> Option<f64>;
    fn as_smi(&self) -> Option<i32>;
    fn as_bool(&self) -> Option<bool>;

    /// Numeric add of two number operands (fast smi path, then f64).
    /// Non-number operands are a bytecode-level bug: the interpreter only
    /// applies arithmetic to numbers.
    fn add(self, rhs: Self, ctx: &mut Self::Ctx) -> Self;
    /// Numeric multiply of two number operands.
    fn mul(self, rhs: Self, ctx: &mut Self::Ctx) -> Self;
    /// Numeric `<` of two number operands, producing a boolean value.
    fn lt(self, rhs: Self, ctx: &Self::Ctx) -> Self;

    fn undefined() -> Self;
    fn null() -> Self;
    /// Placeholder for holes in dense arrays. `JsVal` has no hole form:
    /// today's engine models holes with a side table (`SparseArray`), so the
    /// conversion back to `JsVal` refuses holes.
    fn hole() -> Self;
    fn from_bool(b: bool) -> Self;

    fn is_undefined(&self) -> bool;
    fn is_null(&self) -> bool;
    fn is_hole(&self) -> bool;
    /// True for smis and doubles alike.
    fn is_number(&self) -> bool;
    fn is_object(&self) -> bool;
    fn from_object(index: usize, html_dda: bool) -> Self;
    fn as_object(&self) -> Option<(usize, bool)>;
    fn from_heap_ref(desc: u32) -> Self;
    fn as_heap_ref(&self) -> Option<u32>;

    /// Deterministic 64-bit digest of the encoded word. Used by the
    /// benchmark harness for checksums and anti-DCE; digests are only
    /// comparable within one representation (heap references resolve
    /// differently per encoding).
    fn digest(&self) -> u64;
}

/// Materialize a number at the `JsVal` boundary: smi when integral and in
/// range, double otherwise (`-0.0` keeps its double form).
#[inline]
pub fn number_from_f64<V: V2Value>(n: f64, ctx: &mut V::Ctx) -> V {
    if f64_is_smi(n) {
        V::from_smi(n as i32)
    } else {
        V::from_f64(n, ctx)
    }
}

/// Convert an existing `JsVal` into the compact encoding. Heap-held kinds
/// (strings, symbols, bigints) move behind descriptor indices in `heap`.
pub fn js_to_v2<V: V2Value>(v: &JsVal, heap: &mut HeapTable, ctx: &mut V::Ctx) -> V {
    match v {
        JsVal::Undefined => V::undefined(),
        JsVal::Null => V::null(),
        JsVal::Bool(b) => V::from_bool(*b),
        JsVal::Number(n) => number_from_f64::<V>(*n, ctx),
        JsVal::Str(s) => V::from_heap_ref(heap.intern_str(s)),
        JsVal::Symbol(s) => V::from_heap_ref(heap.intern_symbol(s)),
        JsVal::BigInt(b) => V::from_heap_ref(heap.intern_bigint(b)),
        JsVal::Object(id) => V::from_object(id.0, id.is_html_dda()),
    }
}

/// Convert a compact value back to `JsVal`. Holes have no `JsVal` form.
pub fn v2_to_js<V: V2Value>(v: V, heap: &HeapTable, ctx: &V::Ctx) -> JsVal {
    if let Some(i) = v.as_smi() {
        return JsVal::Number(i as f64);
    }
    if let Some(d) = v.as_f64(ctx) {
        return JsVal::Number(d);
    }
    if v.is_undefined() {
        return JsVal::Undefined;
    }
    if v.is_null() {
        return JsVal::Null;
    }
    if let Some(b) = v.as_bool() {
        return JsVal::Bool(b);
    }
    if let Some((index, dda)) = v.as_object() {
        return JsVal::Object(ObjId::allocated(index, dda));
    }
    if let Some(h) = v.as_heap_ref() {
        return heap.to_js(h);
    }
    panic!("v2 array hole has no JsVal representation");
}

// ---------------------------------------------------------------------------
// JsVal as the third (24-byte) implementation of the same interface. This is
// the baseline the encodings are measured against; it has no smi form and
// keeps strings/symbols/bigints inline as `Arc`/`Rc` payloads.
// ---------------------------------------------------------------------------

impl V2Value for JsVal {
    type Ctx = ();

    #[inline]
    fn from_f64(v: f64, _ctx: &mut ()) -> Self {
        JsVal::Number(v)
    }
    #[inline]
    fn from_smi(v: i32) -> Self {
        JsVal::Number(v as f64)
    }
    #[inline]
    fn as_f64(&self, _ctx: &()) -> Option<f64> {
        match self {
            JsVal::Number(n) => Some(*n),
            _ => None,
        }
    }
    // `JsVal` stores every number as f64: there is no unboxed smi to decode.
    #[inline]
    fn as_smi(&self) -> Option<i32> {
        None
    }
    #[inline]
    fn as_bool(&self) -> Option<bool> {
        match self {
            JsVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    #[inline]
    fn add(self, rhs: Self, _ctx: &mut ()) -> Self {
        match (self, rhs) {
            (JsVal::Number(a), JsVal::Number(b)) => JsVal::Number(a + b),
            _ => panic!("JsVal::add on non-number"),
        }
    }
    #[inline]
    fn mul(self, rhs: Self, _ctx: &mut ()) -> Self {
        match (self, rhs) {
            (JsVal::Number(a), JsVal::Number(b)) => JsVal::Number(a * b),
            _ => panic!("JsVal::mul on non-number"),
        }
    }
    #[inline]
    fn lt(self, rhs: Self, _ctx: &()) -> Self {
        match (self, rhs) {
            (JsVal::Number(a), JsVal::Number(b)) => JsVal::Bool(a < b),
            _ => panic!("JsVal::lt on non-number"),
        }
    }
    #[inline]
    fn undefined() -> Self {
        JsVal::Undefined
    }
    #[inline]
    fn null() -> Self {
        JsVal::Null
    }
    // No hole form in the current representation.
    #[inline]
    fn hole() -> Self {
        panic!("JsVal has no hole representation")
    }
    #[inline]
    fn from_bool(b: bool) -> Self {
        JsVal::Bool(b)
    }
    #[inline]
    fn is_undefined(&self) -> bool {
        matches!(self, JsVal::Undefined)
    }
    #[inline]
    fn is_null(&self) -> bool {
        matches!(self, JsVal::Null)
    }
    #[inline]
    fn is_hole(&self) -> bool {
        false
    }
    #[inline]
    fn is_number(&self) -> bool {
        matches!(self, JsVal::Number(_))
    }
    #[inline]
    fn is_object(&self) -> bool {
        matches!(self, JsVal::Object(_))
    }
    #[inline]
    fn from_object(index: usize, html_dda: bool) -> Self {
        JsVal::Object(ObjId::allocated(index, html_dda))
    }
    #[inline]
    fn as_object(&self) -> Option<(usize, bool)> {
        match self {
            JsVal::Object(id) => Some((id.0, id.is_html_dda())),
            _ => None,
        }
    }
    // Heap objects stay inline in a `JsVal`; descriptor refs only exist in
    // the v2 encodings, so this direction is never exercised.
    #[inline]
    fn from_heap_ref(_desc: u32) -> Self {
        panic!("JsVal keeps heap objects inline; no descriptor form")
    }
    #[inline]
    fn as_heap_ref(&self) -> Option<u32> {
        None
    }
    #[inline]
    fn digest(&self) -> u64 {
        match self {
            JsVal::Undefined => 0xD1F0_0000_0000_0000,
            JsVal::Null => 0xD1F1_0000_0000_0000,
            JsVal::Bool(b) => 0xD1F2_0000_0000_0000 | *b as u64,
            JsVal::Number(n) => 0xD1F3_0000_0000_0000 ^ n.to_bits(),
            JsVal::BigInt(_) => 0xD1F4_0000_0000_0000,
            JsVal::Str(s) => 0xD1F5_0000_0000_0000 ^ js_string_hash(&s),
            JsVal::Symbol(s) => 0xD1F6_0000_0000_0000 ^ Rc::as_ptr(&s) as *const u8 as usize as u64,
            JsVal::Object(id) => 0xD1F7_0000_0000_0000 ^ (id.0 as u64) << 1 | id.is_html_dda() as u64,
        }
    }
}

/// Hash a string by content, including the raw UTF-16 units of ill-formed
/// `Wide` storage, so distinct strings never share an intern bucket key.
pub(crate) fn js_string_hash(s: &JsString) -> u64 {
    let mut h = FxHasher::default();
    h.write(s.as_bytes());
    if let Some(units) = s.raw_units() {
        for u in units {
            h.write_u16(*u);
        }
    }
    h.finish()
}
