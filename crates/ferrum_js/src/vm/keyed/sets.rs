//! Set operations accept an arbitrary set-like object. The receiver uses
//! its internal data, the argument's size, has and keys are observable.
use super::*;
use iteration::Record;

#[derive(Clone, Copy, PartialEq)]
enum Method {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
    Disjoint,
    Subset,
    Superset,
}
use Method::*;

struct Other {
    object: JsVal,
    size: f64,
    has: ObjId,
    keys: ObjId,
}

impl Other {
    fn read(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Self, JsVal> {
        let Some(object @ JsVal::Object(_)) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a set-like object"));
        };
        let raw = rt.get_prop(object, "size")?;
        let size = rt.number_checked(&raw)?.trunc();
        if size.is_nan() {
            return Err(rt.throw_str("TypeError: invalid size"));
        }
        if size < 0. {
            return Err(rt.throw_str("RangeError: size cannot be negative"));
        }
        let method = rt.get_prop(object, "has")?;
        let has = function(rt, method)?;
        let method = rt.get_prop(object, "keys")?;
        let keys = function(rt, method)?;
        Ok(Self {
            object: object.clone(),
            size,
            has,
            keys,
        })
    }
}
fn table(rt: &JsRuntime, id: ObjId) -> &Table {
    let ObjectKind::Set(entries) = &rt.heap[id.0].kind else {
        unreachable!()
    };
    entries
}
fn add(result: &mut Table, key: JsVal) {
    let value = canonical(key);
    result.insert(value.clone(), value);
}
fn apply(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], method: Method) -> ResultValue {
    let id = Kind::Set.receiver(rt, &this)?;
    let other = Other::read(rt, args)?;
    let size = table(rt, id).len() as f64;
    if method == Subset && size > other.size || method == Superset && size < other.size {
        return Ok(JsVal::Bool(false));
    }
    // Difference iterates a fixed snapshot. Intersection, isDisjointFrom
    // and isSubsetOf must see additions made during a call to has().
    let mut result = if method == Difference {
        table(rt, id).clone()
    } else {
        Table::default()
    };
    if method == Subset
        || size <= other.size && matches!(method, Intersection | Difference | Disjoint)
    {
        let mut cursor = 0;
        loop {
            let source = if method == Difference {
                &result
            } else {
                table(rt, id)
            };
            let Some((next, key, _)) = source.advance(cursor) else {
                break;
            };
            cursor = next;
            rt.check_budget()?;
            let present = rt
                .call_function(other.has, other.object.clone(), std::slice::from_ref(&key))?
                .to_bool();
            match method {
                Difference if present => {
                    result.remove(key);
                }
                Intersection if present => add(&mut result, key),
                Disjoint if present => return Ok(JsVal::Bool(false)),
                Subset if !present => return Ok(JsVal::Bool(false)),
                _ => {}
            }
        }
    } else {
        let mut iter = Record::using(rt, &other.object, JsVal::Object(other.keys))?;
        // For union and symmetricDifference the keys() call, including
        // retrieval of next, precedes the snapshot.
        if matches!(method, Union | SymmetricDifference) {
            result = table(rt, id).clone();
        }
        while let Some(key) = iter.step(rt, true)? {
            match method {
                Union => add(&mut result, key),
                Difference => {
                    result.remove(key);
                }
                _ => {
                    let present = table(rt, id).entries.contains_key(&Key(key.clone()));
                    match method {
                        Intersection if present => add(&mut result, key),
                        SymmetricDifference if present => {
                            result.remove(key);
                        }
                        SymmetricDifference => add(&mut result, key),
                        Disjoint if present => return iter.finish(rt, Ok(JsVal::Bool(false))),
                        Superset if !present => return iter.finish(rt, Ok(JsVal::Bool(false))),
                        _ => {}
                    }
                }
            }
        }
    }
    if matches!(method, Disjoint | Superset | Subset) {
        return Ok(JsVal::Bool(true));
    }
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.set_proto),
        ObjectKind::Set(Box::new(result)),
    )))
}
pub(super) fn install(rt: &mut JsRuntime, proto: ObjId) {
    macro_rules! method {
        ($key:literal,$op:expr) => {
            rt.set_native_method(proto, $key, |rt, t, args| apply(rt, t, args, $op))
        };
    }
    method!("union", Union);
    method!("intersection", Intersection);
    method!("difference", Difference);
    method!("symmetricDifference", SymmetricDifference);
    method!("isSubsetOf", Subset);
    method!("isSupersetOf", Superset);
    method!("isDisjointFrom", Disjoint);
}
