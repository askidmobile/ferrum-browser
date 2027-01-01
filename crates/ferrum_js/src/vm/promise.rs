//! Promise capabilities, resolution jobs and species constructors.
//! Captured JavaScript values always live in traced heap slots or jobs.
use super::*;
mod combine;
type ResultVal = Result<JsVal, JsVal>;

fn arg(args: &[JsVal], index: usize) -> JsVal {
    args.get(index).cloned().unwrap_or(JsVal::Undefined)
}
fn callable(rt: &JsRuntime, value: &JsVal) -> Option<ObjId> {
    match *value {
        JsVal::Object(id) if rt.is_callable(id) => Some(id),
        _ => None,
    }
}
fn function(rt: &mut JsRuntime, value: &JsVal) -> Result<ObjId, JsVal> {
    callable(rt, value).ok_or_else(|| rt.throw_str("TypeError: expected a function"))
}
fn slot(rt: &JsRuntime, id: ObjId, key: &str) -> JsVal {
    rt.heap[id.0]
        .props
        .get(key)
        .map(|s| s.value.clone())
        .unwrap_or(JsVal::Undefined)
}
fn internal(rt: &mut JsRuntime, f: NativeFn) -> ObjId {
    let id = rt.alloc_native_fn("", f);
    rt.heap[id.0].constructible = false;
    id
}
pub(super) fn closure(rt: &mut JsRuntime, target: ObjId, cell: ObjId, args: Vec<JsVal>, length: u8) -> ObjId {
    let id = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(target, JsVal::Object(cell), args)),
    );
    rt.heap[id.0].native_length = length;
    rt.name_function(id, "", MethodKind::Method);
    id
}
fn invoke_then(rt: &mut JsRuntime, value: JsVal, ok: JsVal, err: JsVal) -> ResultVal {
    let method = rt.get_prop(&value, "then")?;
    let f = function(rt, &method)?;
    rt.call_function(f, value, &[ok, err])
}
fn resolver(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    if let JsVal::Object(cell) = this
        && let Some(entry) = rt.heap[cell.0].props.remove("promise")
        && let JsVal::Object(p) = entry.value
    {
        // The latch closes before reading then, which can itself re-enter.
        rt.settle_promise(p, arg(args, 1), args[0].to_bool());
    }
    Ok(JsVal::Undefined)
}
#[derive(Clone, Copy)]
struct Capability {
    promise: ObjId,
    resolve: ObjId,
    reject: ObjId,
}
impl Capability {
    fn for_promise(rt: &mut JsRuntime, promise: ObjId) -> Self {
        let cell = rt.alloc_obj(None, ObjectKind::Ordinary);
        rt.set_prop_raw(cell, "promise", JsVal::Object(promise));
        let target = internal(rt, resolver);
        let resolve = closure(rt, target, cell, vec![JsVal::Bool(false)], 1);
        let reject = closure(rt, target, cell, vec![JsVal::Bool(true)], 1);
        Self {
            promise,
            resolve,
            reject,
        }
    }
    fn new(rt: &mut JsRuntime, constructor: &JsVal) -> Result<Self, JsVal> {
        let JsVal::Object(ctor) = *constructor else {
            return Err(rt.throw_str("TypeError: expected a Promise constructor"));
        };
        if ctor == rt.promise_ctor {
            let promise = rt.create_promise(PromiseState::Pending);
            return Ok(Self::for_promise(rt, promise));
        }
        if !rt.is_constructor(ctor) {
            return Err(rt.throw_str("TypeError: invalid Promise constructor"));
        }
        let cell = rt.alloc_obj(None, ObjectKind::Ordinary);
        let target = internal(rt, |rt, this, args| {
            let JsVal::Object(cell) = this else {
                unreachable!()
            };
            if !matches!(slot(rt, cell, "resolve"), JsVal::Undefined)
                || !matches!(slot(rt, cell, "reject"), JsVal::Undefined)
            {
                return Err(rt.throw_str("TypeError: promise executor invoked twice"));
            }
            rt.set_prop_raw(cell, "resolve", arg(args, 0));
            rt.set_prop_raw(cell, "reject", arg(args, 1));
            Ok(JsVal::Undefined)
        });
        let executor = closure(rt, target, cell, vec![], 2);
        let JsVal::Object(promise) = rt.construct_object(ctor, &[JsVal::Object(executor)])? else {
            return Err(rt.throw_str("TypeError: constructor did not return an object"));
        };
        let resolve = function(rt, &slot(rt, cell, "resolve"))?;
        let reject = function(rt, &slot(rt, cell, "reject"))?;
        Ok(Self {
            promise,
            resolve,
            reject,
        })
    }
    fn finish(self, rt: &mut JsRuntime, value: ResultVal) -> ResultVal {
        let (callback, arg) = match value {
            Ok(v) => (self.resolve, v),
            Err(e) => (self.reject, e),
        };
        rt.call_function(callback, JsVal::Undefined, &[arg])?;
        Ok(JsVal::Object(self.promise))
    }
}

