//! ArrayBuffer identity and live bounds. A view records its original
//! offset and either a fixed byte count or an auto length. Shrinking can
//! make it unusable temporarily. Growing the buffer restores that view,
//! but never restores discarded bytes.
use super::binary::{MAX_BYTES, Storage, allocate_bytes, bounds, index};
use super::*;

#[derive(Clone, Default)]
pub(crate) struct Limits {
    pub(crate) maximum: Option<usize>,
    pub(crate) detached: bool,
    pub(crate) immutable: bool,
    pub(crate) wasm_detached: Option<Rc<std::cell::Cell<bool>>>,
}

pub(super) type Registry = HashMap<ObjId, Limits>;

impl JsRuntime {
    pub(crate) fn buffer_limits(&self, b: &Storage) -> Limits {
        let mut limits = self
            .buffer_objects
            .get(&b.key())
            .and_then(|id| self.buffer_limits.get(id))
            .cloned()
            .unwrap_or_default();
        limits.detached |= limits.wasm_detached.as_ref().is_some_and(|flag| flag.get());
        limits
    }

    pub(crate) fn mark_immutable(&mut self, id: ObjId) {
        self.buffer_limits.entry(id).or_default().immutable = true;
    }

    pub(crate) fn immutable(&self, b: &Storage) -> bool {
        self.buffer_objects
            .get(&b.key())
            .and_then(|id| self.buffer_limits.get(id))
            .is_some_and(|m| m.immutable)
    }

    pub(crate) fn require_mutable(&mut self, b: &Storage) -> Result<(), JsVal> {
        if self.immutable(b) {
            Err(self.throw_str("TypeError: immutable ArrayBuffer"))
        } else {
            Ok(())
        }
    }

    pub(crate) fn register_buffer(&mut self, b: Storage, maximum: Option<usize>) -> ObjId {
        let id = self.alloc_obj(None, ObjectKind::ArrayBuffer(b));
        if let Some(max) = maximum {
            self.buffer_limits.entry(id).or_default().maximum = Some(max);
        }
        id
    }

    pub(crate) fn transferable(&self, id: ObjId) -> bool {
        matches!(&self.heap[id.0].kind, ObjectKind::ArrayBuffer(b) if !b.is_shared())
            && self
                .buffer_limits
                .get(&id)
                .is_none_or(|p| !p.detached && !p.immutable && p.wasm_detached.is_none())
    }

    /// Detach a transferable ArrayBuffer on behalf of the embedding host.
    /// WebAssembly-owned memory cannot be detached by this operation.
    pub fn detach_array_buffer(&mut self, id: ObjId) -> bool {
        if id.0 >= self.heap.len() {
            return false;
        }
        if let ObjectKind::ArrayBuffer(b) = &self.heap[id.0].kind
            && self.buffer_limits(b).detached
        {
            return true;
        }
        self.take_buffer(id).is_some()
    }

    pub(crate) fn take_buffer(&mut self, id: ObjId) -> Option<Vec<u8>> {
        if !self.transferable(id) {
            return None;
        }
        let ObjectKind::ArrayBuffer(b) = &self.heap[id.0].kind else {
            return None;
        };
        let data = std::mem::take(&mut *b.local_mut());
        self.buffer_limits.entry(id).or_default().detached = true;
        Some(data)
    }

    #[inline]
    pub(crate) fn view_bytes(&self, view: &BufferView) -> Option<usize> {
        let len = view.buffer.len();
        if len == 0 && self.buffer_limits(&view.buffer).detached {
            return None;
        }
        let available = len.checked_sub(view.byte_offset)?;
        let count = view.byte_length.unwrap_or(available);
        (count <= available).then_some(count)
    }

    #[inline]
    pub(crate) fn typed_info(&self, id: ObjId) -> Option<(TypedKind, Storage, usize, usize)> {
        let ObjectKind::TypedArray { kind, view } = &self.heap[id.0].kind else {
            return None;
        };
        let len = self.view_bytes(view)? / kind.bytes_per_element();
        Some((*kind, view.buffer.clone(), view.byte_offset, len))
    }

