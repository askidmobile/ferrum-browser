//! An asynchronous iterator record. When only Symbol.iterator is present,
//! wrap each step separately as specified by AsyncFromSyncIteratorContinuation.
//! The iterator and captured next method are traced by the owning operation.
use super::{super::*, Record};

#[derive(Clone)]
pub(crate) struct Cursor {
    record: Record,
    from_sync: bool,
}
pub(in crate::vm) fn result(rt: &mut JsRuntime, value: JsVal, done: bool) -> JsVal {
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "value", value);
    rt.set_prop_raw(obj, "done", JsVal::Bool(done));
    JsVal::Object(obj)
}
fn unwrap_result(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    Ok(result(
        rt,
        args.get(1).cloned().unwrap_or(JsVal::Undefined),
        args[0].to_bool(),
    ))
}
fn close_rejected(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(iter) = this else {
        unreachable!()
    };
    let mut record = Record::from_object(iter, JsVal::Undefined);
    record.finish(rt, Err(args.first().cloned().unwrap_or(JsVal::Undefined)))
}
impl Cursor {
    pub(crate) fn get(
        rt: &mut JsRuntime,
        value: &JsVal,
        asynchronous: bool,
    ) -> Result<Self, JsVal> {
        if asynchronous {
            let method = rt.get_prop(value, "@@asyncIterator")?;
            if !method.is_nullish() {
                return Self::using(rt, value, method, false);
            }
        }
        let method = rt.get_prop(value, "@@iterator")?;
        Self::using(rt, value, method, asynchronous)
    }
    pub(in crate::vm) fn using(
        rt: &mut JsRuntime,
        value: &JsVal,
        method: JsVal,
        from_sync: bool,
    ) -> Result<Self, JsVal> {
        Ok(Self {
            record: Record::using_object(rt, value, method)?,
            from_sync,
        })
    }
    pub(crate) fn trace(&self, mark: &mut impl FnMut(ObjId)) {
        self.record.trace(mark);
    }
    pub(crate) fn call(
        &mut self,
        rt: &mut JsRuntime,
        name: &str,
        args: &[JsVal],
    ) -> Result<Option<JsVal>, JsVal> {
        if !self.from_sync {
            return self.invoke(rt, name, args);
        }
        let promise = self
            .convert(rt, name, args)
            .unwrap_or_else(|error| rt.create_promise(PromiseState::Rejected(error)));
        Ok(Some(JsVal::Object(promise)))
    }
    fn invoke(
        &self,
        rt: &mut JsRuntime,
        name: &str,
        args: &[JsVal],
    ) -> Result<Option<JsVal>, JsVal> {
        let (iter, next) = self.record.object_parts();
        let obj = JsVal::Object(iter);
        let method = if name == "next" {
            next.clone()
        } else {
            rt.get_prop(&obj, name)?
        };
        if name != "next" && method.is_nullish() {
            return Ok(None);
        }
        let JsVal::Object(f) = method else {
            return Err(rt.throw_str("TypeError: iterator method is not callable"));
        };
        rt.call_function(f, obj, args).map(Some)
    }
    fn convert(&mut self, rt: &mut JsRuntime, name: &str, args: &[JsVal]) -> Result<ObjId, JsVal> {
        let Some(step) = self.invoke(rt, name, args)? else {
            if name == "throw" {
                self.record.close(rt)?;
                return Err(rt.throw_str("TypeError: the iterator does not have a throw method"));
            }
            let v = result(rt, args.first().cloned().unwrap_or(JsVal::Undefined), true);
            let p = rt.create_promise(PromiseState::Pending);
            rt.settle_promise(p, v, false);
            return Ok(p);
        };
        if !matches!(step, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: iterator result is not an object"));
        }
        let done = rt.get_prop(&step, "done")?.to_bool();
        let value = rt.get_prop(&step, "value")?;
        let close = !done && name != "return";
        let wrapper = match rt.promise_resolve_checked(value) {
            Ok(p) => p,
            Err(e) if close => return self.record.finish(rt, Err(e)),
            Err(e) => return Err(e),
        };
        let (iter, _) = self.record.object_parts();
        let handler = rt.alloc_native_fn("", unwrap_result);
        let fulfill = promise::closure(rt, handler, iter, vec![JsVal::Bool(done)], 1);
        let reject = if close {
            let native = rt.alloc_native_fn("", close_rejected);
            Some(promise::closure(rt, native, iter, vec![], 1))
        } else {
            None
        };
        let p = rt.create_promise(PromiseState::Pending);
        rt.attach_reaction(wrapper, Some(fulfill), reject, ReactionTarget::Promise(p));
        Ok(p)
    }
}
