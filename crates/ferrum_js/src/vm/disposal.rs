//! ECMAScript resource management. The method is looked up exactly once,
//! at acquisition. Both the stack objects and lexical scopes use the same
//! reverse-order disposal algorithm, with explicit suspension points.
use super::*;

type Value = Result<JsVal, JsVal>;
const SYNC: &str = "DisposableStack";
const ASYNC: &str = "AsyncDisposableStack";

#[derive(Clone, Copy)]
enum Kind {
    Sync,
    Async,
    // A synchronous fallback to Symbol.asyncDispose wraps throws but
    // deliberately ignores any normal return value, including a thenable.
    AsyncFromSync,
}
#[derive(Clone)]
struct Resource {
    kind: Kind,
    method: Option<ObjId>,
    receiver: JsVal,
    argument: Option<JsVal>,
}

#[derive(Clone, Default)]
pub struct State {
    asynchronous: bool,
    disposed: bool,
    records: Vec<Resource>,
    error: Option<JsVal>,
    promise: Option<ObjId>,
    needs_await: bool,
    awaited: bool,
}

impl State {
    pub(super) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        if let Some(id) = self.promise {
            mark(id)
        }
        if let Some(JsVal::Object(id)) = self.error {
            mark(id);
        }
        for r in &self.records {
            if let Some(method) = r.method {
                mark(method);
            }
            if let JsVal::Object(id) = r.receiver {
                mark(id);
            }
            if let Some(JsVal::Object(id)) = r.argument {
                mark(id);
            }
        }
    }
}

fn arg(args: &[JsVal], i: usize) -> JsVal {
    args.get(i).cloned().unwrap_or(JsVal::Undefined)
}

fn state(rt: &mut JsRuntime, id: ObjId) -> &mut State {
    let ObjectKind::Resources(data) = &mut rt.heap[id.0].kind else {
        unreachable!()
    };
    data
}

fn checked<const ASYNC_STACK: bool>(
    rt: &mut JsRuntime,
    receiver: JsVal,
    open: bool,
) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = receiver
        && let ObjectKind::Resources(st) = &rt.heap[id.0].kind
        && st.asynchronous == ASYNC_STACK
    {
        if open && st.disposed {
            return Err(rt.throw_str("ReferenceError: stack is already disposed"));
        }
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: incompatible disposable stack receiver"))
}

fn callable(rt: &mut JsRuntime, value: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = value
        && rt.is_callable(id)
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected a callable disposal method"))
}

fn method(rt: &mut JsRuntime, value: &JsVal, key: &str) -> Result<Option<ObjId>, JsVal> {
    let f = rt.get_prop(value, key)?;
    if matches!(f, JsVal::Null | JsVal::Undefined) {
        Ok(None)
    } else {
        callable(rt, f).map(Some)
    }
}

pub(super) fn add(
    rt: &mut JsRuntime,
    id: ObjId,
    value: JsVal,
    asynchronous: bool,
) -> Result<(), JsVal> {
    let (kind, method) = match value {
        JsVal::Null | JsVal::Undefined if !asynchronous => return Ok(()),
        JsVal::Null | JsVal::Undefined => (Kind::Async, None),
        JsVal::Object(_) => {
            if asynchronous && let Some(f) = method(rt, &value, "@@asyncDispose")? {
                (Kind::Async, Some(f))
            } else {
                let Some(f) = method(rt, &value, "@@dispose")? else {
                    return Err(rt.throw_str("TypeError: missing disposal method"));
                };
                (
                    if asynchronous {
                        Kind::AsyncFromSync
                    } else {
                        Kind::Sync
                    },
                    Some(f),
                )
            }
        }
        _ => return Err(rt.throw_str("TypeError: disposable resource must be an object")),
    };
    state(rt, id).records.push(Resource {
        kind,
        method,
        receiver: value,
        argument: None,
    });
    Ok(())
}

pub(super) fn fail(rt: &mut JsRuntime, id: ObjId, error: JsVal) {
    let error = if let Some(old) = state(rt, id).error.take() {
        crate::errors::suppressed(rt, error, old)
    } else {
        error
    };
    state(rt, id).error = Some(error);
}

pub(super) enum Step {
    Await(ObjId),
    Done(Result<(), JsVal>),
}

