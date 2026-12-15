use super::*;
use crate::vm::AsyncCursor;
#[derive(Default)]
pub(super) struct Iterators {
    pub(super) sources: HashMap<ObjId, AsyncCursor>,
    users: HashMap<ObjId, User>,
}
struct User {
    reader: Option<ObjId>,
    keep: bool,
    requests: VecDeque<(ObjId, Option<JsVal>)>,
}
impl Iterators {
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.sources.retain(|id, _| live[id.0]);
        self.users.retain(|id, _| live[id.0]);
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(src) = self.sources.get(&id) {
            src.trace(&mut |o| visit(o))
        }
        if let Some(u) = self.users.get(&id) {
            if let Some(r) = u.reader {
                visit(r)
            }
            for (p, value) in &u.requests {
                visit(*p);
                if let Some(v) = value {
                    mark(visit, v)
                }
            }
        }
    }
}

fn from(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let input = arg(a, 0);
    if !matches!(input, JsVal::Object(_)) {
        return Err(illegal(rt));
    }
    let src = AsyncCursor::get(rt, input, true)?;
    let JsVal::Object(stream) = create(rt, JsVal::Undefined, &[])? else {
        unreachable!()
    };
    rt.streams
        .read
        .streams
        .get_mut(&stream)
        .unwrap()
        .strategy
        .high = Some(0.);
    rt.streams.read.iter.sources.insert(stream, src);
    Ok(JsVal::Object(stream))
}
pub(super) fn pull(rt: &mut JsRuntime, id: ObjId, mut src: AsyncCursor) {
    let result = src
        .call(rt, "next", &[])
        .map(|v| v.unwrap_or(JsVal::Undefined));
    await_result(rt, result, id, Step::IteratorPull)
}
pub(super) fn cancel(rt: &mut JsRuntime, mut src: AsyncCursor, reason: JsVal) -> ResultVal {
    let p = pending(rt);
    match src.call(rt, "return", &[reason]) {
        Ok(None) => settle(rt, p, Ok(JsVal::Undefined)),
        Ok(Some(v)) => await_result(rt, Ok(v), p, Step::IteratorReturn),
        Err(e) => settle(rt, p, Err(e)),
    }
    Ok(JsVal::Object(p))
}
fn on_pull(rt: &mut JsRuntime, id: ObjId, r: ResultVal) -> ResultVal {
    let v = r?;
    require(rt, &v)?;
    let done = rt.get_prop(&v, "done")?.to_bool();
    if done {
        rt.streams.read.iter.sources.remove(&id);
        close(rt, id);
    } else {
        let chunk = rt.get_prop(&v, "value")?;
        if rt.streams.read.streams[&id].open() {
            enqueue(rt, id, chunk)?;
        }
    }
    Ok(JsVal::Undefined)
}
fn values(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let id = require(rt, &t)?;
    let keep = dict(rt, arg(a, 0), "preventCancel")?.to_bool();
    let reader = acquire(rt, id)?;
    let iter = instance(rt, "%ReadableStreamIterator%");
    rt.streams.read.iter.users.insert(
        iter,
        User {
            reader: Some(reader),
            keep,
            requests: VecDeque::new(),
        },
    );
    Ok(JsVal::Object(iter))
}
fn request(rt: &mut JsRuntime, t: JsVal, exit: Option<JsVal>) -> ResultVal {
    let id = require(rt, &t)?;
    let p = pending(rt);
    let Some(user) = rt.streams.read.iter.users.get_mut(&id) else {
        return Err(illegal(rt));
    };
    if user.requests.len() >= LIMIT {
        return Err(illegal(rt));
    }
    user.requests.push_back((p, exit));
    if user.requests.len() == 1 {
        process(rt, id)
    }
    Ok(JsVal::Object(p))
}
fn process(rt: &mut JsRuntime, id: ObjId) {
    let u = rt.streams.read.iter.users.get_mut(&id).unwrap();
    let Some((_, value)) = u.requests.front() else {
        return;
    };
    let result = match u.reader {
        None => Ok(JsVal::Undefined),
        Some(r) if value.is_some() => {
            let v = value.clone().unwrap();
            u.reader = None;
            let result = if u.keep {
                Ok(JsVal::Undefined)
            } else {
                super::cancel(rt, r, v, true)
            };
            let _ = release(rt, r);
            result
        }
        Some(r) => read(rt, r),
    };
    await_result(rt, result, id, Step::IteratorNext)
}
fn finish(rt: &mut JsRuntime, id: ObjId, r: ResultVal) {
    let Some(u) = rt.streams.read.iter.users.get_mut(&id) else {
        return;
    };
    let Some((p, exit)) = u.requests.pop_front() else {
        return;
    };
    let more = !u.requests.is_empty();
    let read_done = match &r {
        Ok(JsVal::Object(pair)) => rt.heap[pair.0]
            .props
            .get("done")
            .is_some_and(|v| v.value.to_bool()),
        _ => true,
    };
    let ended = u.reader.is_none();
    if read_done && let Some(reader) = u.reader.take() {
        let _ = release(rt, reader);
    }
    let result = if ended {
        r.map(|_| result_object(rt, exit.unwrap_or(JsVal::Undefined), true))
    } else {
        r
    };
    settle(rt, p, result);
    if more {
        react_to(rt, p, id, Step::IteratorResume)
    }
}
pub(in crate::streams) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, r: ResultVal) {
    match step {
        Step::IteratorPull => {
            let result = on_pull(rt, id, r);
            super::react(rt, id, Step::Pull, result)
        }
        Step::IteratorReturn => {
            let result = r.and_then(|v| require(rt, &v).map(|_| JsVal::Undefined));
            settle(rt, id, result)
        }
        Step::IteratorNext => finish(rt, id, r),
        Step::IteratorResume => process(rt, id),
        _ => unreachable!(),
    }
}
pub(super) fn install(rt: &mut JsRuntime, p: ObjId) {
    let JsVal::Object(ctor) = rt.heap[p.0].props["constructor"].value else {
        unreachable!()
    };
    rt.set_native_method(ctor, "from", from);
    let parent = rt.dom_interfaces["%AsyncIteratorPrototype%"];
    let iter = rt.alloc_obj(Some(parent), ObjectKind::Ordinary);
    rt.dom_interfaces.insert("%ReadableStreamIterator%", iter);
    rt.set_hidden(
        iter,
        "@@toStringTag",
        JsVal::str("ReadableStreamAsyncIterator"),
    );
    rt.set_native_method(iter, "next", |rt, t, _| {
        let r = request(rt, t, None);
        promise_method(rt, r)
    });
    rt.set_native_method(iter, "return", |rt, t, a| {
        let r = request(rt, t, Some(arg(a, 0).clone()));
        promise_method(rt, r)
    });
    for k in ["next", "return"] {
        rt.heap[iter.0].props.get_mut(k).unwrap().enumerable = true;
        if let JsVal::Object(f) = rt.heap[iter.0].props[k].value {
            rt.heap[f.0].native_length = u8::from(k == "return")
        }
    }
    rt.set_native_method(p, "values", values);
    let f = rt.heap[p.0].props["values"].value.clone();
    rt.set_hidden(p, "@@asyncIterator", f);
}
