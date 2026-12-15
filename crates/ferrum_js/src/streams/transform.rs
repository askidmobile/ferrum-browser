//! A transform shares a single start gate, backpressure signal and finish
//! promise between the two ends. This also covers reentrant cancel/flush.
use super::*;
#[derive(Default)]
pub(super) struct State {
    streams: HashMap<ObjId, Transform>,
    controllers: HashMap<ObjId, ObjId>,
    pub(super) readables: HashMap<ObjId, ObjId>,
    pub(super) writables: HashMap<ObjId, ObjId>,
}
pub(super) enum Action {
    Cancel(JsVal),
    Abort(JsVal),
    Close,
}
struct Transform {
    controller: ObjId,
    read: ObjId,
    write: ObjId,
    object: Option<ObjId>,
    transform: Option<ObjId>,
    flush: Option<ObjId>,
    cancel: Option<ObjId>,
    blocked: bool,
    change: ObjId,
    waiting: Option<(ObjId, JsVal)>,
    finish: Option<(ObjId, Action)>,
}
impl Transform {
    fn clear(&mut self) {
        self.object = None;
        self.transform = None;
        self.flush = None;
        self.cancel = None;
    }
}
impl State {
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.streams.retain(|o, _| live[o.0]);
        for m in [
            &mut self.controllers,
            &mut self.readables,
            &mut self.writables,
        ] {
            m.retain(|o, _| live[o.0]);
        }
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(o) = self
            .controllers
            .get(&id)
            .or_else(|| self.readables.get(&id))
            .or_else(|| self.writables.get(&id))
        {
            visit(*o)
        }
        if let Some(s) = self.streams.get(&id) {
            for o in [s.controller, s.read, s.write, s.change] {
                visit(o)
            }
            for o in [s.object, s.transform, s.flush, s.cancel]
                .into_iter()
                .flatten()
            {
                visit(o)
            }
            if let Some((p, v)) = &s.waiting {
                visit(*p);
                mark(visit, v)
            }
            if let Some((p, op)) = &s.finish {
                visit(*p);
                if let Action::Cancel(e) | Action::Abort(e) = op {
                    mark(visit, e)
                }
            }
        }
    }
}
fn create(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let input = arg(args, 0);
    let object = if matches!(input, JsVal::Undefined) {
        None
    } else {
        Some(require(rt, input)?)
    };
    let mut sink = Strategy::parse(rt, arg(args, 1))?;
    let mut source = Strategy::parse(rt, arg(args, 2))?;
    let cancel = callback(rt, input, "cancel")?;
    let flush = callback(rt, input, "flush")?;
    let read_type = dict(rt, input, "readableType")?;
    let start = callback(rt, input, "start")?;
    let transform = callback(rt, input, "transform")?;
    let write_type = dict(rt, input, "writableType")?;
    if !matches!(read_type, JsVal::Undefined) || !matches!(write_type, JsVal::Undefined) {
        return Err(rt.throw_str("RangeError: Unsupported transform type"));
    }
    sink.high = Some(sink.limit(rt, 1.)?);
    source.high = Some(source.limit(rt, 0.)?);
    let id = instance(rt, "TransformStream");
    let controller = instance(rt, "TransformStreamDefaultController");
    let (write, _) = writable::make(rt, None, None, None, None, sink);
    let (read, _) = readable::make(rt, None, None, None, source, false);
    let change = pending(rt);
    let state = &mut rt.streams.transforms;
    state.controllers.insert(controller, id);
    state.readables.insert(read, id);
    state.writables.insert(write, id);
    state.streams.insert(
        id,
        Transform {
            read,
            write,
            controller,
            object,
            transform,
            cancel,
            flush,
            blocked: true,
            change,
            waiting: None,
            finish: None,
        },
    );
    let gate = pending(rt);
    react_to(rt, gate, write, Step::SinkStart);
    react_to(rt, gate, read, Step::SourceStart);
    let value = call(rt, start, object, &[JsVal::Object(controller)])?;
    settle(rt, gate, Ok(value));
    Ok(JsVal::Object(id))
}
fn pressure(rt: &mut JsRuntime, id: ObjId, blocked: bool) -> ObjId {
    let s = &rt.streams.transforms.streams[&id];
    if s.blocked == blocked {
        return s.change;
    }
    let p = pending(rt);
    let s = rt.streams.transforms.streams.get_mut(&id).unwrap();
    s.blocked = blocked;
    let old = std::mem::replace(&mut s.change, p);
    settle(rt, old, Ok(JsVal::Undefined));
    p
}
pub(super) fn pull(rt: &mut JsRuntime, id: ObjId) -> ObjId {
    pressure(rt, id, false)
}
fn fail_writer(rt: &mut JsRuntime, id: ObjId, e: JsVal) {
    let s = rt.streams.transforms.streams.get_mut(&id).unwrap();
    s.clear();
    let w = s.write;
    writable::start_error(rt, w, e);
    pressure(rt, id, false);
}
fn fail(rt: &mut JsRuntime, id: ObjId, e: JsVal) {
    let read = rt.streams.transforms.streams[&id].read;
    readable::error(rt, read, e.clone());
    fail_writer(rt, id, e);
}
fn enqueue(rt: &mut JsRuntime, id: ObjId, value: JsVal) -> ResultVal {
    let read = rt.streams.transforms.streams[&id].read;
    if !readable::can_enqueue(rt, read) {
        return Err(illegal(rt));
    }
    if let Err(e) = readable::enqueue(rt, read, value) {
        fail_writer(rt, id, e.clone());
        return Err(readable::reason(rt, read).unwrap_or(e));
    }
    if !readable::demand(rt, read) {
        pressure(rt, id, true);
    }
    Ok(JsVal::Undefined)
}
pub(super) fn write(rt: &mut JsRuntime, id: ObjId, chunk: JsVal) -> ObjId {
    let result = pending(rt);
    let s = rt.streams.transforms.streams.get_mut(&id).unwrap();
    s.waiting = Some((result, chunk));
    if s.blocked {
        let p = s.change;
        react_to(rt, p, id, Step::TransformResume)
    } else {
        perform(rt, id)
    }
    result
}
fn perform(rt: &mut JsRuntime, id: ObjId) {
    let s = &rt.streams.transforms.streams[&id];
    let Some((p, chunk)) = s.waiting.clone() else {
        return;
    };
    if let Some(e) = writable::reason(rt, s.write, false) {
        rt.streams.transforms.streams.get_mut(&id).unwrap().waiting = None;
        settle(rt, p, Err(e));
        return;
    }
    let r = if s.transform.is_some() {
        call(
            rt,
            s.transform,
            s.object,
            &[chunk, JsVal::Object(s.controller)],
        )
    } else {
        enqueue(rt, id, chunk)
    };
    await_result(rt, r, id, Step::TransformDone)
}
pub(super) fn finish(rt: &mut JsRuntime, id: ObjId, action: Action) -> ObjId {
    if let Some((p, _)) = rt.streams.transforms.streams[&id].finish {
        return p;
    }
    let p = pending(rt);
    let s = rt.streams.transforms.streams.get_mut(&id).unwrap();
    let (cb, data) = match &action {
        Action::Close => (s.flush, JsVal::Object(s.controller)),
        Action::Cancel(e) | Action::Abort(e) => (s.cancel, e.clone()),
    };
    let obj = s.object;
    // Without a transformer.cancel callback the cancellation itself has
    // already succeeded. A later controller.error() can still select the
    // writable side's error before the pending write is unblocked.
    let accepted = cb.is_none() && matches!(action, Action::Cancel(_));
    let w = s.write;
    s.finish = Some((p, action));
    if accepted && writable::reason(rt, w, true).is_none() {
        settle(rt, p, Ok(JsVal::Undefined))
    }
    let r = call(rt, cb, obj, &[data]);
    rt.streams.transforms.streams.get_mut(&id).unwrap().clear();
    await_result(rt, r, id, Step::TransformFinish);
    p
}
pub(super) fn react(rt: &mut JsRuntime, id: ObjId, step: Step, result: ResultVal) {
    let Some(s) = rt.streams.transforms.streams.get_mut(&id) else {
        return;
    };
    match step {
        Step::TransformResume => perform(rt, id),
        Step::TransformDone => {
            if let Some((p, _)) = s.waiting.take() {
                if let Err(e) = &result {
                    fail(rt, id, e.clone())
                }
                settle(rt, p, result.map(|_| JsVal::Undefined))
            }
        }
        Step::TransformFinish => {
            let Some((p, op)) = s.finish.as_ref() else {
                return;
            };
            let (p, read, write) = (*p, s.read, s.write);
            let from_read = matches!(op, Action::Cancel(_));
            let why = match op {
                Action::Close => None,
                Action::Abort(e) | Action::Cancel(e) => Some(e.clone()),
            };
            let result = match result {
                Err(e) => {
                    if from_read {
                        fail_writer(rt, id, e.clone())
                    } else {
                        readable::error(rt, read, e.clone())
                    }
                    Err(e)
                }
                Ok(_) if from_read => {
                    if let Some(e) = writable::reason(rt, write, true) {
                        Err(e)
                    } else {
                        fail_writer(rt, id, why.unwrap());
                        Ok(JsVal::Undefined)
                    }
                }
                Ok(_) => {
                    if let Some(e) = readable::reason(rt, read) {
                        Err(e)
                    } else {
                        if let Some(e) = why {
                            readable::error(rt, read, e)
                        } else {
                            readable::finish(rt, read)
                        }
                        Ok(JsVal::Undefined)
                    }
                }
            };
            settle(rt, p, result)
        }
        _ => unreachable!(),
    }
}
fn end(rt: &mut JsRuntime, t: JsVal, readable: bool) -> ResultVal {
    let id = require(rt, &t)?;
    let Some(s) = rt.streams.transforms.streams.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(JsVal::Object(if readable { s.read } else { s.write }))
}
fn owner(rt: &mut JsRuntime, t: JsVal) -> Result<ObjId, JsVal> {
    let o = require(rt, &t)?;
    rt.streams
        .transforms
        .controllers
        .get(&o)
        .copied()
        .ok_or_else(|| illegal(rt))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let p = interface(rt, "TransformStream", create);
    let c = interface(rt, "TransformStreamDefaultController", no_new);
    rt.native_getter(p, "readable", "get readable", |rt, t, _| end(rt, t, true));
    rt.native_getter(p, "writable", "get writable", |rt, t, _| end(rt, t, false));
    rt.native_getter(c, "desiredSize", "get desiredSize", |rt, t, _| {
        let id = owner(rt, t)?;
        Ok(readable::desired(
            rt,
            rt.streams.transforms.streams[&id].read,
        ))
    });
    rt.set_native_method(c, "enqueue", |rt, t, a| {
        let id = owner(rt, t)?;
        enqueue(rt, id, arg(a, 0).clone())
    });
    rt.set_native_method(c, "error", |rt, t, a| {
        let id = owner(rt, t)?;
        fail(rt, id, arg(a, 0).clone());
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(c, "terminate", |rt, t, _| {
        let id = owner(rt, t)?;
        readable::finish(rt, rt.streams.transforms.streams[&id].read);
        let e = rt.throw_str("TypeError: Transform terminated");
        fail_writer(rt, id, e);
        Ok(JsVal::Undefined)
    });
    idl::finish(rt, "TransformStream", None, 0, "", "");
    idl::finish(rt, "TransformStreamDefaultController", None, 0, "", "");
}

pub(super) fn identity(rt: &mut JsRuntime) -> Result<(ObjId, ObjId), JsVal> {
    let JsVal::Object(id) = create(rt, JsVal::Undefined, &[])? else {
        unreachable!()
    };
    let task = &rt.streams.transforms.streams[&id];
    Ok((task.write, task.read))
}
