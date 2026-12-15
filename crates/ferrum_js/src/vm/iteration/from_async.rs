//! Array.fromAsync consumes one value at a time. A true async iterator
//! supplies a promise for the *step*, not necessarily for its value.
//! Only array-like and async-from-sync inputs unwrap each element.
use super::*;

enum Source {
    Iter(Cursor),
    Indexed(ObjId, usize),
}
enum Phase {
    Step,
    Element,
    Mapped,
    Closing(JsVal),
}
pub(in crate::vm) struct FromAsync {
    source: Source,
    index: usize,
    target: ObjId,
    map: Option<ObjId>,
    receiver: JsVal,
    pending: Option<(ObjId, Phase)>,
}
type Progress = Result<(), JsVal>;

pub(in crate::vm) fn from_async(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let owner = rt.create_promise(PromiseState::Pending);
    match FromAsync::new(rt, this, args) {
        Ok(mut job) => {
            let result = job.pull(rt);
            job.dispatch(rt, owner, result);
        }
        Err(e) => rt.settle_promise(owner, e, true),
    }
    Ok(JsVal::Object(owner))
}

fn resume(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    if let (JsVal::Object(owner), [JsVal::Bool(reject), value, ..]) = (this, args)
        && let Some(mut job) = rt.async_arrays.remove(&owner)
        && let Some((_, phase)) = job.pending.take()
    {
        let result = match phase {
            Phase::Closing(reason) => Err(reason),
            Phase::Mapped if *reject => job.close(rt, value.clone()),
            _ if *reject => Err(value.clone()),
            Phase::Step => job.step(rt, value),
            Phase::Element => job.map_or_write(rt, value.clone()),
            Phase::Mapped => job.write(rt, value.clone()),
        };
        job.dispatch(rt, owner, result);
    }
    Ok(JsVal::Undefined)
}
impl FromAsync {
    fn new(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<Self, JsVal> {
        let map = mapper(rt, args)?;
        let items = args.first().unwrap_or(&JsVal::Undefined);
        let method = rt.get_prop(items, "@@asyncIterator")?;
        let from_sync = method.is_nullish();
        let method = if from_sync {
            rt.get_prop(items, "@@iterator")?
        } else {
            method
        };
        let (source, len) = if method.is_nullish() {
            let obj = match *items {
                JsVal::Object(id) => id,
                _ => rt.box_primitive(items.clone()),
            };
            let len = array::length(rt, &JsVal::Object(obj))?;
            (Source::Indexed(obj, len), Some(len))
        } else {
            (
                Source::Iter(Cursor::using(rt, items, method, from_sync)?),
                None,
            )
        };
        Ok(Self {
            source,
            target: output(rt, this, len)?,
            map,
            receiver: args.get(2).cloned().unwrap_or(JsVal::Undefined),
            index: 0,
            pending: None,
        })
    }
    pub(in crate::vm) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        mark(self.target);
        match &self.source {
            Source::Iter(it) => it.trace(&mut mark),
            Source::Indexed(id, _) => mark(*id),
        }
        if let Some(f) = self.map {
            mark(f)
        }
        if let JsVal::Object(id) = self.receiver {
            mark(id)
        }
        if let Some((id, phase)) = &self.pending {
            mark(*id);
            if let Phase::Closing(JsVal::Object(err)) = phase {
                mark(*err)
            }
        }
    }
    fn dispatch(self, rt: &mut JsRuntime, owner: ObjId, result: Progress) {
        if let Err(e) = result {
            rt.settle_promise(owner, e, true);
        } else if let Some((promise, _)) = self.pending {
            let native = rt.alloc_native_fn("", resume);
            let ok = promise::closure(rt, native, owner, vec![JsVal::Bool(false)], 1);
            let fail = promise::closure(rt, native, owner, vec![JsVal::Bool(true)], 1);
            rt.async_arrays.insert(owner, self);
            rt.attach_reaction(promise, Some(ok), Some(fail), ReactionTarget::Ignore);
        } else {
            rt.settle_promise(owner, JsVal::Object(self.target), false);
        }
    }
    fn pull(&mut self, rt: &mut JsRuntime) -> Progress {
        let (v, phase) = match &mut self.source {
            Source::Iter(it) => {
                let Some(step) = it.call(rt, "next", &[])? else {
                    return Err(rt.throw_str("TypeError: missing next method"));
                };
                (step, Phase::Step)
            }
            Source::Indexed(obj, len) => {
                if self.index >= *len {
                    return self.finish(rt);
                }
                (
                    rt.get_prop(&JsVal::Object(*obj), &self.index.to_string())?,
                    Phase::Element,
                )
            }
        };
        self.pending = Some((rt.promise_resolve_checked(v)?, phase));
        Ok(())
    }
    fn step(&mut self, rt: &mut JsRuntime, step: &JsVal) -> Progress {
        if !matches!(step, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: iterator result must be an object"));
        }
        if rt.get_prop(step, "done")?.to_bool() {
            return self.finish(rt);
        }
        let value = rt.get_prop(step, "value")?;
        self.map_or_write(rt, value)
    }
    fn map_or_write(&mut self, rt: &mut JsRuntime, value: JsVal) -> Progress {
        if self.index >= MAX_ITEMS {
            let error = rt.throw_str("RangeError: array limit exceeded");
            return self.close(rt, error);
        }
        let Some(f) = self.map else {
            return self.write(rt, value);
        };
        let mapped = rt
            .call_function(
                f,
                self.receiver.clone(),
                &[value, JsVal::Number(self.index as f64)],
            )
            .and_then(|v| rt.promise_resolve_checked(v));
        match mapped {
            Ok(p) => {
                self.pending = Some((p, Phase::Mapped));
                Ok(())
            }
            Err(e) => self.close(rt, e),
        }
    }
    fn write(&mut self, rt: &mut JsRuntime, value: JsVal) -> Progress {
        if let Err(e) = create_index(rt, self.target, self.index, value) {
            return self.close(rt, e);
        }
        self.index += 1;
        self.pull(rt)
    }
    fn finish(&self, rt: &mut JsRuntime) -> Progress {
        rt.write_property(
            &JsVal::Object(self.target),
            "length",
            JsVal::Number(self.index as f64),
            true,
            true,
        )
    }
    // AsyncIteratorClose waits for return even when the original failure
    // takes precedence over any exception from the cleanup itself.
    fn close(&mut self, rt: &mut JsRuntime, error: JsVal) -> Progress {
        if let Source::Iter(iter) = &mut self.source
            && let Ok(Some(v)) = iter.call(rt, "return", &[])
            && let Ok(p) = rt.promise_resolve_checked(v)
        {
            self.pending = Some((p, Phase::Closing(error)));
            return Ok(());
        }
        Err(error)
    }
}
