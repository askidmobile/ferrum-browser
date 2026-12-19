//! Origin private file system. Exposed handles hold only relative virtual
//! names. The host supplies partition identity, locks, revisions and quota.
use super::broker::files::{self as backend, Action, Answer, Mode};
use super::*;
use crate::{blob, web_apis::idl};
mod observer;
pub(crate) mod writable;
pub(super) fn poll(rt: &mut JsRuntime) -> bool {
    observer::poll(rt)
}

#[derive(Clone, Debug, PartialEq)]
struct Handle {
    bucket: u64,
    path: String,
    directory: bool,
}
impl Handle {
    fn value(self, rt: &mut JsRuntime) -> JsVal {
        let class = if self.directory {
            "FileSystemDirectoryHandle"
        } else {
            "FileSystemFileHandle"
        };
        let id = instance(rt, class);
        rt.indexed.files.handles.insert(id, self);
        JsVal::Object(id)
    }
    fn child(&self, name: &str, directory: bool) -> Self {
        let path = if self.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.path)
        };
        Self {
            bucket: self.bucket,
            path,
            directory,
        }
    }
    fn query(&self, rt: &mut JsRuntime, a: Action) -> Result<Answer, JsVal> {
        issue(rt, self.bucket, a)
    }
}
struct Listing {
    base: Handle,
    kind: &'static str,
    entries: VecDeque<(String, bool)>,
}
#[derive(Default)]
pub(super) struct Handles {
    handles: HashMap<ObjId, Handle>,
    snapshots: HashMap<ObjId, Handle>,
    iterators: HashMap<ObjId, Listing>,
    writes: writable::Streams,
    observers: observer::Observers,
}
impl Handles {
    pub(super) fn roots(&self, visit: &mut dyn FnMut(ObjId)) {
        self.observers.roots(visit)
    }
    pub(super) fn due(&self) -> bool {
        self.observers.due()
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        self.observers.edges(id, visit);
        self.writes.edges(id, visit)
    }
    pub(super) fn sweep(&mut self, live: &[bool], c: Option<&Client>) {
        self.handles.retain(|id, _| live[id.0]);
        self.snapshots.retain(|id, _| live[id.0]);
        self.iterators.retain(|id, _| live[id.0]);
        self.observers.sweep(live);
        self.writes.sweep(live, c);
    }
    pub(super) fn discard_realm(
        &mut self,
        realm: u16,
        heap: &[crate::value::JsObject],
        c: Option<&Client>,
    ) {
        self.observers.discard_realm(realm, heap, c);
    }
}
fn issue(rt: &mut JsRuntime, bucket: u64, a: Action) -> Result<Answer, JsVal> {
    factory::attach(rt)?;
    if matches!(
        a,
        Action::Get(_, _, true)
            | Action::Remove(..)
            | Action::Commit(..)
            | Action::Move(..)
            | Action::Write(..)
            | Action::Truncate(..)
    ) {
        rt.indexed.files.observers.changed()
    }
    let r = rt
        .indexed
        .client
        .as_ref()
        .unwrap()
        .issue("", bucket, Op::File(a));
    let err = match r {
        Reply::Closed | Reply::File(Answer::InvalidState) => "InvalidStateError",
        Reply::Quota | Reply::File(Answer::Quota) => "QuotaExceededError",
        Reply::File(Answer::NotFound) => "NotFoundError",
        Reply::File(Answer::Locked) => "NoModificationAllowedError",
        Reply::File(Answer::Disallowed) => "NoModificationAllowedError",
        Reply::File(Answer::TypeMismatch) => "TypeMismatchError",
        Reply::File(Answer::InvalidModification) => "InvalidModificationError",
        Reply::File(Answer::Error) => "UnknownError",
        Reply::File(a) => return Ok(a),
        _ => "UnknownError",
    };
    Err(error(rt, err))
}
pub(super) fn root(rt: &mut JsRuntime, bucket: u64) -> ResultVal {
    issue(rt, bucket, Action::Get(String::new(), true, true))?;
    Ok(Handle {
        bucket,
        path: String::new(),
        directory: true,
    }
    .value(rt))
}
fn entry(rt: &mut JsRuntime, v: &JsVal) -> Result<Handle, JsVal> {
    let id = receiver(rt, v.clone())?;
    rt.indexed
        .files
        .handles
        .get(&id)
        .cloned()
        .ok_or_else(|| illegal(rt))
}
fn filename(rt: &mut JsRuntime, v: &JsVal) -> Result<String, JsVal> {
    let name = rt.checked_text(v)?.to_string();
    if !backend::component(&name) {
        return Err(rt.throw_str("TypeError: Invalid file name"));
    }
    Ok(name)
}
fn get(rt: &mut JsRuntime, t: JsVal, k: &str) -> ResultVal {
    let h = entry(rt, &t)?;
    Ok(match k {
        "name" => JsVal::str(backend::name(&h.path)),
        _ => JsVal::str(if h.directory { "directory" } else { "file" }),
    })
}
fn descendants(rt: &mut JsRuntime, h: &Handle, v: &JsVal) -> ResultVal {
    let child = entry(rt, v)?;
    if h.bucket != child.bucket
        || !backend::inside(&h.path, &child.path)
        || child.path == h.path && !child.directory
    {
        return Ok(JsVal::Null);
    }
    let suffix = &child.path[h.path.len()..];
    let values = suffix
        .split('/')
        .filter(|c| !c.is_empty())
        .map(JsVal::str)
        .collect();
    Ok(JsVal::Object(rt.alloc_array(values)))
}
fn base(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], k: &str) -> ResultVal {
    let h = entry(rt, &t)?;
    match k {
        "isSameEntry" => Ok(JsVal::Bool(h == entry(rt, arg(args, 0))?)),
        "getUniqueId" => {
            let Answer::Id(id) = h.query(rt, Action::Id(h.path.clone(), h.directory))? else {
                return Err(error(rt, "UnknownError"));
            };
            Ok(JsVal::str(id))
        }
        "remove" => {
            let recursive = option(rt, arg(args, 0), "recursive")?.to_bool();
            h.query(rt, Action::Remove(h.path.clone(), recursive))?;
            Ok(JsVal::Undefined)
        }
        _ => Err(illegal(rt)),
    }
}
fn dir(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], k: &str) -> ResultVal {
    let h = entry(rt, &t)?;
    if !h.directory {
        return Err(illegal(rt));
    }
    required(rt, args, 1)?;
    if k == "resolve" {
        return descendants(rt, &h, &args[0]);
    }
    let name = filename(rt, &args[0])?;
    let child = h.child(&name, k == "getDirectoryHandle");
    if !backend::valid_path(&child.path) {
        return Err(error(rt, "QuotaExceededError"));
    }
    if k == "removeEntry" {
        let recursive = option(rt, arg(args, 1), "recursive")?.to_bool();
        h.query(rt, Action::Remove(child.path, recursive))?;
        return Ok(JsVal::Undefined);
    }
    let create = option(rt, arg(args, 1), "create")?.to_bool();
    h.query(rt, Action::Get(child.path.clone(), child.directory, create))?;
    Ok(child.value(rt))
}
fn move_file(rt: &mut JsRuntime, t: JsVal, h: Handle, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let parent = if let JsVal::Object(oid) = args[0] {
        rt.indexed.files.handles.get(&oid).cloned()
    } else {
        None
    };
    let target = if let Some(d) = parent {
        if !d.directory {
            return Err(illegal(rt));
        }
        if d.bucket != h.bucket {
            return Err(error(rt, "InvalidModificationError"));
        }
        let name = match args.get(1) {
            None | Some(JsVal::Undefined) => backend::name(&h.path).to_owned(),
            Some(v) => filename(rt, v)?,
        };
        d.child(&name, false)
    } else {
        let name = filename(rt, &args[0])?;
        let d = Handle {
            bucket: h.bucket,
            path: backend::parent(&h.path).to_owned(),
            directory: true,
        };
        d.child(&name, false)
    };
    h.query(rt, Action::Move(h.path.clone(), target.path.clone()))?;
    let id = receiver(rt, t)?;
    rt.indexed.files.handles.insert(id, target);
    Ok(JsVal::Undefined)
}
fn file(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], k: &str) -> ResultVal {
    let h = entry(rt, &t)?;
    if h.directory {
        return Err(illegal(rt));
    }
    match k {
        "move" => move_file(rt, t, h, args),
        "getFile" => {
            let Answer::Data(bytes, modified) = h.query(rt, Action::Read(h.path.clone()))? else {
                return Err(error(rt, "UnknownError"));
            };
            let mut b = blob::Blob::new(bytes, "");
            b.file = Some((backend::name(&h.path).to_string(), modified));
            let value = b.into_value(rt);
            if let JsVal::Object(id) = value {
                rt.indexed.files.snapshots.insert(id, h);
            }
            Ok(value)
        }
        _ => writable::open(rt, h, arg(args, 0), k == "createSyncAccessHandle"),
    }
}