impl JsRuntime {
    pub(crate) fn promise_resolve_checked(&mut self, value:JsVal)->Result<ObjId,JsVal>{
        let JsVal::Object(p)=resolve_value(self, JsVal::Object(self.promise_ctor), value)? else {unreachable!()};
        Ok(p)
    }
    pub(super) fn resolved(&mut self, value: JsVal) -> ObjId {
        self.promise_resolve_checked(value).unwrap_or_else(|error| self.create_promise(PromiseState::Rejected(error)))
    }
    pub(super) fn run_executor(&mut self, promise: ObjId, executor: ObjId, receiver: JsVal) {
        let realm = self.heap.get(promise.0).map_or(self.realms.current, |o| o.realm);
        self.with_realm(realm, |rt| {
            let cap = Capability::for_promise(rt, promise);
            if let Err(e) = rt.call_function(
                executor,
                receiver,
                &[JsVal::Object(cap.resolve), JsVal::Object(cap.reject)],
            ) {
                let _ = rt.call_function(cap.reject, JsVal::Undefined, &[e]);
            }
        });
    }
    pub(super) fn assimilate_thenable(&mut self, promise: ObjId, receiver: ObjId) -> bool {
        let getter = self.get_prop(&JsVal::Object(receiver), "then");
        match getter {
            Err(e) => {
                self.settle_promise(promise, e, true);
                true
            }
            Ok(method) => {
                let Some(then) = callable(self, &method) else {
                    return false;
                };
                self.flush_mutations();
                self.microtasks.push_back(Job::Thenable {
                    promise,
                    then,
                    receiver,
                });
                true
            }
        }
    }
    pub(super) fn report_job_exception(&mut self, e: JsVal) {
        if crate::interrupt::requested() {
            return;
        }
        if ferrum_media::trace_start().is_some() {
            ferrum_media::trace(format_args!("event=js_job_error js_ms={:.3}", self.now_ms()));
        }
        let text = format!("Uncaught {}", self.format_console_val(&e, 0));
        self.push_console_entry(ConsoleEntry {
            level: LogLevel::Error,
            text,
        });
    }
    pub(super) fn run_reaction(&mut self, task: Microtask) {
        let result = match task.handler {
            Some(handler) => self.call_function(handler, JsVal::Undefined, &[task.arg]),
            None if task.is_reject => Err(task.arg),
            None => Ok(task.arg),
        };
        match task.target {
            ReactionTarget::Stream(id, step) => {
                let realm = self.heap.get(id.0).map_or(self.realms.current, |o| o.realm);
                self.with_realm(realm, |rt| crate::streams::react(rt, id, step, result));
            }
            ReactionTarget::ViewTransition(id) => {
                let realm = self.heap.get(id.0).map_or(self.realms.current, |o| o.realm);
                self.with_realm(realm, |rt| crate::view_transition::on_async_settled(rt, id, result));
            }
            ReactionTarget::Promise(p) => {
                let realm = self.heap.get(p.0).map_or(self.realms.current, |o| o.realm);
                self.with_realm(realm, |rt| match result {
                    Ok(v) => rt.settle_promise(p, v, false),
                    Err(e) => rt.settle_promise(p, e, true),
                });
            }
            ReactionTarget::Callbacks(ok, err) => {
                let (cb, v) = match result {
                    Ok(v) => (ok, v),
                    Err(e) => (err, e),
                };
                if let Err(e) = self.call_function(cb, JsVal::Undefined, &[v]) {
                    self.report_job_exception(e);
                }
            }
            ReactionTarget::Ignore => {
                if let Err(e) = result {
                    self.report_job_exception(e)
                }
            }
        }
    }
}

