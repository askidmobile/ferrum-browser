//! Synchronous iterator records. Capture next once, look up return at
//! close time, and do not pull elements past the end of a binding pattern.
use super::*;
mod async_record;
mod properties;
pub(super) use properties::Properties;
mod from_async;
pub(super) mod helpers;
pub(crate) use async_record::Cursor;
pub(super) use async_record::result;
pub(super) use from_async::{FromAsync, from_async};
pub use helpers::IteratorState;

const MAX_ITEMS: usize = 2_000_000;
type ValueResult = Result<JsVal, JsVal>;

#[derive(Clone)]
pub(super) struct Record {
    state: RecordState,
    done: bool,
}

#[derive(Clone)]
enum RecordState {
    Object { iter: ObjId, next: JsVal },
    /// Zero-allocation fast path for unmodified `Array.prototype[Symbol.iterator]`
    /// when `ArrayIterator.prototype.next` is the built-in `array_next`.
    FastArray { source: ObjId, index: usize },
}

impl Record {
    pub(super) fn from_object(iter: ObjId, next: JsVal) -> Self {
        Self {
            state: RecordState::Object { iter, next },
            done: false,
        }
    }
    pub(super) fn get(rt: &mut JsRuntime, value: &JsVal) -> Result<Self, JsVal> {
        let method = rt.get_prop(value, "@@iterator")?;
        Self::using(rt, value, method)
    }
    pub(super) fn using(rt: &mut JsRuntime, value: &JsVal, method: JsVal) -> Result<Self, JsVal> {
        let JsVal::Object(method_id) = method else {
            return Err(rt.throw_str("TypeError: value is not iterable"));
        };
        if method_id == rt.array_values
            && let &JsVal::Object(source) = value
            && array_iterator_next_is_default(rt)
        {
            return Ok(Self {
                state: RecordState::FastArray { source, index: 0 },
                done: false,
            });
        }
        Self::using_object(rt, value, method)
    }
    pub(super) fn using_object(
        rt: &mut JsRuntime,
        value: &JsVal,
        method: JsVal,
    ) -> Result<Self, JsVal> {
        let JsVal::Object(method) = method else {
            return Err(rt.throw_str("TypeError: value is not iterable"));
        };
        let iterator = rt.call_function(method, value.clone(), &[])?;
        let JsVal::Object(iter) = iterator else {
            return Err(rt.throw_str("TypeError: expected iterator object"));
        };
        let next = rt.get_prop(&iterator, "next")?;
        Ok(Self::from_object(iter, next))
    }
    pub(super) fn materialize(&mut self, rt: &mut JsRuntime) -> (ObjId, JsVal) {
        match &self.state {
            RecordState::Object { iter, next } => (*iter, next.clone()),
            RecordState::FastArray { source, index } => {
                let iter = rt.alloc_obj(
                    Some(rt.array_iterator_proto),
                    ObjectKind::ArrayIterator {
                        source: if self.done { None } else { Some(*source) },
                        index: *index,
                        mode: 1,
                    },
                );
                let next = JsVal::Object(rt.array_next);
                self.state = RecordState::Object {
                    iter,
                    next: next.clone(),
                };
                (iter, next)
            }
        }
    }
    pub(super) fn object_parts(&self) -> (ObjId, &JsVal) {
        match &self.state {
            RecordState::Object { iter, next } => (*iter, next),
            RecordState::FastArray { .. } => unreachable!("expected materialized iterator record"),
        }
    }
    // IteratorStepValue marks abrupt next/done/value as done. In particular,
    // a throwing next method must not trigger another user call to return.
    pub(super) fn step(
        &mut self,
        rt: &mut JsRuntime,
        read_value: bool,
    ) -> Result<Option<JsVal>, JsVal> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        rt.check_budget()?;
        let step = match &mut self.state {
            RecordState::FastArray { source, index } => {
                let src = *source;
                let idx = *index;
                let out = array_step_at(rt, src, idx, 1)?;
                if out.is_some() {
                    *index = idx + 1;
                }
                out
            }
            RecordState::Object { iter, next } => {
                let JsVal::Object(next_fn) = *next else {
                    return Err(rt.throw_str("TypeError: iterator.next must be callable"));
                };
                if next_fn == rt.array_next {
                    array_step(rt, *iter)?
                } else {
                    let result = rt.call_function(next_fn, JsVal::Object(*iter), &[])?;
                    if !matches!(result, JsVal::Object(_)) {
                        return Err(rt.throw_str("TypeError: iterator result must be an object"));
                    }
                    if rt.get_prop(&result, "done")?.to_bool() {
                        None
                    } else if read_value {
                        Some(rt.get_prop(&result, "value")?)
                    } else {
                        Some(JsVal::Undefined)
                    }
                }
            }
        };
        self.done = step.is_none();
        Ok(step)
    }
    fn close(&mut self, rt: &mut JsRuntime) -> Result<(), JsVal> {
        if self.done {
            return Ok(());
        }
        let iter = match self.state {
            RecordState::FastArray { .. } => {
                if !array_iterator_has_return(rt) {
                    self.done = true;
                    return Ok(());
                }
                self.materialize(rt).0
            }
            RecordState::Object { iter, .. } => iter,
        };
        self.done = true;
        let iterator = JsVal::Object(iter);
        let method = rt.get_prop(&iterator, "return")?;
        if method.is_nullish() {
            return Ok(());
        }
        let JsVal::Object(method) = method else {
            return Err(rt.throw_str("TypeError: iterator.return must be callable"));
        };
        let result = rt.call_function(method, iterator, &[])?;
        if !matches!(result, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: iterator.return must return an object"));
        }
        Ok(())
    }
    // The original thrown completion wins over any error in return().
    pub(super) fn finish<T>(
        &mut self,
        rt: &mut JsRuntime,
        result: Result<T, JsVal>,
    ) -> Result<T, JsVal> {
        let cleanup = self.close(rt);
        let value = result?;
        cleanup?;
        Ok(value)
    }
    pub(super) fn rest(&mut self, rt: &mut JsRuntime) -> Result<Vec<JsVal>, JsVal> {
        let mut out = Vec::new();
        while let Some(v) = self.step(rt, true)? {
            if out.len() >= MAX_ITEMS {
                let err = rt.throw_str("RangeError: too many iterator values");
                return self.finish(rt, Err(err));
            }
            out.push(v)
        }
        Ok(out)
    }
}