pub(super) fn advance(rt: &mut JsRuntime, id: ObjId) -> Step {
    loop {
        let st = state(rt, id);
        if st.needs_await
            && !st.awaited
            && st
                .records
                .last()
                .is_none_or(|r| matches!(r.kind, Kind::Sync))
        {
            st.needs_await = false;
            return Step::Await(rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)));
        }
        let Some(record) = st.records.pop() else {
            st.records = Vec::new();
            return Step::Done(st.error.take().map_or(Ok(()), Err));
        };
        let Some(method) = record.method else {
            st.needs_await = true;
            continue;
        };
        if let Err(error) = rt.check_budget() {
            let st = state(rt, id);
            st.records = Vec::new();
            st.error = None;
            return Step::Done(Err(error));
        }
        let result = rt.call_function(method, record.receiver, record.argument.as_slice());
        match (record.kind, result) {
            (Kind::Sync, Ok(_)) => {}
            (Kind::AsyncFromSync, completion) => {
                state(rt, id).awaited = true;
                let status = match completion {
                    Ok(_) => PromiseState::Fulfilled(JsVal::Undefined),
                    Err(error) => PromiseState::Rejected(error),
                };
                return Step::Await(rt.create_promise(status));
            }
            (Kind::Async, Ok(value)) => {
                state(rt, id).awaited = true;
                match rt.promise_resolve_checked(value) {
                    Ok(promise) => return Step::Await(promise),
                    Err(error) => fail(rt, id, error),
                }
            }
            (_, Err(error)) => fail(rt, id, error),
        }
    }
}

fn resume<const REJECT: bool>(rt: &mut JsRuntime, receiver: JsVal, args: &[JsVal]) -> Value {
    let JsVal::Object(id) = receiver else {
        unreachable!()
    };
    if REJECT {
        fail(rt, id, arg(args, 0));
    }
    run_async(rt, id);
    Ok(JsVal::Undefined)
}

fn run_async(rt: &mut JsRuntime, id: ObjId) {
    match advance(rt, id) {
        Step::Done(result) => {
            let promise = state(rt, id).promise.take().unwrap();
            match result {
                Ok(()) => rt.settle_promise(promise, JsVal::Undefined, false),
                Err(error) => rt.settle_promise(promise, error, true),
            }
        }
        Step::Await(next) => {
            let yes = rt.alloc_native_fn("", resume::<false>);
            let no = rt.alloc_native_fn("", resume::<true>);
            let yes = promise::closure(rt, yes, id, vec![], 1);
            let no = promise::closure(rt, no, id, vec![], 1);
            rt.attach_reaction(next, Some(yes), Some(no), ReactionTarget::Ignore);
        }
    }
}

fn dispose(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let id = checked::<false>(rt, receiver, false)?;
    let st = state(rt, id);
    if !st.disposed {
        st.disposed = true;
        let Step::Done(result) = advance(rt, id) else {
            unreachable!()
        };
        result?;
    }
    Ok(JsVal::Undefined)
}

fn dispose_async(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let promise = rt.create_promise(PromiseState::Pending);
    match checked::<true>(rt, receiver, false) {
        Err(error) => rt.settle_promise(promise, error, true),
        Ok(id) if state(rt, id).disposed => rt.settle_promise(promise, JsVal::Undefined, false),
        Ok(id) => {
            let st = state(rt, id);
            st.disposed = true;
            st.promise = Some(promise);
            run_async(rt, id);
        }
    }
    Ok(JsVal::Object(promise))
}

fn dispose_iterator(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let promise = rt.create_promise(PromiseState::Pending);
    let result = (|| {
        let Some(f) = method(rt, &receiver, "return")? else {
            return Ok(None);
        };
        let out = rt.call_function(f, receiver, &[])?;
        rt.promise_resolve_checked(out).map(Some)
    })();
    match result {
        Ok(None) => rt.settle_promise(promise, JsVal::Undefined, false),
        Ok(Some(p)) => {
            let unwrap = rt.alloc_native_fn("", |_, _, _| Ok(JsVal::Undefined));
            rt.attach_reaction(p, Some(unwrap), None, ReactionTarget::Promise(promise));
        }
        Err(error) => rt.settle_promise(promise, error, true),
    }
    Ok(JsVal::Object(promise))
}