fn enumerate(rt: &mut JsRuntime, t: JsVal, kind: &'static str) -> ResultVal {
    let h = entry(rt, &t)?;
    if !h.directory {
        return Err(illegal(rt));
    }
    let list = h.query(rt, Action::List(h.path.clone()));
    let prototype = rt.dom_interfaces["%FileSystemDirectoryIterator%"];
    let id = rt.alloc_obj(Some(prototype), ObjectKind::Indexed);
    let entries = if let Ok(Answer::List(entries)) = list {
        entries.into()
    } else {
        return Err(error(rt, "NotFoundError"));
    };
    rt.indexed.files.iterators.insert(
        id,
        Listing {
            base: h,
            kind,
            entries,
        },
    );
    Ok(JsVal::Object(id))
}
fn next(rt: &mut JsRuntime, t: JsVal) -> ResultVal {
    let id = receiver(rt, t)?;
    let Some(list) = rt.indexed.files.iterators.get_mut(&id) else {
        return Err(illegal(rt));
    };
    let pair = list
        .entries
        .pop_front()
        .map(|(n, d)| (list.kind, list.base.child(&n, d), n));
    let done = pair.is_none();
    let value = match pair {
        None => JsVal::Undefined,
        Some(("keys", _, name)) => JsVal::str(name),
        Some(("values", h, _)) => h.value(rt),
        Some((_, h, name)) => {
            let v = h.value(rt);
            JsVal::Object(rt.alloc_array(vec![JsVal::str(name), v]))
        }
    };
    let result = rt.alloc_plain_obj();
    rt.set_prop_raw(result, "value", value);
    rt.set_prop_raw(result, "done", JsVal::Bool(done));
    Ok(JsVal::Object(result))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, handle) = interface(rt, "FileSystemHandle", false);
    let (_, directory) = interface(rt, "FileSystemDirectoryHandle", false);
    let (_, file_proto) = interface(rt, "FileSystemFileHandle", false);
    getters!(rt, handle, get, "kind", "name");
    macro_rules! methods{
        ($proto:expr,$op:ident,$($name:literal),+)=>{$(
            rt.set_native_method($proto,$name,|rt,t,a|{
                let r=$op(rt,t,a,$name);
                buckets::task(rt,r)
            });
        )+};
    }
    methods!(handle, base, "isSameEntry", "getUniqueId", "remove");
    methods!(
        directory,
        dir,
        "getFileHandle",
        "getDirectoryHandle",
        "removeEntry",
        "resolve"
    );
    methods!(file_proto, file, "getFile", "move", "createWritable");
    if rt.workers.dedicated() {
        methods!(file_proto, file, "createSyncAccessHandle");
    }
    let proto = rt
        .dom_interfaces
        .get("%AsyncIteratorPrototype%")
        .copied()
        .unwrap_or(rt.object_proto);
    let it = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.dom_interfaces
        .insert("%FileSystemDirectoryIterator%", it);
    rt.set_hidden(
        it,
        "@@toStringTag",
        JsVal::str("FileSystemDirectoryHandleAsyncIterator"),
    );
    rt.set_native_method(it, "next", |rt, t, _| {
        let result = next(rt, t);
        buckets::task(rt, result)
    });
    rt.set_native_method(directory, "keys", |rt, t, _| enumerate(rt, t, "keys"));
    rt.set_native_method(directory, "values", |rt, t, _| enumerate(rt, t, "values"));
    rt.set_native_method(directory, "entries", |rt, t, _| enumerate(rt, t, "entries"));
    let f = rt.heap[directory.0].props["entries"].value.clone();
    rt.set_hidden(directory, "@@asyncIterator", f);
    idl::finish(rt, "FileSystemHandle", None, 0, "isSameEntry", "");
    idl::finish(
        rt,
        "FileSystemDirectoryHandle",
        Some("FileSystemHandle"),
        0,
        "getDirectoryHandle getFileHandle removeEntry resolve",
        "",
    );
    idl::finish(
        rt,
        "FileSystemFileHandle",
        Some("FileSystemHandle"),
        0,
        "move",
        "",
    );
    writable::install(rt);
    observer::install(rt);
}