pub(super) fn array_iter(rt: &mut JsRuntime, this: JsVal, mode: u8) -> ValueResult {
    if this.is_nullish() {
        return Err(rt.throw_str("TypeError: expected array-like receiver"));
    }
    let JsVal::Object(id) = primitives::object(rt, JsVal::Undefined, &[this])? else {
        unreachable!()
    };
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.array_iterator_proto),
        ObjectKind::ArrayIterator {
            source: Some(id),
            index: 0,
            mode,
        },
    )))
}
#[inline]
fn array_iterator_next_is_default(rt: &JsRuntime) -> bool {
    rt.heap[rt.array_iterator_proto.0]
        .props
        .get("next")
        .is_some_and(|slot| {
            !slot.accessor && matches!(slot.value, JsVal::Object(id) if id == rt.array_next)
        })
}

fn array_iterator_has_return(rt: &JsRuntime) -> bool {
    let mut cur = Some(rt.array_iterator_proto);
    for _ in 0..64 {
        let Some(id) = cur else {
            return false;
        };
        let obj = &rt.heap[id.0];
        if matches!(obj.kind, ObjectKind::Proxy { .. } | ObjectKind::RevokedProxy { .. })
            || obj.props.contains_key("return")
        {
            return true;
        }
        cur = obj.proto();
    }
    true
}

