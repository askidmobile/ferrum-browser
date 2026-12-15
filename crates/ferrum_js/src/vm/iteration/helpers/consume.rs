//! Consuming operations close on early exit or an abrupt callback. A failed
//! next() already marks the record done and must not trigger return().
use super::*;

#[derive(Copy, Clone, PartialEq)]
enum Kind {
    Reduce,
    ForEach,
    Every,
    Some,
    Find,
}

fn consume(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], kind: Kind) -> ValueResult {
    let mut it = Record::unopened(object(rt, &this)?);
    let cb = match callable(rt, arg(a, 0)) {
        Ok(cb) => cb,
        Err(e) => return it.finish(rt, Err(e)),
    };
    it.open(rt)?;
    let mut index = 0.;
    let mut acc = JsVal::Undefined;
    if kind == Kind::Reduce {
        acc = if let Some(v) = a.get(1) {
            v.clone()
        } else {
            index = 1.;
            let Some(first) = it.step(rt, true)? else {
                return Err(rt.throw_str(
                    "TypeError: cannot reduce an empty iterator without a starting value",
                ));
            };
            first
        }
    }
    while let Some(v) = it.step(rt, true)? {
        let args = [acc, v.clone(), JsVal::Number(index)];
        let values = if kind == Kind::Reduce {
            &args[..]
        } else {
            &args[1..]
        };
        let result = match rt.call_function(cb, JsVal::Undefined, values) {
            Ok(value) => value,
            Err(e) => return it.finish(rt, Err(e)),
        };
        index += 1.;
        acc = match kind {
            Kind::Reduce => result,
            Kind::Every if !result.to_bool() => return it.finish(rt, Ok(JsVal::Bool(false))),
            Kind::Some if result.to_bool() => return it.finish(rt, Ok(JsVal::Bool(true))),
            Kind::Find if result.to_bool() => return it.finish(rt, Ok(v)),
            _ => JsVal::Undefined,
        };
    }
    Ok(match kind {
        Kind::Every => JsVal::Bool(true),
        Kind::Some => JsVal::Bool(false),
        _ => acc,
    })
}
fn to_array(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let mut it = Record::unopened(object(rt, &this)?);
    it.open(rt)?;
    let values = it.rest(rt)?;
    Ok(JsVal::Object(rt.alloc_array(values)))
}
fn includes(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ValueResult {
    let mut it = Record::unopened(object(rt, &this)?);
    let search = arg(a, 0);
    let mut remaining = match arg(a, 1) {
        JsVal::Undefined => 0.,
        JsVal::Number(n) if n.is_infinite() || n.fract() == 0. => *n,
        _ => {
            let e = rt.throw_str("TypeError: expected integral skip count");
            return it.finish(rt, Err(e));
        }
    };
    if remaining < 0. || remaining.is_finite() && remaining > 9_007_199_254_740_991. {
        let e = rt.throw_str("RangeError: invalid skip count");
        return it.finish(rt, Err(e));
    }
    it.open(rt)?;
    while let Some(v) = it.step(rt, true)? {
        if remaining > 0. {
            remaining -= 1.;
            continue;
        }
        if v.strict_eq(search)
            || matches!((&v,search),(JsVal::Number(x),JsVal::Number(y)) if x.is_nan()&&y.is_nan())
        {
            return it.finish(rt, Ok(JsVal::Bool(true)));
        }
    }
    Ok(JsVal::Bool(false))
}
fn join(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ValueResult {
    let mut it = Record::unopened(object(rt, &this)?);
    let sep = match arg(a, 0) {
        JsVal::Undefined => JsString::from(","),
        arg => match rt.checked_text(arg) {
            Ok(s) => s,
            Err(e) => return it.finish(rt, Err(e)),
        },
    };
    it.open(rt)?;
    let mut out = JsString::from("");
    let mut first = true;
    while let Some(v) = it.step(rt, true)? {
        let item = if v.is_nullish() {
            JsString::from("")
        } else {
            match rt.checked_text(&v) {
                Ok(s) => s,
                Err(e) => return it.finish(rt, Err(e)),
            }
        };
        if out.len() + if first { 0 } else { sep.len() } + item.len() > MAX_CONCAT {
            let e = rt.throw_str("RangeError: invalid string length");
            return it.finish(rt, Err(e));
        }
        if !first {
            out.append_js(&sep)
        }
        out.append_js(&item);
        first = false
    }
    Ok(JsVal::Str(out))
}

pub(super) fn install(rt: &mut JsRuntime, p: ObjId) {
    macro_rules! op {
        ($name:literal,$op:ident) => {
            rt.set_native_method(p, $name, |rt, t, a| consume(rt, t, a, Kind::$op))
        };
    }
    op!("every", Every);
    op!("some", Some);
    op!("forEach", ForEach);
    op!("find", Find);
    op!("reduce", Reduce);
    rt.set_native_method(p, "includes", includes);
    rt.set_native_method(p, "join", join);
    rt.set_native_method(p, "toArray", to_array);
}
