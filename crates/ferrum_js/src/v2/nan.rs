//! NaN-boxed 8-byte value: doubles keep their raw f64 bit patterns, and
//! every other kind lives in the quiet-NaN space with a 16-bit tag in the
//! top half and a 48-bit payload. This is the WebKit/LuaJIT style encoding.
//!
//! Invariants:
//! - a word is a double iff `(bits & 0xFFF8_0000_0000_0000) != 0xFFF8_...`;
//!   the only 64-bit patterns that satisfy the masked test are non-NaN
//!   doubles and the canonical NaN itself;
//! - tagged words have the sign bit set on top of the quiet-NaN pattern
//!   (top 16 bits `0xFFF8..0xFFFF`), so they are negative NaNs — impossible
//!   for a stored double because every NaN input is canonicalized;
//! - the one NaN value we ever store is `CANON_NAN` (`0x7FF8_0000_0000_0000`),
//!   which decodes back to JS `NaN`;
//! - `-0.0` is a raw double (`0x8000_0000_0000_0000`) and survives intact.

use crate::v2::value::V2Value;

/// Top-of-word mask separating the double domain from the tag domain.
const TAG_TEST: u64 = 0xFFF8_0000_0000_0000;
/// The single NaN bit pattern stored for every JS `NaN` input.
pub(crate) const CANON_NAN: u64 = 0x7FF8_0000_0000_0000;

const TAG_UNDEFINED: u64 = 0xFFF8_0000_0000_0000;
const TAG_NULL: u64 = 0xFFF9_0000_0000_0000;
const TAG_HOLE: u64 = 0xFFFA_0000_0000_0000;
const TAG_BOOL: u64 = 0xFFFB_0000_0000_0000;
const TAG_SMI: u64 = 0xFFFC_0000_0000_0000;
const TAG_OBJECT: u64 = 0xFFFD_0000_0000_0000;
const TAG_HEAP_REF: u64 = 0xFFFE_0000_0000_0000;

const TOP16: u64 = 0xFFFF_0000_0000_0000;
/// Payload bits below the 16-bit tag: 48 bits for indices and flags.
const PAYLOAD: u64 = 0x0000_FFFF_FFFF_FFFF;

/// NaN-boxed value, 8 bytes on all 64-bit targets.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct NanBox(u64);

impl NanBox {
    /// Raw word access for checksums and tests.
    #[inline]
    pub fn bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub fn bool_(b: bool) -> Self {
        Self(TAG_BOOL | b as u64)
    }
    #[inline]
    pub fn smi(v: i32) -> Self {
        Self(TAG_SMI | v as u32 as u64)
    }
    #[inline]
    pub fn object(index: usize, html_dda: bool) -> Self {
        debug_assert!(index <= (u32::MAX as usize) >> 1, "object index overflow");
        Self(TAG_OBJECT | ((index as u64) << 1) | html_dda as u64)
    }
    #[inline]
    pub fn heap_ref(desc: u32) -> Self {
        Self(TAG_HEAP_REF | desc as u64)
    }

    #[inline]
    fn tag_word(self) -> u64 {
        self.0 & TOP16
    }
}

impl V2Value for NanBox {
    type Ctx = ();