fn array_step_at(
    rt: &mut JsRuntime,
    source: ObjId,
    index: usize,
    mode: u8,
) -> Result<Option<JsVal>, JsVal> {
    let obj = JsVal::Object(source);
    let len = match &rt.heap[source.0].kind {
        ObjectKind::Array(items) => items.len().max(rt.heap[source.0].sparse_len() as usize),
        ObjectKind::TypedArray { .. } => {
            rt.typed_info(source)
                .ok_or_else(|| rt.throw_str("TypeError: out-of-bounds typed array"))?
                .3
        }
        _ => {
            let n = rt.get_prop(&obj, "length")?;
            rt.number_checked(&n)?.clamp(0., 9007199254740991.) as usize
        }
    };
    if index >= len {
        return Ok(None);
    }
    let key = JsVal::Number(index as f64);
    if mode == 0 {
        return Ok(Some(key));
    }
    let o = &rt.heap[source.0];
    let v = if let ObjectKind::Array(a) = &o.kind
        && o.props.is_empty()
        && !o.has_holes()
        && index < a.len()
    {
        a.get(index).unwrap()
    } else {
        rt.get_prop(&obj, &index.to_string())?
    };
    Ok(Some(if mode == 1 {
        v
    } else {
        JsVal::Object(rt.alloc_array(vec![key, v]))
    }))
}

fn array_step(rt: &mut JsRuntime, id: ObjId) -> Result<Option<JsVal>, JsVal> {
    let ObjectKind::ArrayIterator {
        source,
        index,
        mode,
    } = rt.heap[id.0].kind
    else {
        return Err(rt.throw_str("TypeError: expected an array iterator"));
    };
    let Some(source) = source else {
        return Ok(None);
    };
    let obj = JsVal::Object(source);
    let len = match &rt.heap[source.0].kind {
        ObjectKind::Array(items) => items.len().max(rt.heap[source.0].sparse_len() as usize),
        ObjectKind::TypedArray { .. } => {
            rt.typed_info(source)
                .ok_or_else(|| rt.throw_str("TypeError: out-of-bounds typed array"))?
                .3
        }
        _ => {
            let n = rt.get_prop(&obj, "length")?;
            rt.number_checked(&n)?.clamp(0., 9007199254740991.) as usize
        }
    };
    if index >= len {
        rt.heap[id.0].kind = ObjectKind::ArrayIterator {
            source: None,
            index,
            mode,
        };
        return Ok(None);
    }
    rt.heap[id.0].kind = ObjectKind::ArrayIterator {
        source: Some(source),
        index: index + 1,
        mode,
    };
    let key = JsVal::Number(index as f64);
    if mode == 0 {
        return Ok(Some(key));
    }
    let o = &rt.heap[source.0];
    let v = if let ObjectKind::Array(a) = &o.kind
        && o.props.is_empty()
        && !o.has_holes()
        && index<a.len()
    {
        a.get(index).unwrap()
    } else {
        rt.get_prop(&obj, &index.to_string())?
    };
    Ok(Some(if mode == 1 {
        v
    } else {
        JsVal::Object(rt.alloc_array(vec![key, v]))
    }))
}

pub(super) fn install(rt: &mut JsRuntime) {
    let it = rt.alloc_obj(Some(rt.iterator_prototype()), ObjectKind::Ordinary);
    rt.array_iterator_proto = it;
    rt.set_hidden(it, "@@toStringTag", JsVal::str("Array Iterator"));
    let next = rt.alloc_native_fn("next", |rt, this, _| {
        let JsVal::Object(id) = this else {
            return Err(rt.throw_str("TypeError: expected an array iterator"));
        };
        let step = array_step(rt, id)?;
        let result = rt.alloc_plain_obj();
        let done = step.is_none();
        rt.set_prop_raw(result, "value", step.unwrap_or(JsVal::Undefined));
        rt.set_prop_raw(result, "done", JsVal::Bool(done));
        Ok(JsVal::Object(result))
    });
    rt.heap[next.0].constructible = false;
    rt.array_next = next;
    rt.set_hidden(it, "next", JsVal::Object(next));
    let proto = rt.array_proto;
    rt.set_native_method(proto, "keys", |rt, t, _| array_iter(rt, t, 0));
    rt.set_native_method(proto, "entries", |rt, t, _| array_iter(rt, t, 2));
    rt.set_native_method(proto, "values", |rt, t, _| array_iter(rt, t, 1));
    let values = rt.heap[proto.0].props["values"].value.clone();
    if let JsVal::Object(id) = values {
        rt.array_values = id;
    }
    rt.set_hidden(proto, "@@iterator", values);
}

