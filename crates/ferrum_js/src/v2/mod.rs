//! Compact 8-byte tagged value core for the v2 engine (plan §2.1, stage 1
//! item 1). Two encodings sit behind one trait and are selected by
//! measurement:
//!
//! - [`NanBox`] — NaN-boxing: doubles are raw f64 bits, every other kind
//!   lives in the quiet-NaN space (WebKit/LuaJIT style);
//! - [`TagPayload`] — 16-bit tag + 48-bit payload; non-smi doubles are
//!   boxed into a pool, the classic HeapNumber design.
//!
//! `JsVal` (24 B) implements the same trait and serves as the baseline in
//! the benchmark. The engine itself runs with v2 disabled by default
//! (`FERRUM_V2=on` opts in): the register bytecode of plan §2.3 lives in
//! [`bytecode`] (format), [`compiler`] (AST → bytecode) and [`exec`] (the
//! portable interpreter behind the call-site hook), while [`bench_interp`]
//! keeps the stage-1 measurement harness (`examples/v2val_bench.rs`).
//! `V2Val` values cross to `JsVal` only through the boundary conversions
//! [`js_to_v2`]/[`v2_to_js`].

pub mod bench_interp;
pub mod bytecode;
pub mod compiler;
pub mod exec;
pub mod heap;
pub mod nan;
pub mod tag;
pub mod value;

pub use bench_interp::{run, InterpState, Program};
pub use bytecode::{Inst, Reject, V2Function};
pub use heap::HeapTable;
pub use nan::NanBox;
pub use tag::{DoublePool, TagPayload};
pub use value::{js_to_v2, v2_to_js, V2Value};

#[cfg(test)]
mod diff_tests;

/// The encoding selected for the v2 engine core by the stage-1 measurement
/// (numbers and rationale in `docs/JS_ENGINE_V2_PLAN.md` §2.1).
pub type V2Val = NanBox;

#[cfg(test)]
mod tests {
    use crate::value::JsVal;
    use crate::v2::heap::HeapTable;
    use crate::v2::value::{js_to_v2, v2_to_js, V2Value};
    use crate::v2::{NanBox, TagPayload};
    use std::rc::Rc;

    fn round_trip_samples() -> Vec<JsVal> {
        vec![
            JsVal::Undefined,
            JsVal::Null,
            JsVal::Bool(true),
            JsVal::Bool(false),
            JsVal::Number(0.0),
            JsVal::Number(-0.0),
            JsVal::Number(f64::NAN),
            JsVal::Number(f64::INFINITY),
            JsVal::Number(f64::MIN),
            JsVal::Number(123.456),
            JsVal::Number(2f64.powi(53)),
            JsVal::str("short"),
            JsVal::str("a long string payload beyond inline storage"),
            JsVal::symbol("desc"),
            JsVal::BigInt(crate::value::BigInt::signed(-9007199254740993)),
            JsVal::Object(crate::value::ObjId::new(42)),
            JsVal::Object(crate::value::ObjId::allocated(7, true)),
        ]
    }

    /// Every kind survives both directions for both encodings; NaN/-0 keep
    /// their observable value.
    fn check_round_trip<V: V2Value>() {
        let mut heap = HeapTable::new();
        let mut ctx = V::Ctx::default();
        for v in round_trip_samples() {
            let compact = js_to_v2::<V>(&v, &mut heap, &mut ctx);
            let back = v2_to_js::<V>(compact, &heap, &ctx);
            match (&v, &back) {
                (JsVal::Undefined, JsVal::Undefined) | (JsVal::Null, JsVal::Null) => {}
                (JsVal::Bool(x), JsVal::Bool(y)) => assert_eq!(x, y),
                (JsVal::Number(a), JsVal::Number(b)) => {
                    if a.is_nan() && b.is_nan() {
                        continue;
                    }
                    assert_eq!(a.to_bits(), b.to_bits(), "number round trip {a}");
                }
                (JsVal::Object(x), JsVal::Object(y)) => assert_eq!(
                    (x.0, x.is_html_dda()),
                    (y.0, y.is_html_dda()),
                    "object round trip"
                ),
                (JsVal::Str(x), JsVal::Str(y)) => assert_eq!(&**x, &**y),
                (JsVal::Symbol(x), JsVal::Symbol(y)) => assert_eq!(&**x, &**y),
                (JsVal::BigInt(x), JsVal::BigInt(y)) => assert!(x == y),
                _ => panic!("kind changed: {v:?} -> {back:?}"),
            }
        }
    }

    #[test]
    fn round_trip_nan_box() {
        check_round_trip::<NanBox>();
    }

    #[test]
    fn round_trip_tag_payload() {
        check_round_trip::<TagPayload>();
    }

