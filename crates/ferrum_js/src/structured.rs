//! A bounded structured clone graph. References are local indices, never JS
//! heap identifiers. Two passes preserve cycles, aliases and shared byte views.
use crate::value::{SharedBlock, Storage};
use crate::{
    JsRuntime, JsVal, ObjId,
    blob::Blob,
    events::prototype,
    value::{BufferView, ObjectKind, TypedKind},
    web_apis::throw_dom_exception,
};
use std::{collections::HashMap, rc::Rc, sync::Arc};

mod keys;
mod wire;

pub struct Snapshot {
    root: Value,
    objects: Vec<Node>,
    buffers: Vec<BufferData>,
    shared: HashMap<usize, (Arc<SharedBlock>, Option<usize>)>,
    modules: Vec<Arc<ferrum_wasm::WasmModule>>,
    pub(crate) size: usize,
}
enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(crate::value::BigInt),
    Text(String),
    Units(Box<[u16]>),
    Ref(usize),
}
type Fields = Vec<(String, Value)>;
type BufferData = (Vec<u8>, (Option<usize>, bool));
enum Node {
    Record(Fields),
    Array(usize, Fields),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    Regex(String, String),
    Date(f64),
    Error(String, String),
    File(Vec<u8>, String, Option<(String, i64)>),
    Bytes(usize),
    Typed(usize, TypedKind, usize, Option<usize>),
    View(usize, usize, Option<usize>),
    Boxed(Value),
    Geometry(Box<crate::geometry::Geometry>),
    DomQuad(usize, usize, usize, usize),
    Image(u32, u32, usize),
    FileList(Vec<usize>),
    DomError(Box<crate::value::DomError>),
    FileSystem(crate::indexed::files::Locator),
    WasmMemory(usize, u64, bool),
    WasmModule(usize),
    CryptoKey(crate::webcrypto::SerializedCryptoKey),
    TransferredPort(usize),
}
impl Value {
    fn decode(&self, ids: &[ObjId]) -> JsVal {
        match self {
            Self::Undefined => JsVal::Undefined,
            Self::Null => JsVal::Null,
            Self::Bool(v) => JsVal::Bool(*v),
            Self::Number(v) => JsVal::Number(*v),
            Self::BigInt(i) => JsVal::BigInt(i.clone()),
            Self::Text(s) => JsVal::str(s),
            Self::Units(s) => JsVal::Str(crate::value::JsString::from_units(s)),
            Self::Ref(n) => JsVal::Object(ids[*n]),
        }
    }
}
#[derive(Default)]
struct Encoder {
    pending: Vec<ObjId>,
    assigned: HashMap<ObjId, usize>,
    backing: HashMap<*const (), usize>,
    allow_shared: bool,
    buffers: Vec<BufferData>,
    shared: HashMap<usize, (Arc<SharedBlock>, Option<usize>)>,
    modules: Vec<Arc<ferrum_wasm::WasmModule>>,
    port_indices: HashMap<ObjId, usize>,
    remaining: usize,
}
fn invalid(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 25, "DataCloneError")
}
impl Encoder {
    fn account(&mut self, rt: &mut JsRuntime, n: usize) -> Result<(), JsVal> {
        self.remaining = self
            .remaining
            .checked_sub(n)
            .ok_or_else(|| throw_dom_exception(rt, 22, "QuotaExceededError"))?;
        Ok(())
    }
    fn value(&mut self, rt: &mut JsRuntime, v: &JsVal) -> Result<Value, JsVal> {
        self.account(rt, 32)?;
        Ok(match v {
            JsVal::Undefined => Value::Undefined,
            JsVal::Null => Value::Null,
            JsVal::Bool(b) => Value::Bool(*b),
            JsVal::Number(n) => Value::Number(*n),
            JsVal::BigInt(n) => {
                self.account(rt, n.bits().div_ceil(8))?;
                Value::BigInt(n.clone())
            }
            JsVal::Str(s) => {
                self.account(rt, s.len())?;
                match s.raw_units() {
                    Some(units) => Value::Units(units.into()),
                    None => Value::Text(s.to_string()),
                }
            }
            JsVal::Symbol(_) => return Err(invalid(rt)),
            JsVal::Object(o) => {
                if let Some(&i) = self.assigned.get(o) {
                    return Ok(Value::Ref(i));
                }
                if *o == rt.global_obj
                    || *o == rt.location
                    || rt.realms.realm_for_global(*o).is_some()
                    || rt.realms.realm_for_location(*o).is_some()
                    || rt.frames.proxies.values().any(|v| v == o)
                {
                    return Err(invalid(rt));
                }
                self.account(rt, 128)?;
                let i = self.pending.len();
                self.assigned.insert(*o, i);
                self.pending.push(*o);
                Value::Ref(i)
            }
        })
    }
    fn bytes(&mut self, rt: &mut JsRuntime, data: &Storage) -> Result<usize, JsVal> {
        let limits = rt.buffer_limits(data);
        if limits.detached {
            return Err(invalid(rt));
        }
        let id = data.key();
        if let Some(i) = self.backing.get(&id) {
            return Ok(*i);
        }
        let i = self.buffers.len();
        self.backing.insert(id, i);
        if let Some(block) = data.block() {
            if !self.allow_shared || !rt.workers.isolated {
                return Err(invalid(rt));
            }
            self.account(rt, 64)?;
            self.shared.insert(i, (block.clone(), data.fixed_len()));
            self.buffers.push((Vec::new(), (limits.maximum, false)));
        } else {
            self.account(rt, data.borrow().len())?;
            self.buffers
                .push((data.borrow().clone(), (limits.maximum, limits.immutable)));
        }
        Ok(i)
    }
    fn fields(&mut self, rt: &mut JsRuntime, o: ObjId) -> Result<Fields, JsVal> {
        let target = JsVal::Object(o);
        let mut fields = Vec::new();
        for key in rt.enumerable_keys(&target) {
            self.account(rt, key.len() + 24)?;
            let v = rt.get_prop(&target, &key)?;
            fields.push((key, self.value(rt, &v)?));
        }
        Ok(fields)
    }
    fn encode(&mut self, rt: &mut JsRuntime, id: ObjId) -> Result<Node, JsVal> {
        if rt.trusted.is_platform_object(id)
            || rt.video_codecs.owns(id)
            || rt.events.is_event_or_signal(id)
            || rt.realms.timeline_is_platform_object_any_realm(&rt.timeline, id)
            || crate::web_apis::uadata_realm(rt, &JsVal::Object(id)).is_some()
            || crate::web_apis::is_navigator_platform_object(rt, id)
        {
            return Err(throw_dom_exception(rt, 25, "DataCloneError"));
        }
        // Check container sizes before cloning their elements.
        let count = match &rt.heap[id.0].kind {
            ObjectKind::Array(a) => a.len(),
            ObjectKind::FileList(len) => *len,
            ObjectKind::Set(a) => a.len(),
            ObjectKind::Map(m) => m.len().saturating_mul(2),
            _ => 0,
        };
        self.account(rt, count.saturating_mul(16))?;
        Ok(match rt.heap[id.0].kind.clone() {
            ObjectKind::Indexed => {
                let Some(handle) = crate::indexed::files::Locator::from_object(rt, id) else {
                    return Err(invalid(rt));
                };
                self.account(rt, handle.size())?;
                Node::FileSystem(handle)
            }
            ObjectKind::Ordinary => Node::Record(self.fields(rt, id)?),
            ObjectKind::Array(_) => Node::Array(
                count.max(rt.heap[id.0].sparse_len() as usize),
                self.fields(rt, id)?,
            ),
            ObjectKind::Map(m) => {
                let mut entries = Vec::new();
                for (k, v) in m.iter() {
                    entries.push((self.value(rt, k)?, self.value(rt, v)?))
                }
                Node::Map(entries)
            }
            ObjectKind::Set(items) => Node::Set(
                items
                    .iter()
                    .map(|(v, _)| self.value(rt, v))
                    .collect::<Result<_, _>>()?,
            ),
            ObjectKind::Date(ms) => Node::Date(ms),
            ObjectKind::Regex { rx } => {
                self.account(rt, rx.source.len() + rx.flags.len())?;
                Node::Regex(rx.source.clone(), rx.flags.clone())
            }
            ObjectKind::Error(err) => {
                if let Some(details) = &err.dom {
                    self.account(rt, details.name.len() + details.message.len())?;
                    Node::DomError(Box::new((**details).clone()))
                } else {
                    let name = rt.get_prop(&JsVal::Object(id), "name")?;
                    let msg = rt.get_prop(&JsVal::Object(id), "message")?;
                    let msg = rt.val_to_string(&msg);
                    let name = rt.val_to_string(&name);
                    self.account(rt, name.len() + msg.len())?;
                    Node::Error(name, msg)
                }
            }
            ObjectKind::Geometry(g) => Node::Geometry(g),
            ObjectKind::DomQuad => {
                let pts = crate::geometry::quad_points(rt, &JsVal::Object(id))
                    .ok_or_else(|| invalid(rt))?;
                let mut refs = [0usize; 4];
                for (slot, pid) in refs.iter_mut().zip(pts) {
                    let Value::Ref(index) = self.value(rt, &JsVal::Object(pid))? else {
                        return Err(invalid(rt));
                    };
                    *slot = index;
                }
                Node::DomQuad(refs[0], refs[1], refs[2], refs[3])
            }
            ObjectKind::ImageData => {
                let (w, h, data) = crate::web_apis::bitmap::parts(rt, &JsVal::Object(id))
                    .ok_or_else(|| invalid(rt))?;
                let Value::Ref(index) = self.value(rt, &data)? else {
                    return Err(invalid(rt));
                };
                Node::Image(w, h, index)
            }
            ObjectKind::FileList(n) => {
                let mut items = Vec::with_capacity(n);
                for i in 0..n {
                    let file = rt.heap[id.0].props[&i.to_string()].value.clone();
                    let Value::Ref(index) = self.value(rt, &file)? else {
                        return Err(invalid(rt));
                    };
                    items.push(index);
                }
                Node::FileList(items)
            }
            ObjectKind::Blob(b) => {
                self.account(
                    rt,
                    b.bytes().len() + b.mime.len() + b.file.as_ref().map_or(0, |f| f.0.len()),
                )?;
                Node::File(b.bytes().to_vec(), b.mime.clone(), b.file.clone())
            }
            ObjectKind::ArrayBuffer(b) => Node::Bytes(self.bytes(rt, &b)?),
            ObjectKind::TypedArray { kind, view } if rt.view_bytes(&view).is_some() => Node::Typed(
                self.bytes(rt, &view.buffer)?,
                kind,
                view.byte_offset,
                view.byte_length,
            ),
            ObjectKind::DataView { view } if rt.view_bytes(&view).is_some() => Node::View(
                self.bytes(rt, &view.buffer)?,
                view.byte_offset,
                view.byte_length,
            ),
            ObjectKind::WasmMemory(mem) => {
                let Some(block) = mem.shared_block() else {
                    return Err(invalid(rt));
                };
                if !self.allow_shared || !rt.workers.isolated {
                    return Err(invalid(rt));
                }
                self.account(rt, 64)?;
                let idx = self.buffers.len();
                self.shared.insert(idx, (block.clone(), None));
                self.buffers.push((Vec::new(), (None, false)));
                Node::WasmMemory(idx, mem.max_pages.unwrap_or(ferrum_wasm::MAX_MEMORY_PAGES as u64), mem.memory64)
            }
            ObjectKind::WasmModule(module) => {
                if !self.allow_shared {
                    return Err(invalid(rt));
                }
                self.account(rt, 128)?;
                let idx = self.modules.len();
                self.modules.push(Arc::new((*module).clone()));
                Node::WasmModule(idx)
            }
            ObjectKind::CryptoKey { data, .. } => {
                self.account(rt, data.byte_size() + 64)?;
                Node::CryptoKey(crate::webcrypto::SerializedCryptoKey::from_key(&data))
            }
            ObjectKind::MessagePort(_) => {
                if let Some(&idx) = self.port_indices.get(&id) {
                    Node::TransferredPort(idx)
                } else {
                    return Err(invalid(rt));
                }
            }
            ObjectKind::Boxed(
                v @ (JsVal::Str(_) | JsVal::Number(_) | JsVal::Bool(_) | JsVal::BigInt(_)),
            ) => Node::Boxed(self.value(rt, &v)?),
            _ => return Err(invalid(rt)),
        })
    }
}
impl Snapshot {
    /// Serialized snapshot size estimate used by host page-cache accounting.
    pub fn estimated_bytes(&self) -> usize {
        self.size
    }
    pub fn capture(rt: &mut JsRuntime, value: &JsVal, limit: usize) -> Result<Self, JsVal> {
        Self::capture_for(rt, value, limit, false, HashMap::new())
    }
    fn capture_for(
        rt: &mut JsRuntime,
        value: &JsVal,
        limit: usize,
        allow_shared: bool,
        port_indices: HashMap<ObjId, usize>,
    ) -> Result<Self, JsVal> {
        let mut encoder = Encoder {
            allow_shared,
            port_indices,
            remaining: limit,
            ..Default::default()
        };
        let root = encoder.value(rt, value)?;
        let mut objects = Vec::new();
        while let Some(&id) = encoder.pending.get(objects.len()) {
            objects.push(encoder.encode(rt, id)?);
        }
        Ok(Self {
            root,
            objects,
            buffers: encoder.buffers,
            shared: encoder.shared,
            modules: encoder.modules,
            size: limit - encoder.remaining,
        })
    }
    pub(crate) fn allowed(&self, rt: &JsRuntime) -> bool {
        (self.shared.is_empty() || rt.workers.isolated)
            && self.objects.iter().all(|n| match n {
                Node::FileSystem(f) => f.allowed(rt),
                Node::CryptoKey(_) => rt.dom_interfaces.contains_key("CryptoKey"),
                _ => true,
            })
    }
    pub fn restore(&self, rt: &mut JsRuntime) -> JsVal {
        self.restore_with_ports(rt, &[])
    }
    pub(crate) fn restore_with_ports(&self, rt: &mut JsRuntime, ports: &[ObjId]) -> JsVal {
        if !self.allowed(rt) {
            return JsVal::Undefined;
        }
        let buffers: Vec<_> = self
            .buffers
            .iter()
            .enumerate()
            .map(|(idx, (b, (max, immutable)))| {
                let data = if let Some((block, fixed)) = self.shared.get(&idx) {
                    if let Some(n) = fixed {
                        Storage::wrap_fixed(block.clone(), *n)
                    } else {
                        Storage::wrap(block.clone())
                    }
                } else {
                    b.clone().into()
                };
                if max.is_some() || *immutable {
                    let id = rt.register_buffer(data.clone(), *max);
                    if *immutable {
                        rt.mark_immutable(id);
                    }
                }
                data
            })
            .collect();
        let mut ids = Vec::with_capacity(self.objects.len());
        for node in &self.objects {
            let id = match node {
                Node::FileSystem(f) => f.restore(rt),
                Node::Record(_) => rt.alloc_plain_obj(),
                Node::FileList(indices) => crate::blob::alloc_file_list(rt, indices.len()),
                Node::Geometry(g) => g.restore(rt),
                Node::DomQuad(..) => crate::geometry::alloc_quad_shell(rt),
                Node::Image(..) => crate::web_apis::bitmap::image_obj(rt),
                Node::Array(len, fields) => {
                    // Never expand a wire length into unbounded holes. Dense
                    // storage here is at most the number of transmitted fields.
                    let prefix = (*len).min(fields.len());
                    let id = rt.alloc_array(vec![JsVal::Undefined; prefix]);
                    if *len > prefix {
                        rt.heap[id.0].set_sparse_len(*len as u32)
                    }
                    id
                }
                Node::Map(_) => rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(Box::default())),
                Node::Set(_) => rt.alloc_obj(Some(rt.set_proto), ObjectKind::Set(Box::default())),
                Node::Regex(pattern, flags) => {
                    let JsVal::Object(id) = rt.create_regex_obj(pattern, flags) else {
                        return JsVal::Undefined;
                    };
                    id
                }
                Node::Date(ms) => rt.alloc_obj(prototype(rt, "Date"), ObjectKind::Date(*ms)),
                Node::DomError(d) => crate::errors::from_dom(rt, (**d).clone()),
                Node::Error(name, msg) => {
                    let JsVal::Object(id) = crate::errors::exception(rt, &format!("{name}: {msg}"))
                    else {
                        unreachable!()
                    };
                    id
                }
                Node::File(bytes, mime, file) => {
                    let mut b = Blob::new(bytes.clone(), mime);
                    b.file = file.clone();
                    rt.alloc_obj(prototype(rt, b.kind()), ObjectKind::Blob(Rc::new(b)))
                }
                Node::Bytes(i) => rt.alloc_obj(
                    prototype(rt, "ArrayBuffer"),
                    ObjectKind::ArrayBuffer(buffers[*i].clone()),
                ),
                Node::Typed(i, kind, off, len) => rt.alloc_obj(
                    Some(
                        rt.dom_interfaces
                            .get(kind.name())
                            .copied()
                            .unwrap_or(rt.typed_array_proto),
                    ),
                    ObjectKind::TypedArray {
                        kind: *kind,
                        view: BufferView::new(buffers[*i].clone(), *off, *len),
                    },
                ),
                Node::View(i, off, len) => rt.alloc_obj(
                    Some(rt.dataview_proto),
                    ObjectKind::DataView {
                        view: BufferView::new(buffers[*i].clone(), *off, *len),
                    },
                ),
                Node::Boxed(v) => rt.box_primitive(v.decode(&[])),
                Node::WasmMemory(idx, max_pages, memory64) => {
                    let block = self.shared[idx].0.clone();
                    rt.alloc_obj(
                        rt.dom_interfaces.get("%WebAssembly.Memory.prototype%").copied(),
                        ObjectKind::WasmMemory(ferrum_wasm::WasmMemory::from_shared_block(
                            block, *max_pages, *memory64,
                        )),
                    )
                }
                Node::WasmModule(idx) => rt.alloc_obj(
                    rt.dom_interfaces.get("%WebAssembly.Module.prototype%").copied(),
                    ObjectKind::WasmModule(Rc::new((*self.modules[*idx]).clone())),
                ),
                Node::CryptoKey(raw) => {
                    let Some(key) = raw.to_key() else {
                        return JsVal::Undefined;
                    };
                    crate::webcrypto::alloc_crypto_key(rt, key)
                }
                Node::TransferredPort(idx) => {
                    let Some(&pid) = ports.get(*idx) else {
                        return JsVal::Undefined;
                    };
                    pid
                }
            };
            ids.push(id);
        }
        for (&id, node) in ids.iter().zip(&self.objects) {
            match node {
                Node::Image(w, h, index) => {
                    crate::web_apis::bitmap::init_image(rt, id, *w, *h, JsVal::Object(ids[*index]))
                }
                Node::DomQuad(p1, p2, p3, p4) => {
                    crate::geometry::init_quad(rt, id, [ids[*p1], ids[*p2], ids[*p3], ids[*p4]])
                }
                Node::FileList(indices) => {
                    for (i, &idx) in indices.iter().enumerate() {
                        crate::blob::init_file(rt, id, i, JsVal::Object(ids[idx]));
                    }
                }
                Node::Record(fields) | Node::Array(_, fields) => {
                    let mut next = 0;
                    for (key, value) in fields {
                        let value = value.decode(&ids);
                        let hole_index = match &rt.heap[id.0].kind {
                            ObjectKind::Array(items) => {
                                crate::vm::array::index(key).filter(|&i| i < items.len())
                            }
                            _ => None,
                        };
                        if let Some(i) = hole_index {
                            if next < i {
                                rt.heap[id.0].array_holes_mut().extend(next..i);
                            }
                            if let ObjectKind::Array(items) = &mut rt.heap[id.0].kind {
                                items.set_value(i, value);
                            }
                            next = i + 1;
                        } else {
                            rt.set_prop_raw(id, key, value);
                        }
                    }
                    if let ObjectKind::Array(a) = &rt.heap[id.0].kind {
                        let prefix = a.len();
                        if next < prefix {
                            rt.heap[id.0].array_holes_mut().extend(next..prefix);
                        }
                    }
                    // Cloned numeric arrays were built as Undefined placeholders;
                    // after filling every dense slot they can return to the
                    // compact numeric representation. Holes and missing tail
                    // slots keep the general vector; `props` entries are
                    // stored separately and are unaffected by compaction.
                    if matches!(node, Node::Array(_, _)) {
                        let compact = {
                            let o = &rt.heap[id.0];
                            o.sparse_len() == 0 && !o.has_holes()
                        };
                        if compact
                            && let ObjectKind::Array(a) = &mut rt.heap[id.0].kind
                        {
                            a.compact_numeric();
                        }
                    }
                }
                Node::Map(entries) => {
                    rt.heap[id.0].kind = ObjectKind::Map(Box::new(
                        entries
                            .iter()
                            .map(|(k, v)| (k.decode(&ids), v.decode(&ids)))
                            .collect(),
                    ))
                }
                Node::Set(items) => {
                    rt.heap[id.0].kind = ObjectKind::Set(Box::new(
                        items
                            .iter()
                            .map(|v| {
                                let k = v.decode(&ids);
                                (k.clone(), k)
                            })
                            .collect(),
                    ))
                }
                _ => {}
            }
        }
        self.root.decode(&ids)
    }
}
pub(crate) fn clone_value(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(value) = args.first() else {
        return Err(rt.throw_str("TypeError: Expected a value to clone"));
    };
    let (snapshot, transfers) = prepare(rt, value, args.get(1), false, 64 * 1024 * 1024)?;
    let transferred_ports = commit_transfer(rt, transfers);
    let adopted: Vec<ObjId> = transferred_ports
        .into_iter()
        .map(|tp| crate::channels::adopt_port(rt, tp))
        .collect();
    Ok(snapshot.restore_with_ports(rt, &adopted))
}

