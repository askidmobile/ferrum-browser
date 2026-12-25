//! Pull one iterator value at a time. A user-defined resolve or then
//! can re-enter synchronously before the next value even exists.
use super::*;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    All,
    Settled,
    Any,
    Race,
}
struct Collection {
    state: ObjId,
    values: ObjId,
    deliver: ObjId,
}

fn adjust(rt: &mut JsRuntime, state: ObjId, delta: f64) -> f64 {
    let n = slot(rt, state, "count").to_number() + delta;
    rt.set_prop_raw(state, "count", JsVal::Number(n));
    n
}
fn complete(rt: &mut JsRuntime, state: ObjId) -> ResultVal {
    if adjust(rt, state, -1.) != 0. {
        return Ok(JsVal::Undefined);
    }
    let JsVal::Object(callback) = slot(rt, state, "finish") else {
        unreachable!()
    };
    let JsVal::Object(values) = slot(rt, state, "values") else {
        unreachable!()
    };
    let result = if slot(rt, state, "any").to_bool() {
        crate::errors::aggregate(rt, values)
    } else {
        JsVal::Object(values)
    };
    rt.call_function(callback, JsVal::Undefined, &[result])
}

fn deliver(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let JsVal::Object(cell) = this else {
        unreachable!()
    };
    let Some(owner) = rt.heap[cell.0].props.remove("state") else {
        return Ok(JsVal::Undefined);
    };
    let JsVal::Object(state) = owner.value else {
        unreachable!()
    };
    let JsVal::Object(values) = slot(rt, state, "values") else {
        unreachable!()
    };
    let mut value = arg(args, 2);
    if slot(rt, state, "settled").to_bool() {
        let rejected = args[1].to_bool();
        let entry = rt.alloc_plain_obj();
        rt.set_prop_raw(
            entry,
            "status",
            JsVal::str(if rejected { "rejected" } else { "fulfilled" }),
        );
        rt.set_prop_raw(entry, if rejected { "reason" } else { "value" }, value);
        value = JsVal::Object(entry);
    }
    match &args[0] {
        JsVal::Number(n) => {
            let ObjectKind::Array(items) = &mut rt.heap[values.0].kind else {
                unreachable!()
            };
            items.set_value(*n as usize, value);
        }
        JsVal::Str(key) => rt.set_prop_raw(values, key, value),
        _ => unreachable!(),
    }
    complete(rt, state)
}

impl Collection {
    fn new(rt: &mut JsRuntime, mode: Mode, keyed: bool, cap: Capability) -> Self {
        let state = rt.alloc_obj(None, ObjectKind::Ordinary);
        let values = if keyed {
            rt.alloc_obj(None, ObjectKind::Ordinary)
        } else {
            rt.alloc_array(Vec::new())
        };
        rt.set_prop_raw(state, "values", JsVal::Object(values));
        // Reserve one count until iteration completes. No element can
        // complete the whole operation while more values are being read.
        rt.set_prop_raw(state, "count", JsVal::Number(1.));
        rt.set_prop_raw(state, "settled", JsVal::Bool(mode == Mode::Settled));
        rt.set_prop_raw(state, "any", JsVal::Bool(mode == Mode::Any));
        let finish = if mode == Mode::Any {
            cap.reject
        } else {
            cap.resolve
        };
        rt.set_prop_raw(state, "finish", JsVal::Object(finish));
        Self {
            state,
            values,
            deliver: internal(rt, deliver),
        }
    }
    fn receive(
        &self,
        rt: &mut JsRuntime,
        mode: Mode,
        key: JsVal,
        cap: Capability,
        promise: JsVal,
    ) -> Result<(), JsVal> {
        match &key {
            JsVal::Number(_) => {
                let ObjectKind::Array(items) = &mut rt.heap[self.values.0].kind else {
                    unreachable!()
                };
                items.push_value(JsVal::Undefined);
            }
            JsVal::Str(key) => rt.set_prop_raw(self.values, key, JsVal::Undefined),
            _ => unreachable!(),
        }
        let cell = rt.alloc_obj(None, ObjectKind::Ordinary);
        rt.set_prop_raw(cell, "state", JsVal::Object(self.state));
        let mut cb = |reject| {
            closure(
                rt,
                self.deliver,
                cell,
                vec![key.clone(), JsVal::Bool(reject)],
                1,
            )
        };
        let ok = if mode == Mode::Any {
            cap.resolve
        } else {
            cb(false)
        };
        let err = if mode == Mode::All {
            cap.reject
        } else {
            cb(true)
        };
        adjust(rt, self.state, 1.);
        invoke_then(rt, promise, JsVal::Object(ok), JsVal::Object(err))?;
        Ok(())
    }
}

fn combine(rt: &mut JsRuntime, ctor: JsVal, args: &[JsVal], mode: Mode, keyed: bool) -> ResultVal {
    let cap = Capability::new(rt, &ctor)?;
    let input = arg(args, 0);
    let mut perform = || {
        let resolve = rt.get_prop(&ctor, "resolve")?;
        let resolve = function(rt, &resolve)?;
        let collection = (mode != Mode::Race).then(|| Collection::new(rt, mode, keyed, cap));
        let item = |rt: &mut JsRuntime, value: JsVal, key: JsVal| {
            let promise = rt.call_function(resolve, ctor.clone(), &[value])?;
            if let Some(ref c) = collection {
                c.receive(rt, mode, key, cap, promise)
            } else {
                invoke_then(
                    rt,
                    promise,
                    JsVal::Object(cap.resolve),
                    JsVal::Object(cap.reject),
                )?;
                Ok(())
            }
        };
        if keyed {
            let JsVal::Object(obj) = input else {
                return Err(rt.throw_str("TypeError: expected a promise dictionary"));
            };
            // Get the initial own keys once but recheck the descriptor
            // after each getter. The result includes enumerable symbols.
            for key in rt.checked_keys(&input, false, true)? {
                rt.check_budget()?;
                if rt.checked_slot(obj, &key)?.is_some_and(|d| d.enumerable) {
                    let value = rt.get_prop(&input, &key)?;
                    item(rt, value, JsVal::str(key))?;
                }
            }
        } else {
            iteration::each(rt, &input, |rt, v, i| item(rt, v, JsVal::Number(i as f64)))?;
        }
        if let Some(c) = collection {
            complete(rt, c.state)?;
        }
        Ok(())
    };
    match perform() {
        Ok(()) => Ok(JsVal::Object(cap.promise)),
        Err(e) => cap.finish(rt, Err(e)),
    }
}

pub(super) fn install(rt: &mut JsRuntime, ctor: ObjId) {
    rt.set_native_method(ctor, "all", |rt, t, a| combine(rt, t, a, Mode::All, false));
    rt.set_native_method(ctor, "allSettled", |rt, t, a| {
        combine(rt, t, a, Mode::Settled, false)
    });
    rt.set_native_method(ctor, "any", |rt, t, a| combine(rt, t, a, Mode::Any, false));
    rt.set_native_method(ctor, "race", |rt, t, a| {
        combine(rt, t, a, Mode::Race, false)
    });
    rt.set_native_method(ctor, "allKeyed", |rt, t, a| {
        combine(rt, t, a, Mode::All, true)
    });
    rt.set_native_method(ctor, "allSettledKeyed", |rt, t, a| {
        combine(rt, t, a, Mode::Settled, true)
    });
}