// File handles are serializable, streams and locks are not. Never adopt
// partition identity from a packet. The receiver must already have access
// and the profile independently selects its partition on every operation.
#[derive(Clone)]
pub(crate) struct Locator {
    partition: String,
    bucket: u64,
    directory: bool,
    path: String,
}
ferrum_platform::wire_fields!(Locator {
    partition,
    bucket,
    directory,
    path
});
fn partition(rt: &JsRuntime) -> String {
    rt.indexed
        .partition
        .clone()
        .unwrap_or_else(|| rt.base_url.origin())
}
impl Locator {
    pub(crate) fn from_object(rt: &JsRuntime, id: ObjId) -> Option<Self> {
        let h = rt.indexed.files.handles.get(&id)?;
        Some(Self {
            partition: partition(rt),
            bucket: h.bucket,
            directory: h.directory,
            path: h.path.clone(),
        })
    }
    pub(crate) fn size(&self) -> usize {
        self.path.len() + self.partition.len() + 32
    }
    pub(crate) fn valid(&self) -> bool {
        !self.partition.is_empty()
            && self.partition.len() <= broker::NAME_LIMIT
            && backend::valid_path(&self.path)
            && (!self.path.is_empty() || self.directory)
            && self.bucket & !broker::BUCKET_MASK == 0
    }
    pub(crate) fn allowed(&self, rt: &JsRuntime) -> bool {
        self.valid()
            && !rt.frames.opaque
            && rt.dom_interfaces.contains_key("FileSystemHandle")
            && self.partition == partition(rt)
    }
    pub(crate) fn restore(&self, rt: &mut JsRuntime) -> ObjId {
        let h = Handle {
            bucket: self.bucket,
            directory: self.directory,
            path: self.path.clone(),
        };
        let JsVal::Object(id) = h.value(rt) else {
            unreachable!()
        };
        id
    }
}