impl JsRuntime {
    pub(crate) fn iterator_prototype(&self) -> ObjId {
        self.dom_interfaces["%Iterator.prototype%"]
    }

    /// StringListFromIterable validates each value before requesting the next.
    pub(crate) fn collect_string_list(&mut self, v: &JsVal) -> Result<Vec<JsVal>, JsVal> {
        let mut iter = Record::get(self, v)?;
        let mut out = Vec::new();
        let mut bytes = 0;
        while let Some(value) = iter.step(self, true)? {
            let JsVal::Str(text) = &value else {
                let error = self.throw_str("TypeError: expected a list of strings");
                return iter.finish(self, Err(error));
            };
            bytes += text.len() + 32;
            if bytes > 16 * 1024 * 1024 {
                let error = self.throw_str("RangeError: list is too long");
                return iter.finish(self, Err(error));
            }
            out.push(value)
        }
        Ok(out)
    }
    pub(crate) fn collect_iterated(&mut self, v: &JsVal) -> Result<Vec<JsVal>, JsVal> {
        Record::get(self, v)?.rest(self)
    }
    /// Convert iterable values one at a time, closing the iterator on failure.
    pub(crate) fn collect_iterated_with<T>(
        &mut self,
        v: &JsVal,
        mut convert: impl FnMut(&mut JsRuntime, JsVal) -> Result<T, JsVal>,
    ) -> Result<Vec<T>, JsVal> {
        let mut iter = Record::get(self, v)?;
        let mut out = Vec::new();
        while let Some(value) = iter.step(self, true)? {
            if out.len() >= MAX_ITEMS {
                let error = self.throw_str("RangeError: too many iterator values");
                return iter.finish(self, Err(error));
            }
            match convert(self, value) {
                Ok(item) => out.push(item),
                Err(error) => return iter.finish(self, Err(error)),
            }
        }
        Ok(out)
    }

    /// Apply, array copy operations and array-like conversions index
    /// elements, even if a script has installed a custom iterator.
    pub(super) fn array_like(&mut self, v: &JsVal) -> Result<Vec<JsVal>, JsVal> {
        if let JsVal::Object(id) = v {
            let o = &self.heap[id.0];
            if let ObjectKind::Array(items) = &o.kind
                && !o.has_holes() && o.sparse_len() == 0
                && !o.props.iter().any(|(k, _)| array::index(k).is_some())
            {
                return Ok(items.to_vec());
            }
        }
        let len = array::length(self, v)?;
        (0..len).map(|i| self.get_prop(v, &i.to_string())).collect()
    }
    pub(super) fn bind_array(
        &mut self,
        env: EnvId,
        elems: &[Option<(BindingPattern, Option<JsExpr>)>],
        rest: Option<&BindingPattern>,
        val: &JsVal,
        kind: Option<VarKind>,
        this: &JsVal,
    ) -> Result<(), JsVal> {
        let mut iter = Record::get(self, val)?;
        let result = (|| {
            for slot in elems {
                let Some((pattern,def))=slot else {
                    iter.step(self,false)?;
                    continue;
                };
                let target=self.destination(env,pattern,kind,this)?;
                let mut item=iter.step(self,true)?.unwrap_or(JsVal::Undefined);
                if matches!(item,JsVal::Undefined) && let Some(expr)=def {
                    item=self.binding_init(expr,pattern,env,this)?;
                }
                self.put_destination(env,target,item,kind,this)?;
            }
            if let Some(pattern)=rest {
                let target=self.destination(env,pattern,kind,this)?;
                let values=iter.rest(self)?;
                let arr=JsVal::Object(self.alloc_array(values));
                self.put_destination(env,target,arr,kind,this)?;
            }
            Ok(())
        })();
        iter.finish(self, result)
    }
}

