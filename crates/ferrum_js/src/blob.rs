//! Immutable byte ranges for the File API. A slice retains its backing
//! bytes. ArrayBuffer and Uint8Array reads always return a separate copy.
use crate::{
    JsRuntime, JsVal, ObjId,
    events::prototype,
    value::{ObjectKind, PromiseState, TypedKind},
};
use std::rc::Rc;

pub(crate) const MAX_BODY: usize = 64 * 1024 * 1024;
type ResultVal = Result<JsVal, JsVal>;
#[derive(Clone)]
pub struct Blob {
    data: Rc<Vec<u8>>,
    range: std::ops::Range<usize>,
    pub(crate) mime: String,
    pub(crate) file: Option<(String, i64)>,
}
impl Blob {
    pub(crate) fn new(bytes: Vec<u8>, mime: &str) -> Self {
        let range = 0..bytes.len();
        Self {
            data: Rc::new(bytes),
            range,
            mime: media_type(mime),
            file: None,
        }
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data[self.range.clone()]
    }
    pub(crate) fn kind(&self) -> &'static str {
        if self.file.is_some() { "File" } else { "Blob" }
    }
    pub(crate) fn get(&self, key: &str) -> Option<JsVal> {
        match key {
            "type" => Some(JsVal::str(&self.mime)),
            "size" => Some(JsVal::Number(self.range.len() as f64)),
            "name" => self.file.as_ref().map(|f| JsVal::str(&f.0)),
            "lastModified" => self.file.as_ref().map(|f| JsVal::Number(f.1 as f64)),
            "webkitRelativePath" if self.file.is_some() => Some(JsVal::str("")),
            _ => None,
        }
    }
    pub(crate) fn into_value(self, rt: &mut JsRuntime) -> JsVal {
        let proto = prototype(rt, self.kind()).unwrap_or(rt.object_proto);
        JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::Blob(Rc::new(self))))
    }
}
fn media_type(s: &str) -> String {
    if s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        s.to_ascii_lowercase()
    } else {
        String::new()
    }
}
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub(crate) fn read(rt: &JsRuntime, val: &JsVal) -> Option<Rc<Blob>> {
    if let &JsVal::Object(o) = val
        && let ObjectKind::Blob(b) = &rt.heap[o.0].kind
    {
        Some(b.clone())
    } else {
        None
    }
}
pub(crate) fn form_value(rt: &mut JsRuntime, value: &JsVal, name: Option<&JsVal>) -> ResultVal {
    if let Some(blob) = read(rt, value) {
        if name.is_none() && blob.file.is_some() {
            return Ok(value.clone());
        }
        let name = name
            .map(|v| rt.val_to_string(v))
            .unwrap_or_else(|| "blob".into());
        let mut file = (*blob).clone();
        file.file = Some((name, blob.file.as_ref().map(|f| f.1).unwrap_or_else(now)));
        return Ok(file.into_value(rt));
    }
    if name.is_some() {
        return Err(rt.throw_str("TypeError: A filename requires a Blob"));
    }
    Ok(JsVal::str(rt.val_to_string(value)))
}
pub(crate) fn extend(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), &'static str> {
    if out.len().saturating_add(bytes.len()) > MAX_BODY {
        return Err("RangeError: Body exceeds the size limit");
    }
    out.try_reserve(bytes.len())
        .map_err(|_| "RangeError: Cannot allocate byte buffer")?;
    out.extend_from_slice(bytes);
    Ok(())
}
fn construct(rt: &mut JsRuntime, args: &[JsVal], file: bool) -> ResultVal {
    if file && args.len() < 2 {
        return Err(rt.throw_str("TypeError: File requires parts and a name"));
    }
    let mut data = Vec::new();
    if let Some(parts) = args
        .first()
        .filter(|v| file || !matches!(v, JsVal::Undefined))
    {
        if !matches!(parts, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: Expected a sequence of Blob parts"));
        }
        for item in rt.iterable_to_vec(parts)? {
            let result = if let Some(b) = read(rt, &item) {
                extend(&mut data, b.bytes())
            } else if let Some(b) = rt.extract_buffer_source(&item) {
                extend(&mut data, &b)
            } else {
                extend(&mut data, rt.val_to_string(&item).as_bytes())
            };
            result.map_err(|e| rt.throw_str(e))?;
        }
    }
    let name = file.then(|| rt.val_to_string(&args[1]));
    let mut mime = String::new();
    let mut last_modified = now();
    if let Some(opts @ JsVal::Object(_)) = args.get(1 + usize::from(file)) {
        let ty = rt.get_prop(opts, "type")?;
        if !matches!(ty, JsVal::Undefined) {
            mime = rt.val_to_string(&ty)
        }
        if file {
            let m = rt.get_prop(opts, "lastModified")?;
            if !matches!(m, JsVal::Undefined) {
                last_modified = m.to_number() as i64;
            }
        }
    }
    let mut blob = Blob::new(data, &mime);
    blob.file = name.map(|name| (name, last_modified));
    Ok(blob.into_value(rt))
}
fn slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let receiver_realm = match &this {
        JsVal::Object(o) => rt.heap[o.0].realm,
        _ => rt.realms.current,
    };
    let blob = read(rt, &this).ok_or_else(|| rt.throw_str("TypeError: Expected Blob"))?;
    let len = blob.range.len();
    let relative = |v: Option<&JsVal>, default: usize| {
        let Some(n) = v
            .filter(|v| !matches!(v, JsVal::Undefined))
            .map(|v| v.to_number() as i64)
        else {
            return default;
        };
        if n < 0 {
            len.saturating_sub(n.unsigned_abs() as usize)
        } else {
            (n as usize).min(len)
        }
    };
    let begin = relative(args.first(), 0);
    let end = relative(args.get(1), len).max(begin);
    let mime = args
        .get(2)
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(|v| media_type(&rt.val_to_string(v)))
        .unwrap_or_default();
    let sliced = Blob {
        data: blob.data.clone(),
        range: (blob.range.start + begin)..(blob.range.start + end),
        file: None,
        mime,
    };
    Ok(rt.with_realm(receiver_realm, |rt| sliced.into_value(rt)))
}
pub(crate) fn buffer(rt: &mut JsRuntime, bytes: Vec<u8>) -> JsVal {
    let proto = prototype(rt, "ArrayBuffer").unwrap_or(rt.object_proto);
    JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::ArrayBuffer(bytes.into())))
}
pub(crate) fn uint8(rt: &mut JsRuntime, bytes: Vec<u8>) -> JsVal {
    let proto = prototype(rt, "Uint8Array").unwrap_or(rt.typed_array_proto);
    JsVal::Object(rt.alloc_obj(
        Some(proto),
        ObjectKind::TypedArray {
            kind: TypedKind::Uint8,
            view: crate::value::BufferView::fixed(bytes),
        },
    ))
}
pub(crate) fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned()
}
pub(crate) fn promise(rt: &mut JsRuntime, result: ResultVal) -> ResultVal {
    let state = match result {
        Ok(v) => PromiseState::Fulfilled(v),
        Err(e) => PromiseState::Rejected(e),
    };
    Ok(JsVal::Object(rt.create_promise(state)))
}
fn convert(rt: &mut JsRuntime, this: JsVal, mode: &str) -> ResultVal {
    let receiver_realm = match &this {
        JsVal::Object(o) => rt.heap[o.0].realm,
        _ => rt.realms.current,
    };
    let blob = read(rt, &this).ok_or_else(|| rt.throw_str("TypeError: Expected Blob"))?;
    let value = rt.with_realm(receiver_realm, |rt| match mode {
        "text" => JsVal::str(text(blob.bytes())),
        "bytes" => uint8(rt, blob.bytes().to_vec()),
        _ => buffer(rt, blob.bytes().to_vec()),
    });
    promise(rt, Ok(value))
}
pub(crate) fn alloc_file_list(rt: &mut JsRuntime, count: usize) -> ObjId {
    let id = rt.alloc_obj(prototype(rt, "FileList"), ObjectKind::FileList(count));
    let mut len = crate::value::PropSlot::data(JsVal::Number(count as f64));
    len.writable = false;
    len.enumerable = false;
    len.configurable = false;
    rt.heap[id.0].put("length", len);
    id
}
pub(crate) fn init_file(rt: &mut JsRuntime, id: ObjId, i: usize, value: JsVal) {
    let mut slot = crate::value::PropSlot::data(value);
    slot.writable = false;
    slot.configurable = false;
    rt.heap[id.0].put(&i.to_string(), slot);
}
fn file_input(rt: &JsRuntime, node: ferrum_html::NodeId) -> bool {
    rt.doc
        .get_attribute(node, "type")
        .is_some_and(|v| v.eq_ignore_ascii_case("file"))
}
pub(crate) fn file_list(rt: &mut JsRuntime, node: ferrum_html::NodeId) -> JsVal {
    let key = (node, "FileList");
    if !file_input(rt, node) {
        rt.dom_collections.remove(&key);
        return JsVal::Null;
    }
    if let Some(&id) = rt.dom_collections.get(&key) {
        return JsVal::Object(id);
    }
    let id = alloc_file_list(rt, 0);
    rt.dom_collections.insert(key, id);
    JsVal::Object(id)
}
pub(crate) fn assign_files(
    rt: &mut JsRuntime,
    node: ferrum_html::NodeId,
    v: JsVal,
) -> Result<(), JsVal> {
    if v.is_nullish() {
        return Ok(());
    }
    if let JsVal::Object(id) = v
        && matches!(rt.heap[id.0].kind, ObjectKind::FileList(_))
    {
        if file_input(rt, node) {
            rt.dom_collections.insert((node, "FileList"), id);
        }
        return Ok(());
    }
    Err(rt.throw_str("TypeError: expected a FileList"))
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let files = rt.alloc_plain_obj();
    let ctor = rt.alloc_native_fn("FileList", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_hidden(files, "constructor", JsVal::Object(ctor));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(files));
    rt.set_global("FileList", JsVal::Object(ctor));
    let iter = rt.heap[rt.array_proto.0]
        .props
        .get("@@iterator")
        .map(|p| p.value.clone());
    if let Some(iter) = iter {
        rt.set_hidden(files, "@@iterator", iter)
    }
    rt.set_hidden(files, "@@toStringTag", JsVal::str("FileList"));
    rt.set_native_method(files, "item", |rt, this, args| {
        if let JsVal::Object(id) = this
            && let ObjectKind::FileList(count) = rt.heap[id.0].kind
        {
            let Some(arg) = args.first() else {
                return Err(rt.throw_str("TypeError: missing index"));
            };
            let i = JsVal::Number(rt.number_checked(arg)?).to_u32() as usize;
            return if i < count {
                rt.get_prop(&this, &i.to_string())
            } else {
                Ok(JsVal::Null)
            };
        }
        Err(rt.throw_str("TypeError: incompatible FileList receiver"))
    });
    let proto = rt.alloc_plain_obj();
    let file_proto = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    for (name, p) in [("Blob", proto), ("File", file_proto)] {
        let make: crate::value::NativeFn = if name == "File" {
            |rt: &mut JsRuntime, _, args: &[JsVal]| construct(rt, args, true)
        } else {
            |rt: &mut JsRuntime, _, args: &[JsVal]| construct(rt, args, false)
        };
        let ctor = rt.alloc_native_fn(name, make);
        rt.set_hidden(p, "constructor", JsVal::Object(ctor));
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(p));
        rt.set_global(name, JsVal::Object(ctor));
    }
    rt.set_native_method(proto, "stream", |rt, this, _| {
        let value = read(rt, &this).ok_or_else(|| rt.throw_str("TypeError: Expected Blob"))?;
        let data = if value.range.len() == value.data.len() {
            value.data.clone()
        } else {
            Rc::new(value.bytes().to_vec())
        };
        Ok(JsVal::Object(crate::byte_stream::make(rt, data)))
    });
    rt.set_native_method(proto, "slice", slice);
    rt.set_native_method(proto, "text", |rt, this, _| convert(rt, this, "text"));
    rt.set_native_method(proto, "bytes", |rt, this, _| convert(rt, this, "bytes"));
    rt.set_native_method(proto, "arrayBuffer", |rt, this, _| {
        convert(rt, this, "arrayBuffer")
    });
}