fn constructor<const A: bool>(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let JsVal::Object(id) = receiver else {
        return Err(rt.throw_str("TypeError: expected a new stack"));
    };
    rt.heap[id.0].kind = ObjectKind::Resources(Box::new(State {
        asynchronous: A,
        ..State::default()
    }));
    Ok(receiver)
}
fn is_disposed<const A: bool>(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let id = checked::<A>(rt, receiver, false)?;
    Ok(JsVal::Bool(state(rt, id).disposed))
}
fn use_value<const A: bool>(rt: &mut JsRuntime, receiver: JsVal, args: &[JsVal]) -> Value {
    let id = checked::<A>(rt, receiver, true)?;
    let value = arg(args, 0);
    add(rt, id, value.clone(), A)?;
    Ok(value)
}
fn register<const A: bool, const ADOPT: bool>(
    rt: &mut JsRuntime,
    receiver: JsVal,
    args: &[JsVal],
) -> Value {
    let id = checked::<A>(rt, receiver, true)?;
    let method = callable(rt, arg(args, usize::from(ADOPT)))?;
    let value = if ADOPT {
        arg(args, 0)
    } else {
        JsVal::Undefined
    };
    state(rt, id).records.push(Resource {
        method: Some(method),
        kind: if A { Kind::Async } else { Kind::Sync },
        receiver: JsVal::Undefined,
        argument: ADOPT.then(|| value.clone()),
    });
    Ok(value)
}
fn transfer<const A: bool>(rt: &mut JsRuntime, receiver: JsVal, _: &[JsVal]) -> Value {
    let id = checked::<A>(rt, receiver, true)?;
    let st = state(rt, id);
    st.disposed = true;
    let records = std::mem::take(&mut st.records);
    let proto = rt.dom_interfaces[if A { ASYNC } else { SYNC }];
    let data = State {
        records,
        asynchronous: A,
        ..State::default()
    };
    Ok(JsVal::Object(rt.alloc_obj(
        Some(proto),
        ObjectKind::Resources(Box::new(data)),
    )))
}
fn install_stack<const A: bool>(rt: &mut JsRuntime) {
    let name = if A { ASYNC } else { SYNC };
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(name, proto);
    let ctor = rt.alloc_native_fn(name, constructor::<A>);
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(ctor, "prototype", JsVal::Object(proto));
    rt.set_global(name, JsVal::Object(ctor));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
    rt.native_getter(proto, "disposed", "get disposed", is_disposed::<A>);
    let methods: [(&'static str, NativeFn, u8); 4] = [
        ("adopt", register::<A, true>, 2),
        ("defer", register::<A, false>, 1),
        ("move", transfer::<A>, 0),
        ("use", use_value::<A>, 1),
    ];
    for (key, func, length) in methods {
        let f = rt.alloc_native_fn(key, func);
        rt.heap[f.0].constructible = false;
        rt.heap[f.0].native_length = length;
        rt.set_hidden(proto, key, JsVal::Object(f));
    }
    let key = if A { "disposeAsync" } else { "dispose" };
    let func = rt.alloc_native_fn(key, if A { dispose_async } else { dispose });
    rt.heap[func.0].constructible = false;
    rt.set_hidden(proto, key, JsVal::Object(func));
    rt.set_hidden(
        proto,
        if A { "@@asyncDispose" } else { "@@dispose" },
        JsVal::Object(func),
    );
}

pub(super) fn install(rt: &mut JsRuntime) {
    install_stack::<false>(rt);
    install_stack::<true>(rt);
    let proto = rt.dom_interfaces["%AsyncIteratorPrototype%"];
    let f = rt.alloc_native_fn("[Symbol.asyncDispose]", dispose_iterator);
    rt.heap[f.0].constructible = false;
    rt.set_hidden(proto, "@@asyncDispose", JsVal::Object(f));
}

// An environment owns its resources until every normal or abrupt path
// leaving this lexical scope has finished. Closures retain the bindings,
// never the stack of already disposed values.
pub(super) fn scope(rt: &mut JsRuntime, env: EnvId) -> ObjId {
    if let Some(id) = rt.envs[env.0].resources {
        return id;
    }
    let id = rt.alloc_obj(None, ObjectKind::Resources(Box::default()));
    rt.envs[env.0].resources = Some(id);
    rt.envs[env.0].tail_calls = false;
    id
}

pub(super) fn close(
    rt: &mut JsRuntime,
    env: EnvId,
    flow: Result<StmtFlow, JsVal>,
) -> Result<StmtFlow, JsVal> {
    let Some(id) = rt.envs[env.0].resources.take() else {
        return flow;
    };
    if let Err(error) = &flow {
        fail(rt, id, error.clone());
    }
    match advance(rt, id) {
        Step::Done(result) => {
            result?;
            flow
        }
        Step::Await(_) => {
            Err(rt.throw_str("SyntaxError: asynchronous disposal in synchronous code"))
        }
    }
}
