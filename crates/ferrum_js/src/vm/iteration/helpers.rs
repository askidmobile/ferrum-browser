//! ECMAScript Iterator, §27.1.3. Iterator records cache next but read return
//! when closing. Helpers suspend between calls, preserving inner iterators.
use super::*;
mod consume;
mod lazy;
mod zip;
use lazy::Helper;
#[derive(Clone)]
pub struct IteratorState(State);
#[derive(Clone)]
enum State {
    Wrapper(Record),
    Suspended(Helper),
    Running,
    Completed,
}
const ITERATOR: &str = "%Iterator%";
const PROTO: &str = "%Iterator.prototype%";
const WRAP: &str = "%WrapForValidIteratorPrototype%";
const HELPER: &str = "%IteratorHelperPrototype%";

impl IteratorState {
    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        match &self.0 {
            State::Wrapper(record) => record.trace(&mut mark),
            State::Suspended(h) => h.trace(&mut mark),
            _ => {}
        }
    }
}

fn trace_value(value: &JsVal, mark: &mut impl FnMut(ObjId)) {
    if let JsVal::Object(id) = value {
        mark(*id)
    }
}
fn object(rt: &mut JsRuntime, v: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: iterator object required"))
}
fn callable(rt: &mut JsRuntime, v: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v
        && rt.is_callable(*id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: iterator method must be callable"))
}
fn arg(a: &[JsVal], index: usize) -> &JsVal {
    a.get(index).unwrap_or(&JsVal::Undefined)
}
impl Record {
    pub(in crate::vm) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        match &self.state {
            super::RecordState::Object { iter, next } => {
                mark(*iter);
                trace_value(next, mark);
            }
            super::RecordState::FastArray { source, .. } => {
                mark(*source);
            }
        }
    }
    fn unopened(iter: ObjId) -> Self {
        Self::from_object(iter, JsVal::Undefined)
    }
    fn open(&mut self, rt: &mut JsRuntime) -> Result<(), JsVal> {
        let (iter, _) = self.object_parts();
        let next = rt.get_prop(&JsVal::Object(iter), "next")?;
        self.state = super::RecordState::Object { iter, next };
        Ok(())
    }
    fn flattenable(rt: &mut JsRuntime, v: &JsVal, strings: bool) -> Result<Self, JsVal> {
        if !(matches!(v, JsVal::Object(_)) || strings && matches!(v, JsVal::Str(_))) {
            return Err(rt.throw_str("TypeError: expected iterator or iterable"));
        }
        let method = rt.get_prop(v, "@@iterator")?;
        if method.is_nullish() {
            let mut direct = Self::unopened(object(rt, v)?);
            direct.open(rt)?;
            Ok(direct)
        } else {
            Self::using(rt, v, method)
        }
    }
}

