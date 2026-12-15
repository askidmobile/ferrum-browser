//! Both branches share a single reader. Cancellation is collective and
//! concurrent requests to fill both queues cause only one source read.
use super::*;

#[derive(Default)]
pub(super) struct Tees {
    tasks: HashMap<ObjId, Tee>,
    pub(super) branches: HashMap<ObjId, (ObjId, usize)>,
}
struct Tee {
    reader: ObjId,
    branches: [ObjId; 2],
    canceled: [Option<JsVal>; 2],
    promise: ObjId,
    reading: bool,
    clone_second: bool,
    again: [bool; 2],
    into: Option<usize>,
}
impl Tees {
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.tasks.retain(|o, _| live[o.0]);
        self.branches.retain(|o, _| live[o.0]);
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(&(task, _)) = self.branches.get(&id) {
            visit(task)
        }
        if let Some(t) = self.tasks.get(&id) {
            visit(t.reader);
            visit(t.promise);
            for o in t.branches {
                visit(o)
            }
            for e in t.canceled.iter().flatten() {
                mark(visit, e)
            }
        }
    }
}
pub(in crate::streams) fn start(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> ResultVal {
    let source = require(rt, &t)?;
    let ids = split(rt, source, false)?;
    Ok(JsVal::Object(
        rt.alloc_array(ids.into_iter().map(JsVal::Object).collect()),
    ))
}
pub(in crate::streams) fn split(
    rt: &mut JsRuntime,
    source: ObjId,
    clone_second: bool,
) -> Result<[ObjId; 2], JsVal> {
    let reader = acquire_internal(rt, source)?;
    let bytes = rt.streams.read.streams[&source].bytes;
    let mut branch = || {
        let (id, _) = super::make(
            rt,
            None,
            None,
            None,
            Strategy {
                high: Some(if bytes { 0. } else { 1. }),
                size: None,
            },
            bytes,
        );
        let start = fulfilled(rt);
        react_to(rt, start, id, Step::SourceStart);
        id
    };
    let branches = [branch(), branch()];
    let promise = pending(rt);
    let task = rt.alloc_obj(None, ObjectKind::Stream);
    let state = &mut rt.streams.read.tees;
    state.tasks.insert(
        task,
        Tee {
            reader,
            branches,
            canceled: [None, None],
            promise,
            reading: false,
            clone_second,
            again: [false; 2],
            into: None,
        },
    );
    for (i, id) in branches.iter().enumerate() {
        state.branches.insert(*id, (task, i));
    }
    let p = closed(rt, reader).unwrap();
    react_to(rt, p, task, Step::TeeClosed);
    Ok(branches)
}
pub(super) fn pull(rt: &mut JsRuntime, task: ObjId, branch: usize) {
    let Some(t) = rt.streams.read.tees.tasks.get_mut(&task) else {
        return;
    };
    if t.reading {
        t.again[branch] = true;
        return;
    }
    t.reading = true;
    let reader = t.reader;
    let id = t.branches[branch];
    let target = if rt.streams.read.streams[&id].bytes {
        bytes::destination(rt, id)
    } else {
        None
    };
    rt.streams.read.readers.get_mut(&reader).unwrap().byob = target.is_some();
    let result = if let Some(v) = target {
        rt.streams.read.tees.tasks.get_mut(&task).unwrap().into = Some(branch);
        bytes::forward(rt, reader, v)
    } else {
        read(rt, reader)
    };
    await_result(rt, result, task, Step::TeeRead)
}
fn take(rt: &mut JsRuntime, task: ObjId) -> Option<Tee> {
    let tees = &mut rt.streams.read.tees;
    let t = tees.tasks.remove(&task)?;
    for o in t.branches {
        tees.branches.remove(&o);
    }
    Some(t)
}
pub(super) fn cancel_branch(
    rt: &mut JsRuntime,
    task: ObjId,
    branch: usize,
    reason: JsVal,
) -> ResultVal {
    let t = rt.streams.read.tees.tasks.get_mut(&task).unwrap();
    t.canceled[branch] = Some(reason);
    let p = t.promise;
    if t.canceled[1 - branch].is_some() {
        let t = take(rt, task).unwrap();
        let reasons = rt.alloc_array(t.canceled.into_iter().flatten().collect());
        let r = cancel(rt, t.reader, JsVal::Object(reasons), true);
        await_result(rt, r, p, Step::Cancel);
    }
    let result = pending(rt);
    react_to(rt, p, result, Step::Cancel);
    Ok(JsVal::Object(result))
}
fn finish(rt: &mut JsRuntime, task: ObjId, reason: Option<JsVal>) {
    let Some(t) = take(rt, task) else { return };
    for o in t.branches {
        if let Some(e) = &reason {
            error(rt, o, e.clone())
        } else if rt.streams.read.streams[&o].bytes {
            bytes::end_source(rt, o)
        } else {
            let s = rt.streams.read.streams.get_mut(&o).unwrap();
            s.close_requested = true;
            if s.queue.is_empty() {
                close(rt, o)
            }
        }
    }
    settle(rt, t.promise, Ok(JsVal::Undefined))
}
pub(in crate::streams) fn react(rt: &mut JsRuntime, task: ObjId, step: Step, result: ResultVal) {
    let Some(t) = rt.streams.read.tees.tasks.get_mut(&task) else {
        return;
    };
    if let Err(e) = result {
        return finish(rt, task, Some(e));
    }
    if matches!(step, Step::TeeClosed) {
        return;
    }
    let Ok(JsVal::Object(pair)) = result else {
        return;
    };
    let done = rt.heap[pair.0].props["done"].value.to_bool();
    let chunk = rt.heap[pair.0].props["value"].value.clone();
    t.again = [false; 2];
    let branches = t.branches;
    let into = t.into.take();
    let clone_second = t.clone_second;
    let first = into.unwrap_or(0);
    let id = branches[first];
    let second = branches[1 - first];
    let other =
        if !done && rt.streams.read.streams[&id].bytes && rt.streams.read.streams[&second].open() {
            match bytes::duplicate(rt, &chunk) {
                Ok(c) => c,
                Err(e) => return finish(rt, task, Some(e)),
            }
        } else if !done && clone_second && rt.streams.read.streams[&second].open() {
            match crate::structured::clone_value(rt, JsVal::Undefined, std::slice::from_ref(&chunk))
            {
                Ok(v) => v,
                Err(e) => {
                    if let Some(t) = rt.streams.read.tees.tasks.get(&task) {
                        let reader = t.reader;
                        let _ = cancel(rt, reader, e.clone(), true);
                    }
                    return finish(rt, task, Some(e));
                }
            }
        } else {
            chunk.clone()
        };
    if rt.streams.read.streams[&id].open() {
        let result = if into.is_some() {
            bytes::receive(rt, id, &chunk, done)
        } else if !done {
            enqueue(rt, id, chunk)
        } else {
            Ok(JsVal::Undefined)
        };
        if let Err(e) = result {
            return finish(rt, task, Some(e));
        }
    }
    if done {
        return finish(rt, task, None);
    }
    if rt.streams.read.streams[&second].open()
        && let Err(e) = enqueue(rt, second, other)
    {
        return finish(rt, task, Some(e));
    }
    if let Some(t) = rt.streams.read.tees.tasks.get_mut(&task) {
        t.reading = false;
        let again = std::mem::take(&mut t.again);
        if let Some(i) = (0..2).find(|&i| again[i] && demand(rt, branches[i])) {
            pull(rt, task, i)
        }
    }
}