    #[test]
    fn round_trip_js_val_identity() {
        // Kinds without descriptors survive the generic boundary on JsVal
        // too (strings/symbols/bigints have no JsVal descriptor form).
        let mut heap = HeapTable::new();
        let mut ctx = <JsVal as V2Value>::Ctx::default();
        for v in [
            JsVal::Undefined,
            JsVal::Null,
            JsVal::Bool(false),
            JsVal::Number(-0.0),
            JsVal::Number(f64::NAN),
            JsVal::Number(123.456),
            JsVal::Object(crate::value::ObjId::new(42)),
        ] {
            let compact = js_to_v2::<JsVal>(&v, &mut heap, &mut ctx);
            let back = v2_to_js::<JsVal>(compact, &heap, &ctx);
            match (&v, &back) {
                (JsVal::Number(a), JsVal::Number(b)) => {
                    if !(a.is_nan() && b.is_nan()) {
                        assert_eq!(a.to_bits(), b.to_bits());
                    }
                }
                (JsVal::Object(x), JsVal::Object(y)) => {
                    assert_eq!((x.0, x.is_html_dda()), (y.0, y.is_html_dda()));
                }
                (JsVal::Undefined, JsVal::Undefined)
                | (JsVal::Null, JsVal::Null)
                | (JsVal::Bool(_), JsVal::Bool(_)) => {}
                _ => panic!("kind changed: {v:?} -> {back:?}"),
            }
        }
    }

    #[test]
    fn undefined_null_hole_distinct() {
        type V = NanBox;
        let u = V::undefined();
        let n = V::null();
        let h = V::hole();
        assert!(u.is_undefined() && !u.is_null() && !u.is_hole());
        assert!(n.is_null() && !n.is_undefined() && !n.is_hole());
        assert!(h.is_hole() && !h.is_undefined() && !h.is_null());
        assert_ne!(u, n);
        assert_ne!(u, h);
        assert_ne!(n, h);
        type T = TagPayload;
        let (u, n, h) = (T::undefined(), T::null(), T::hole());
        assert!(u.is_undefined() && n.is_null() && h.is_hole());
        assert_ne!(u, n);
        assert_ne!(u, h);
        assert_ne!(n, h);
    }

    #[test]
    fn string_equality_is_descriptor_compare() {
        // Equal-content strings share a descriptor: strict equality never
        // unpacks, at the cost of interning on creation.
        let mut heap = HeapTable::new();
        let mut ctx = <NanBox as V2Value>::Ctx::default();
        let a = js_to_v2::<NanBox>(&JsVal::str("a fairly long shared string"), &mut heap, &mut ctx);
        let b = js_to_v2::<NanBox>(&JsVal::str("a fairly long shared string"), &mut heap, &mut ctx);
        let c = js_to_v2::<NanBox>(&JsVal::str("a fairly long shared strinG"), &mut heap, &mut ctx);
        assert_eq!(a, b, "interned strings compare by descriptor");
        assert_ne!(a, c);
        assert!(heap.strict_eq(a.as_heap_ref().unwrap(), b.as_heap_ref().unwrap()));
    }

    #[test]
    fn symbol_identity_through_table() {
        let mut heap = HeapTable::new();
        let mut ctx = <NanBox as V2Value>::Ctx::default();
        let s1: Rc<str> = Rc::from("same description");
        let s2: Rc<str> = Rc::from("same description");
        let a = js_to_v2::<NanBox>(&JsVal::Symbol(s1.clone()), &mut heap, &mut ctx);
        let a_again = js_to_v2::<NanBox>(&JsVal::Symbol(s1), &mut heap, &mut ctx);
        let b = js_to_v2::<NanBox>(&JsVal::Symbol(s2), &mut heap, &mut ctx);
        assert_eq!(a, a_again);
        assert_ne!(a, b);
    }

    #[test]
    fn heap_refs_survive_gc() {
        // Descriptors referenced by live V2Val words must survive a sweep:
        // mark the reachable one, let the garbage go.
        let mut heap = HeapTable::new();
        let mut ctx = <NanBox as V2Value>::Ctx::default();
        let live_str = js_to_v2::<NanBox>(&JsVal::str("reachable string"), &mut heap, &mut ctx);
        let dead_str = js_to_v2::<NanBox>(&JsVal::str("garbage string"), &mut heap, &mut ctx);
        heap.mark(live_str.as_heap_ref().unwrap());
        let freed = heap.sweep();
        assert_eq!(freed, 1);
        assert_ne!(live_str.as_heap_ref(), dead_str.as_heap_ref());

        // The live descriptor still decodes to its content after the sweep.
        let back = v2_to_js::<NanBox>(live_str, &heap, &ctx);
        match back {
            JsVal::Str(s) => assert_eq!(&*s, "reachable string"),
            other => panic!("expected string, got {other:?}"),
        }
    }
}