fn create_index(rt: &mut JsRuntime, target: ObjId, key: usize, value: JsVal) -> Result<(), JsVal> {
    let o = &rt.heap[target.0];
    if o.extensible
        && !o.sealed_elements
        && !o.length_readonly
        && o.props.is_empty()
        && matches!(o.kind, ObjectKind::Array(_))
    {
        array::set_index(rt, target, &key.to_string(), &value)?;
        return Ok(());
    }
    let d = rt.alloc_obj(None, ObjectKind::Ordinary);
    rt.set_prop_raw(d, "value", value);
    for property in ["configurable", "writable", "enumerable"] {
        rt.set_prop_raw(d, property, JsVal::Bool(true))
    }
    rt.define_own_property_from_desc(target, &key.to_string(), d)
}

fn output(rt: &mut JsRuntime, this: JsVal, len: Option<usize>) -> Result<ObjId, JsVal> {
    let obj = if let JsVal::Object(id) = this
        && rt.is_constructor(id)
    {
        let n = [JsVal::Number(len.unwrap_or_default() as f64)];
        rt.construct_object(id, if len.is_some() { &n } else { &[] })?
    } else {
        JsVal::Object(rt.alloc_array(Vec::new()))
    };
    let JsVal::Object(target) = obj else {
        return Err(rt.throw_str("TypeError: invalid array constructor"));
    };
    Ok(target)
}

fn mapper(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Option<ObjId>, JsVal> {
    let map = match args.get(1) {
        None | Some(JsVal::Undefined) => None,
        Some(&JsVal::Object(id)) if rt.is_callable(id) => Some(id),
        _ => return Err(rt.throw_str("TypeError: map function must be callable")),
    };
    Ok(map)
}

pub(super) fn from(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let map = mapper(rt, args)?;
    let src = args.first().unwrap_or(&JsVal::Undefined);
    let method = rt.get_prop(src, "@@iterator")?;
    if !method.is_nullish() && !matches!(method,JsVal::Object(id) if rt.is_callable(id)) {
        return Err(rt.throw_str("TypeError: invalid iterator method"));
    }
    let len = if method.is_nullish() {
        Some(array::length(rt, src)?)
    } else {
        None
    };
    let target = output(rt, this, len)?;
    let mut iter = if len.is_none() {
        Some(Record::using(rt, src, method)?)
    } else {
        None
    };
    let mut i = 0;
    loop {
        let v = if let Some(it) = &mut iter {
            let Some(item) = it.step(rt, true)? else {
                break;
            };
            item
        } else if i < len.unwrap() {
            rt.get_prop(src, &i.to_string())?
        } else {
            break;
        };
        let result = (|| {
            if i >= MAX_ITEMS {
                return Err(rt.throw_str("RangeError: array limit exceeded"));
            }
            let value = if let Some(f) = map {
                rt.call_function(
                    f,
                    args.get(2).cloned().unwrap_or(JsVal::Undefined),
                    &[v, JsVal::Number(i as f64)],
                )?
            } else {
                v
            };
            create_index(rt, target, i, value)
        })();
        if let Err(err) = result {
            return match &mut iter {
                Some(it) => it.finish(rt, Err(err)),
                None => Err(err),
            };
        }
        i += 1;
    }
    let obj = JsVal::Object(target);
    rt.write_property(&obj, "length", JsVal::Number(i as f64), true, true)?;
    Ok(obj)
}

/// Pull an entry only when the preceding callback has completed. An
/// abrupt handler closes the iterator and keeps the original exception.
pub(super) fn each(
    rt: &mut JsRuntime,
    iterable: &JsVal,
    mut next: impl FnMut(&mut JsRuntime, JsVal, usize) -> Result<(), JsVal>,
) -> Result<(), JsVal> {
    let mut iter = Record::get(rt, iterable)?;
    let mut count = 0;
    while let Some(v) = iter.step(rt, true)? {
        if count >= MAX_ITEMS {
            let e = rt.throw_str("RangeError: too many iterator items");
            return iter.finish(rt, Err(e));
        }
        if let Err(e) = next(rt, v, count) {
            return iter.finish(rt, Err(e));
        }
        count += 1;
    }
    Ok(())
}