fn result(rt: &mut JsRuntime, item: Option<JsVal>) -> JsVal {
    let obj = rt.alloc_plain_obj();
    let done = item.is_none();
    rt.set_prop_raw(obj, "value", item.unwrap_or(JsVal::Undefined));
    rt.set_prop_raw(obj, "done", JsVal::Bool(done));
    JsVal::Object(obj)
}
fn make(rt: &mut JsRuntime, proto: &'static str, state: State) -> JsVal {
    JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[proto]),
        ObjectKind::Iterator(Box::new(IteratorState(state))),
    ))
}
fn suspend(rt: &mut JsRuntime, h: Helper) -> ValueResult {
    Ok(make(rt, HELPER, State::Suspended(h)))
}
fn constructor(rt: &mut JsRuntime, target: JsVal, _: &[JsVal]) -> ValueResult {
    if target.strict_eq(&JsVal::Object(rt.dom_interfaces[ITERATOR])) {
        return Err(rt.throw_str("TypeError: Iterator is an abstract class"));
    }
    let proto = match rt.get_prop(&target, "prototype")? {
        JsVal::Object(p) => p,
        _ => rt.dom_interfaces[PROTO],
    };
    Ok(JsVal::Object(
        rt.alloc_obj(Some(proto), ObjectKind::Ordinary),
    ))
}
fn from(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ValueResult {
    let mut record = Record::flattenable(rt, arg(args, 0), true)?;
    let (iter, _) = record.materialize(rt);
    let v = JsVal::Object(iter);
    if rt.has_instance(rt.dom_interfaces[ITERATOR], &v)? {
        return Ok(v);
    }
    Ok(make(rt, WRAP, State::Wrapper(record)))
}
fn forward(rt: &mut JsRuntime, this: JsVal, close: bool) -> ValueResult {
    let id = object(rt, &this)?;
    let ObjectKind::Iterator(info) = &rt.heap[id.0].kind else {
        return Err(rt.throw_str("TypeError: iterator wrapper required"));
    };
    let State::Wrapper(record) = &info.0 else {
        return Err(rt.throw_str("TypeError: iterator wrapper required"));
    };
    let (iter, next) = record.object_parts();
    let it = JsVal::Object(iter);
    let method = if close {
        let value = rt.get_prop(&it, "return")?;
        if value.is_nullish() {
            return Ok(result(rt, None));
        }
        value
    } else {
        next.clone()
    };
    let cb = callable(rt, &method)?;
    rt.call_function(cb, it, &[])
}
fn resume(rt: &mut JsRuntime, this: JsVal, close: bool) -> ValueResult {
    let id = object(rt, &this)?;
    let ObjectKind::Iterator(state) = &mut rt.heap[id.0].kind else {
        return Err(rt.throw_str("TypeError: iterator helper required"));
    };
    match &state.0 {
        State::Wrapper(_) => return Err(rt.throw_str("TypeError: iterator helper required")),
        State::Running => {
            return Err(rt.throw_str("TypeError: iterator helper is already executing"));
        }
        State::Completed => return Ok(result(rt, None)),
        State::Suspended(_) => {}
    }
    let State::Suspended(mut helper) = std::mem::replace(&mut state.0, State::Running) else {
        unreachable!()
    };
    // On return before the first yield, the helper is already completed
    // during calls to the underlying return methods.
    if close && !helper.started {
        state.0 = State::Completed;
        helper.finish(rt, Ok(()))?;
        return Ok(result(rt, None));
    }
    let next = if close { Ok(None) } else { helper.advance(rt) };
    let (new_state, outcome) = if let Ok(Some(value)) = next {
        (State::Suspended(helper), Ok(Some(value)))
    } else {
        (State::Completed, helper.finish(rt, next))
    };
    let ObjectKind::Iterator(state) = &mut rt.heap[id.0].kind else {
        unreachable!()
    };
    state.0 = new_state;
    Ok(result(rt, outcome?))
}
fn dispose(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let value = rt.get_prop(&this, "return")?;
    if !value.is_nullish() {
        let method = callable(rt, &value)?;
        rt.call_function(method, this, &[])?;
    }
    Ok(JsVal::Undefined)
}
fn set_inherited(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], key: &str) -> ValueResult {
    let id = object(rt, &this)?;
    rt.set_own_or_create(id, rt.dom_interfaces[PROTO], key, arg(a, 0).clone())
}
fn accessor(rt: &mut JsRuntime, p: ObjId, key: &str, name: &'static str, set: NativeFn) {
    let f = rt.alloc_native_fn(name, set);
    rt.heap[f.0].constructible = false;
    rt.heap[f.0].native_length = 1;
    rt.heap[p.0].accessor(key, f, false, false);
}
fn method(rt: &mut JsRuntime, p: ObjId, key: &'static str, name: &'static str, func: NativeFn) {
    let f = rt.alloc_native_fn(name, func);
    rt.heap[f.0].constructible = false;
    rt.set_hidden(p, key, JsVal::Object(f));
}
pub(in crate::vm) fn install(rt: &mut JsRuntime) {
    let ctor = rt.alloc_native_fn("Iterator", constructor);
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(ITERATOR, ctor);
    rt.dom_interfaces.insert(PROTO, proto);
    rt.set_global("Iterator", JsVal::Object(ctor));
    rt.set_hidden(ctor, "prototype", JsVal::Object(proto));
    rt.native_getter(proto, "constructor", "get constructor", |rt, _, _| {
        Ok(JsVal::Object(rt.dom_interfaces[ITERATOR]))
    });
    accessor(rt, proto, "constructor", "set constructor", |rt, t, a| {
        set_inherited(rt, t, a, "constructor")
    });
    rt.native_getter(
        proto,
        "@@toStringTag",
        "get [Symbol.toStringTag]",
        |_, _, _| Ok(JsVal::str("Iterator")),
    );
    accessor(
        rt,
        proto,
        "@@toStringTag",
        "set [Symbol.toStringTag]",
        |rt, t, a| set_inherited(rt, t, a, "@@toStringTag"),
    );
    method(rt, proto, "@@iterator", "[Symbol.iterator]", |_, t, _| {
        Ok(t)
    });
    method(rt, proto, "@@dispose", "[Symbol.dispose]", dispose);
    let wrap = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert(WRAP, wrap);
    rt.set_native_method(wrap, "next", |rt, t, _| forward(rt, t, false));
    rt.set_native_method(wrap, "return", |rt, t, _| forward(rt, t, true));
    let helper = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.dom_interfaces.insert(HELPER, helper);
    rt.set_native_method(helper, "next", |rt, t, _| resume(rt, t, false));
    rt.set_native_method(helper, "return", |rt, t, _| resume(rt, t, true));
    rt.set_hidden(helper, "@@toStringTag", JsVal::str("Iterator Helper"));
    rt.heap[helper.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;

    rt.set_native_method(ctor, "from", from);
    rt.set_native_method(ctor, "concat", lazy::concat);
    rt.set_native_method(ctor, "zip", |rt, _, a| zip::build(rt, a, false));
    rt.set_native_method(ctor, "zipKeyed", |rt, _, a| zip::build(rt, a, true));
    lazy::install(rt, proto);
    consume::install(rt, proto);
}