    pub(super) fn species_constructor(&mut self, source: &JsVal) -> Result<Option<ObjId>, JsVal> {
        let ctor = self.get_prop(source, "constructor")?;
        if matches!(ctor, JsVal::Undefined) {
            return Ok(None);
        }
        if !matches!(ctor, JsVal::Object(_)) {
            return Err(self.throw_str("TypeError: expected object constructor"));
        }
        match self.get_prop(&ctor, "@@species")? {
            JsVal::Undefined | JsVal::Null => Ok(None),
            JsVal::Object(id) if self.is_constructor(id) => Ok(Some(id)),
            _ => Err(self.throw_str("TypeError: invalid species constructor")),
        }
    }
}

fn buffer(rt: &mut JsRuntime, value: &JsVal) -> Result<(ObjId, Storage), JsVal> {
    if let &JsVal::Object(id) = value
        && let ObjectKind::ArrayBuffer(b) = &rt.heap[id.0].kind
        && !b.is_shared()
    {
        return Ok((id, b.clone()));
    }
    Err(rt.throw_str("TypeError: expected an ArrayBuffer"))
}
fn attached(rt: &mut JsRuntime, b: &Storage) -> Result<(), JsVal> {
    if rt.buffer_limits(b).detached {
        return Err(rt.throw_str("TypeError: detached ArrayBuffer"));
    }
    Ok(())
}

fn create(rt: &mut JsRuntime, target: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    allocate(rt, target, args, false)
}
fn allocate(
    rt: &mut JsRuntime,
    target: JsVal,
    args: &[JsVal],
    shared: bool,
) -> Result<JsVal, JsVal> {
    let n = index(rt, args.first(), 9_007_199_254_740_991u64 as usize)?;
    let maximum = if let Some(opts @ JsVal::Object(_)) = args.get(1) {
        let v = rt.get_prop(opts, "maxByteLength")?;
        if matches!(v, JsVal::Undefined) {
            None
        } else {
            Some(index(rt, Some(&v), MAX_BYTES)?)
        }
    } else {
        None
    };
    if maximum.is_some_and(|max| n > max) {
        return Err(rt.throw_str("RangeError: initial length exceeds maxByteLength"));
    }
    let proto = if matches!(target, JsVal::Object(_))
        && let JsVal::Object(p) = rt.get_prop(&target, "prototype")?
    {
        p
    } else {
        rt.dom_interfaces[if shared {
            "SharedArrayBuffer"
        } else {
            "ArrayBuffer"
        }]
    };
    let b = if shared {
        let max = maximum.unwrap_or(n);
        if max > MAX_BYTES {
            return Err(rt.throw_str("RangeError: SharedArrayBuffer size limit"));
        }
        Storage::shared(n, max)
            .ok_or_else(|| rt.throw_str("RangeError: SharedArrayBuffer allocation failed"))?
    } else {
        allocate_bytes(rt, n)?.into()
    };
    let id = rt.register_buffer(b, maximum);
    rt.heap[id.0].proto = Some(proto);
    Ok(JsVal::Object(id))
}

fn resize(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (_, b) = buffer(rt, &this)?;
    let Some(max) = rt.buffer_limits(&b).maximum else {
        return Err(rt.throw_str("TypeError: fixed length ArrayBuffer"));
    };
    let n = index(rt, args.first(), 9_007_199_254_740_991u64 as usize)?;
    attached(rt, &b)?;
    if n > max {
        return Err(rt.throw_str("RangeError: ArrayBuffer exceeds maxByteLength"));
    }
    let mut data = b.local_mut();
    let extra = n.saturating_sub(data.len());
    if data.try_reserve_exact(extra).is_err() {
        return Err(rt.throw_str("RangeError: ArrayBuffer allocation failed"));
    }
    data.resize(n, 0);
    Ok(JsVal::Undefined)
}