    #[inline]
    fn from_f64(v: f64, _ctx: &mut ()) -> Self {
        // Canonicalize every NaN (quiet or signaling) to one pattern so the
        // tag domain can never alias a stored number.
        if v.is_nan() {
            Self(CANON_NAN)
        } else {
            Self(v.to_bits())
        }
    }
    #[inline]
    fn from_smi(v: i32) -> Self {
        Self::smi(v)
    }
    #[inline]
    fn as_f64(&self, _ctx: &()) -> Option<f64> {
        if self.0 & TAG_TEST != TAG_TEST {
            Some(f64::from_bits(self.0))
        } else if self.tag_word() == TAG_SMI {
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
    fn add(self, rhs: Self, ctx: &mut ()) -> Self {
        let a = self.0;
        let b = rhs.0;
        if a & TOP16 == TAG_SMI && b & TOP16 == TAG_SMI {
            let (x, y) = (a as u32 as i32, b as u32 as i32);
            return match x.checked_add(y) {
                Some(s) => Self::smi(s),
                // i32 + i32 is exact in f64, so the overflow path is lossless.
                None => Self::from_f64(x as f64 + y as f64, ctx),
            };
        }
        let (Some(x), Some(y)) = (self.as_f64(ctx), rhs.as_f64(ctx)) else {
            panic!("NanBox::add on non-number");
        };
        Self::from_f64(x + y, ctx)
    }

    #[inline]
    fn mul(self, rhs: Self, ctx: &mut ()) -> Self {
        let a = self.0;
        let b = rhs.0;
        if a & TOP16 == TAG_SMI && b & TOP16 == TAG_SMI {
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
            panic!("NanBox::mul on non-number");
        };
        Self::from_f64(x * y, ctx)
    }

    #[inline]
    fn lt(self, rhs: Self, ctx: &()) -> Self {
        if self.0 & TOP16 == TAG_SMI && rhs.0 & TOP16 == TAG_SMI {
            let (x, y) = (self.0 as u32 as i32, rhs.0 as u32 as i32);
            return Self::bool_(x < y);
        }
        let (Some(x), Some(y)) = (self.as_f64(ctx), rhs.as_f64(ctx)) else {
            panic!("NanBox::lt on non-number");
        };
        Self::bool_(x < y)
    }

    #[inline]
    fn undefined() -> Self {
        Self(TAG_UNDEFINED)
    }
    #[inline]
    fn null() -> Self {
        Self(TAG_NULL)
    }
    #[inline]
    fn hole() -> Self {
        Self(TAG_HOLE)
    }
    #[inline]
    fn from_bool(b: bool) -> Self {
        Self::bool_(b)
    }
    #[inline]
    fn is_undefined(&self) -> bool {
        self.0 == TAG_UNDEFINED
    }
    #[inline]
    fn is_null(&self) -> bool {
        self.0 == TAG_NULL
    }
    #[inline]
    fn is_hole(&self) -> bool {
        self.0 == TAG_HOLE
    }
    #[inline]
    fn is_number(&self) -> bool {
        self.0 & TAG_TEST != TAG_TEST || self.tag_word() == TAG_SMI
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
    use crate::v2::value::f64_is_smi;

    #[test]
    fn sizes_and_domains() {
        assert_eq!(std::mem::size_of::<NanBox>(), 8);
        // Every non-NaN double, including -0.0 and -Infinity, decodes as a
        // double; no tagged word can be confused with one.
        for bits in [
            0x0000_0000_0000_0000u64, // +0.0
            0x8000_0000_0000_0000,    // -0.0
            0xFFF0_0000_0000_0000,    // -Infinity
            0x7FF0_0000_0000_0000,    // +Infinity
            0xBFF8_0000_0000_0000,    // -1.5
            0x000F_FFFF_FFFF_FFFF,    // tiny subnormal
        ] {
            let v = f64::from_bits(bits);
            assert!(!v.is_nan());
            let boxed = NanBox::from_f64(v, &mut ());
            assert_eq!(boxed.bits(), bits);
            assert_eq!(boxed.as_f64(&()).unwrap().to_bits(), bits);
        }
        for t in [TAG_UNDEFINED, TAG_NULL, TAG_HOLE, TAG_BOOL, TAG_SMI, TAG_OBJECT, TAG_HEAP_REF] {
            assert_eq!(t & TAG_TEST, TAG_TEST, "tag must sit in the NaN space");
        }
    }

    #[test]
    fn nan_canonicalization() {
        for bits in [
            0x7FF8_0000_0000_0001u64, // positive quiet NaN, payload
            0xFFF8_0000_0000_0002,    // negative quiet NaN
            0x7FF0_0000_0000_0003,    // signaling NaN
            0xFFF7_FFFF_FFFF_FFFF,    // negative signaling-ish NaN
        ] {
            let v = f64::from_bits(bits);
            assert!(v.is_nan());
            let boxed = NanBox::from_f64(v, &mut ());
            assert_eq!(boxed.bits(), CANON_NAN, "all NaNs collapse to one value");
            assert!(boxed.as_f64(&()).unwrap().is_nan());
        }
        assert_eq!(NanBox::from_f64(f64::NAN, &mut ()).bits(), CANON_NAN);
    }

    #[test]
    fn smi_boundaries() {
        for i in [i32::MIN, -(1 << 30) - 1, -(1 << 30), 0, 1 << 30, (1 << 30) + 1, i32::MAX] {
            let v = NanBox::smi(i);
            assert_eq!(v.as_smi(), Some(i));
            assert!(v.is_number());
        }
        // Outside the smi range the value must be a double.
        for d in [i32::MIN as f64 - 1.0, i32::MAX as f64 + 1.0, 2f64.powi(53)] {
            assert!(!f64_is_smi(d));
            let v = NanBox::from_f64(d, &mut ());
            assert!(v.as_smi().is_none());
            assert_eq!(v.as_f64(&()).unwrap(), d);
        }
    }

    #[test]
    fn neg_zero_and_arithmetic() {
        let z = NanBox::from_f64(-0.0, &mut ());
        assert_eq!(z.bits(), 0x8000_0000_0000_0000);
        assert!(z.as_f64(&()).unwrap().is_sign_negative());

        let a = NanBox::smi(i32::MAX);
        let s = a.add(NanBox::smi(1), &mut ());
        assert!(s.as_smi().is_none(), "overflow must leave the smi domain");
        assert_eq!(s.as_f64(&()).unwrap(), i32::MAX as f64 + 1.0);

        let m = NanBox::smi(1 << 20).mul(NanBox::smi(1 << 12), &mut ());
        assert_eq!(m.as_f64(&()).unwrap(), 2f64.powi(32));

        // JS signed zero: 0 * -1 is -0, matching the f64 baseline.
        let z = NanBox::smi(0).mul(NanBox::smi(-1), &mut ());
        assert_eq!(z.as_f64(&()).unwrap().to_bits(), 0x8000_0000_0000_0000);
        let z = NanBox::smi(-1).mul(NanBox::smi(0), &mut ());
        assert_eq!(z.as_f64(&()).unwrap().to_bits(), 0x8000_0000_0000_0000);
        let z = NanBox::smi(0).mul(NanBox::smi(1), &mut ());
        assert_eq!(z.as_f64(&()).unwrap().to_bits(), 0);

        assert_eq!(
            NanBox::smi(2).lt(NanBox::smi(3), &()).as_bool(),
            Some(true)
        );
        assert_eq!(
            NanBox::from_f64(2.5, &mut ()).lt(NanBox::smi(2), &()).as_bool(),
            Some(false)
        );
    }

    #[test]
    fn sentinel_kinds_are_distinct() {
        let vals = [
            NanBox::undefined(),
            NanBox::null(),
            NanBox::hole(),
            NanBox::bool_(false),
            NanBox::bool_(true),
            NanBox::smi(0),
            NanBox::object(7, false),
            NanBox::object(7, true),
            NanBox::heap_ref(9),
        ];
        for (i, a) in vals.iter().enumerate() {
            for (j, b) in vals.iter().enumerate() {
                assert_eq!(a == b, i == j, "{a:?} vs {b:?}");
            }
        }
        assert_eq!(NanBox::object(7, false).as_object(), Some((7, false)));
        assert_eq!(NanBox::heap_ref(9).as_heap_ref(), Some(9));
    }
}