#[derive(Default)]
pub(crate) struct PreparedTransfer {
    pub(crate) buffers: Vec<ObjId>,
    pub(crate) ports: Vec<ObjId>,
}

// postMessage accepts both a sequence and an options dictionary. Keep
// the transfer list until the bounded destination has accepted the data.
pub(crate) fn prepare(
    rt: &mut JsRuntime,
    value: &JsVal,
    options: Option<&JsVal>,
    sequence: bool,
    limit: usize,
) -> Result<(Snapshot, PreparedTransfer), JsVal> {
    let mut seen = std::collections::HashSet::new();
    let mut buffers = Vec::new();
    let mut ports = Vec::new();
    let mut port_indices = HashMap::new();
    match options {
        None | Some(JsVal::Undefined) | Some(JsVal::Null) => {}
        Some(opts @ JsVal::Object(_)) => {
            let list = if sequence
                && !matches!(
                    rt.get_prop(opts, "@@iterator")?,
                    JsVal::Null | JsVal::Undefined
                ) {
                opts.clone()
            } else {
                rt.get_prop(opts, "transfer")?
            };
            if !matches!(list, JsVal::Undefined) {
                if !matches!(list, JsVal::Object(_)) {
                    return Err(rt.throw_str("TypeError: expected transfer sequence"));
                }
                for entry in rt.collect_iterated(&list)? {
                    let JsVal::Object(id) = entry else {
                        return Err(rt.throw_str("TypeError: expected transferable object"));
                    };
                    if !seen.insert(id) {
                        return Err(invalid(rt));
                    }
                    if rt.transferable(id) {
                        buffers.push(id);
                    } else if crate::channels::is_transferable_port(rt, id) {
                        let idx = ports.len();
                        ports.push(id);
                        port_indices.insert(id, idx);
                    } else {
                        return Err(invalid(rt));
                    }
                }
            }
        }
        Some(_) => {
            return Err(rt.throw_str(if sequence {
                "TypeError: expected transfer sequence or options object"
            } else {
                "TypeError: expected options object"
            }));
        }
    }
    let snapshot = Snapshot::capture_for(rt, value, limit, true, port_indices)?;
    // A getter in the graph may itself transfer a buffer or port. Revalidate all
    // entries before detaching any to avoid a partial transfer.
    if buffers.iter().any(|&id| !rt.transferable(id))
        || ports
            .iter()
            .any(|&id| !crate::channels::is_transferable_port(rt, id))
    {
        return Err(invalid(rt));
    }
    Ok((snapshot, PreparedTransfer { buffers, ports }))
}
pub(crate) fn commit_transfer(
    rt: &mut JsRuntime,
    transfer: PreparedTransfer,
) -> Vec<crate::channels::TransferredPort> {
    for id in transfer.buffers {
        rt.take_buffer(id);
    }
    transfer
        .ports
        .into_iter()
        .map(|id| crate::channels::transfer_port(rt, id))
        .collect()
}