fn resolve_value(rt: &mut JsRuntime, ctor: JsVal, value: JsVal) -> ResultVal {
    if !matches!(ctor, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: Promise.resolve receiver must be an object"));
    }
    if let JsVal::Object(id) = value
        && matches!(rt.heap[id.0].kind, ObjectKind::Promise(_))
        && rt.get_prop(&value, "constructor")?.strict_eq(&ctor)
    {
        return Ok(value);
    }
    if ctor.strict_eq(&JsVal::Object(rt.promise_ctor)) {
        let p = rt.create_promise(PromiseState::Pending);
        rt.settle_promise(p, value, false);
        return Ok(JsVal::Object(p));
    }
    Capability::new(rt, &ctor)?.finish(rt, Ok(value))
}
fn species(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    let ctor = rt.get_prop(this, "constructor")?;
    if matches!(ctor, JsVal::Undefined) {
        return Ok(rt.promise_ctor);
    }
    if !matches!(ctor, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: invalid constructor property"));
    }
    let species = rt.get_prop(&ctor, "@@species")?;
    if species.is_nullish() {
        return Ok(rt.promise_ctor);
    }
    match species {
        JsVal::Object(id) if rt.is_constructor(id) => Ok(id),
        _ => Err(rt.throw_str("TypeError: invalid promise species")),
    }
}
fn then(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let JsVal::Object(parent) = this else {
        return Err(rt.throw_str("TypeError: expected a Promise"));
    };
    if !matches!(rt.heap[parent.0].kind, ObjectKind::Promise(_)) {
        return Err(rt.throw_str("TypeError: expected a Promise"));
    }
    let ctor = species(rt, &this)?;
    let (out, target) = if ctor == rt.promise_ctor {
        let p = rt.create_promise(PromiseState::Pending);
        (p, ReactionTarget::Promise(p))
    } else {
        let cap = Capability::new(rt, &JsVal::Object(ctor))?;
        (
            cap.promise,
            ReactionTarget::Callbacks(cap.resolve, cap.reject),
        )
    };
    let ok = args.first().and_then(|v| callable(rt, v));
    let err = args.get(1).and_then(|v| callable(rt, v));
    rt.attach_reaction(parent, ok, err, target);
    Ok(JsVal::Object(out))
}
fn finally(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    if !matches!(this, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: expected an object"));
    }
    let ctor = species(rt, &this)?;
    let on_finally = arg(args, 0);
    let Some(callback) = callable(rt, &on_finally) else {
        return invoke_then(rt, this, on_finally.clone(), on_finally);
    };
    let handler = internal(rt, |rt, callback, args| {
        let JsVal::Object(cb) = callback else {
            unreachable!()
        };
        let result = rt.call_function(cb, JsVal::Undefined, &[])?;
        let promise = resolve_value(rt, args[0].clone(), result)?;
        let preserve = internal(rt, |_, _, args| {
            if args[0].to_bool() {
                Err(args[1].clone())
            } else {
                Ok(args[1].clone())
            }
        });
        let restore = closure(rt, preserve, cb, vec![args[1].clone(), arg(args, 2)], 0);
        // Finally invokes then with a single handler.
        let method = rt.get_prop(&promise, "then")?;
        let f = function(rt, &method)?;
        rt.call_function(f, promise, &[JsVal::Object(restore)])
    });
    let mut wrap = |reject| {
        JsVal::Object(closure(
            rt,
            handler,
            callback,
            vec![JsVal::Object(ctor), JsVal::Bool(reject)],
            1,
        ))
    };
    let (ok, err) = (wrap(false), wrap(true));
    invoke_then(rt, this, ok, err)
}

pub(super) fn install(rt: &mut JsRuntime) {
    let proto = rt.promise_proto;
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("Promise"));
    rt.set_native_method(proto, "then", then);
    rt.set_native_method(proto, "catch", |rt, this, args| {
        invoke_then(rt, this, JsVal::Undefined, arg(args, 0))
    });
    rt.set_native_method(proto, "finally", finally);
    let ctor = rt.alloc_native_fn("Promise", |rt, target, args| {
        let executor = function(rt, &arg(args, 0))?;
        let prototype = if let JsVal::Object(t) = target {
            rt.prototype_from_target(t, rt.promise_proto)?
        } else {
            rt.promise_proto
        };
        let p = rt.create_promise(PromiseState::Pending);
        rt.heap[p.0].set_proto(Some(prototype));
        rt.run_executor(p, executor, JsVal::Undefined);
        Ok(JsVal::Object(p))
    });
    rt.promise_ctor = ctor;
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.native_getter(ctor, "@@species", "get [Symbol.species]", |_, t, _| Ok(t));
    rt.set_native_method(ctor, "resolve", |rt, t, a| resolve_value(rt, t, arg(a, 0)));
    rt.set_native_method(ctor, "reject", |rt, t, a| {
        Capability::new(rt, &t)?.finish(rt, Err(arg(a, 0)))
    });
    rt.set_native_method(ctor, "withResolvers", |rt, t, _| {
        let cap = Capability::new(rt, &t)?;
        let result = rt.alloc_plain_obj();
        for (key, id) in [
            ("promise", cap.promise),
            ("resolve", cap.resolve),
            ("reject", cap.reject),
        ] {
            rt.set_prop_raw(result, key, JsVal::Object(id));
        }
        Ok(JsVal::Object(result))
    });
    rt.set_native_method(ctor, "try", |rt, t, args| {
        if !matches!(t, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: Promise.try receiver must be an object"));
        }
        // Invoke first. On success PromiseResolve can return the original
        // promise without constructing another one (including subclasses).
        match function(rt, &arg(args, 0))
            .and_then(|cb| rt.call_function(cb, JsVal::Undefined, &args[1..]))
        {
            Ok(value) => resolve_value(rt, t, value),
            Err(error) => Capability::new(rt, &t)?.finish(rt, Err(error)),
        }
    });
    combine::install(rt, ctor);
    rt.set_global("Promise", JsVal::Object(ctor));
}