fn transfer(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], fixed: bool) -> Result<JsVal, JsVal> {
    let (id, b) = buffer(rt, &this)?;
    let n = if let Some(v) = args.first().filter(|v| !matches!(v, JsVal::Undefined)) {
        index(rt, Some(v), 9_007_199_254_740_991u64 as usize)?
    } else {
        b.len()
    };
    if !rt.transferable(id) {
        return Err(rt.throw_str("TypeError: ArrayBuffer is not transferable"));
    }
    let maximum = if fixed {
        None
    } else {
        rt.buffer_limits(&b).maximum
    };
    if n > maximum.unwrap_or(MAX_BYTES) {
        return Err(rt.throw_str("RangeError: transfer length is too large"));
    }
    // Reserve before detaching, so allocation failure leaves the source live.
    let extra = n.saturating_sub(b.len());
    if b.local_mut().try_reserve_exact(extra).is_err() {
        return Err(rt.throw_str("RangeError: ArrayBuffer allocation failed"));
    }
    let Some(mut data) = rt.take_buffer(id) else {
        return Err(rt.throw_str("TypeError: detached ArrayBuffer"));
    };
    data.resize(n, 0);
    Ok(JsVal::Object(rt.register_buffer(data.into(), maximum)))
}

fn slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (source, b) = buffer(rt, &this)?;
    attached(rt, &b)?;
    let n = b.len();
    let range = bounds(rt, args, n)?;
    let out = if let Some(c) = rt.species_constructor(&this)? {
        rt.construct_object(c, &[JsVal::Number(range.len() as f64)])?
    } else {
        create(rt, JsVal::Undefined, &[JsVal::Number(range.len() as f64)])?
    };
    let (dest, result) = buffer(rt, &out)?;
    attached(rt, &result)?;
    rt.require_mutable(&result)?;
    if source == dest || result.len() < range.len() {
        return Err(rt.throw_str("TypeError: invalid ArrayBuffer species result"));
    }
    attached(rt, &b)?;
    // The source might have shrunk in a getter or a constructor.
    let src = b.borrow();
    if range.start < src.len() {
        let bytes = &src[range.start..range.end.min(src.len())];
        result.local_mut()[..bytes.len()].copy_from_slice(bytes);
    }
    Ok(out)
}
fn immutable_slice(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (_, b) = buffer(rt, &t)?;
    attached(rt, &b)?;
    let len = b.len();
    let start = super::binary::relative(rt, args.first(), len, 0)?;
    let end = super::binary::relative(rt, args.get(1), len, len)?;
    attached(rt, &b)?;
    if end > b.len() {
        return Err(rt.throw_str("RangeError: source buffer shrank during slice"));
    }
    let mut out = allocate_bytes(rt, end.saturating_sub(start))?;
    if start < end {
        out.copy_from_slice(&b.borrow()[start..end])
    }
    let id = rt.register_buffer(out.into(), None);
    rt.mark_immutable(id);
    Ok(JsVal::Object(id))
}

pub(super) fn install(rt: &mut JsRuntime) -> ObjId {
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("ArrayBuffer", proto);
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("ArrayBuffer"));
    rt.native_getter(proto, "byteLength", "get byteLength", |rt, t, _| {
        let (_, b) = buffer(rt, &t)?;
        Ok(JsVal::Number(b.len() as f64))
    });
    rt.native_getter(proto, "maxByteLength", "get maxByteLength", |rt, t, _| {
        let (_, b) = buffer(rt, &t)?;
        let limits = rt.buffer_limits(&b);
        let max = if limits.detached {
            0
        } else {
            limits.maximum.unwrap_or_else(|| b.len())
        };
        Ok(JsVal::Number(max as f64))
    });
    rt.native_getter(proto, "detached", "get detached", |rt, t, _| {
        let (_, b) = buffer(rt, &t)?;
        Ok(JsVal::Bool(rt.buffer_limits(&b).detached))
    });
    rt.native_getter(proto, "resizable", "get resizable", |rt, t, _| {
        let (_, b) = buffer(rt, &t)?;
        Ok(JsVal::Bool(rt.buffer_limits(&b).maximum.is_some()))
    });
    rt.native_getter(proto, "immutable", "get immutable", |rt, t, _| {
        let (_, b) = buffer(rt, &t)?;
        Ok(JsVal::Bool(rt.immutable(&b)))
    });
    rt.set_native_method(proto, "sliceToImmutable", immutable_slice);
    if let JsVal::Object(f) = rt.heap[proto.0].props["sliceToImmutable"].value {
        rt.heap[f.0].native_length = 2;
    }
    rt.set_native_method(proto, "transferToImmutable", |rt, t, a| {
        let result = transfer(rt, t, a, true)?;
        if let JsVal::Object(id) = result {
            rt.mark_immutable(id)
        }
        Ok(result)
    });
    rt.set_native_method(proto, "resize", resize);
    rt.set_native_method(proto, "slice", slice);
    rt.set_native_method(proto, "transfer", |rt, t, a| transfer(rt, t, a, false));
    rt.set_native_method(proto, "transferToFixedLength", |rt, t, a| {
        transfer(rt, t, a, true)
    });
    let ctor = rt.alloc_native_fn("ArrayBuffer", create);
    rt.set_hidden(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_native_method(ctor,"isView",|rt,_,args|Ok(JsVal::Bool(matches!(args.first(),Some(JsVal::Object(id)) if matches!(rt.heap[id.0].kind,ObjectKind::TypedArray{..}|ObjectKind::DataView{..})))));
    rt.set_global("ArrayBuffer", JsVal::Object(ctor));
    ctor
}

fn shared(rt: &mut JsRuntime, this: &JsVal) -> Result<Storage, JsVal> {
    if let JsVal::Object(id) = *this
        && let ObjectKind::ArrayBuffer(b) = &rt.heap[id.0].kind
        && b.is_shared()
    {
        return Ok(b.clone());
    }
    Err(rt.throw_str("TypeError: expected a SharedArrayBuffer"))
}

fn grow(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let b = shared(rt, &this)?;
    let Some(max) = rt.buffer_limits(&b).maximum else {
        return Err(rt.throw_str("TypeError: SharedArrayBuffer is not growable"));
    };
    let n = index(rt, args.first(), max)?;
    // Compare-and-exchange rechecks concurrent growth after coercion.
    if !b.block().unwrap().grow(n) {
        return Err(rt.throw_str("RangeError: cannot shrink a SharedArrayBuffer"));
    }
    Ok(JsVal::Undefined)
}

fn shared_slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let b = shared(rt, &this)?;
    let len = b.len();
    let range = bounds(rt, args, len)?;
    let length = [JsVal::Number(range.len() as f64)];
    let out = if let Some(c) = rt.species_constructor(&this)? {
        rt.construct_object(c, &length)?
    } else {
        allocate(rt, JsVal::Undefined, &length, true)?
    };
    let target = shared(rt, &out)?;
    if target.aliases(&b) || target.len() < range.len() {
        return Err(rt.throw_str("TypeError: invalid SharedArrayBuffer species result"));
    }
    let data = b.copy(range);
    target.write(0, &data);
    Ok(out)
}
pub(super) fn install_shared(rt: &mut JsRuntime) {
    let p = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("SharedArrayBuffer", p);
    rt.set_hidden(p, "@@toStringTag", JsVal::str("SharedArrayBuffer"));
    rt.native_getter(p, "byteLength", "get byteLength", |rt, t, _| {
        let data = shared(rt, &t)?;
        Ok(JsVal::Number(data.len() as f64))
    });
    rt.native_getter(p, "maxByteLength", "get maxByteLength", |rt, t, _| {
        let data = shared(rt, &t)?;
        let len = rt
            .buffer_limits(&data)
            .maximum
            .unwrap_or_else(|| data.len());
        Ok(JsVal::Number(len as f64))
    });
    rt.native_getter(p, "growable", "get growable", |rt, t, _| {
        let data = shared(rt, &t)?;
        Ok(JsVal::Bool(rt.buffer_limits(&data).maximum.is_some()))
    });
    rt.set_native_method(p, "grow", grow);
    rt.set_native_method(p, "slice", shared_slice);
    let c = rt.alloc_native_fn("SharedArrayBuffer", |rt, t, a| allocate(rt, t, a, true));
    rt.set_hidden(c, "prototype", JsVal::Object(p));
    rt.set_hidden(p, "constructor", JsVal::Object(c));
    rt.native_getter(c, "@@species", "get [Symbol.species]", |_, t, _| Ok(t));
    if rt.workers.isolated {
        rt.set_global("SharedArrayBuffer", JsVal::Object(c));
    }
}
