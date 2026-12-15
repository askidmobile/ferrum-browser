//! Writers stage changes locally and publish once on close. Dropping the
//! owner, aborting or a failed command discards the staging buffer.
//! Synchronous worker handles instead perform each operation under the
//! profile lock, including in shared read/write mode.
use super::*;
use crate::value::PromiseState;

#[derive(Default)]
pub(super) struct Streams {
    files: HashMap<ObjId, Stream>,
    writers: HashMap<ObjId, Writer>,
    staged: usize,
}
struct Stream {
    bucket: u64,
    ticket: Option<u64>,
    mode: Mode,
    position: u64,
    data: Vec<u8>,
    writer: Option<ObjId>,
}
struct Writer {
    stream: Option<ObjId>,
    closed: ObjId,
    ready: ObjId,
}
impl Stream {
    fn close(&mut self, client: Option<&Client>) {
        if let Some(ticket) = self.ticket.take()
            && let Some(c) = client
        {
            c.issue("", self.bucket, Op::File(Action::Close(ticket)));
        }
    }
    fn sync(&self) -> bool {
        !matches!(self.mode, Mode::Siloed | Mode::Exclusive)
    }
}
impl Streams {
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(w) = self.writers.get(&id) {
            if let Some(o) = w.stream {
                visit(o)
            }
            visit(w.closed);
            visit(w.ready);
        }
        if let Some(o) = self.files.get(&id).and_then(|s| s.writer) {
            visit(o)
        }
    }
    pub(super) fn sweep(&mut self, live: &[bool], c: Option<&Client>) {
        self.writers.retain(|id, _| live[id.0]);
        self.files.retain(|id, s| {
            if !live[id.0] {
                self.staged -= s.data.len();
                s.close(c)
            }
            live[id.0]
        })
    }
}
fn mode(rt: &mut JsRuntime, sync: bool, o: &JsVal) -> Result<Mode, JsVal> {
    let m = option(rt, o, "mode")?;
    if matches!(m, JsVal::Undefined) {
        return Ok(if sync { Mode::ReadWrite } else { Mode::Siloed });
    }
    match (sync, &*rt.checked_text(&m)?) {
        (true, "readwrite") => Ok(Mode::ReadWrite),
        (true, "read-only") => Ok(Mode::ReadOnly),
        (true, "readwrite-unsafe") => Ok(Mode::Unsafe),
        (false, "siloed") => Ok(Mode::Siloed),
        (false, "exclusive") => Ok(Mode::Exclusive),
        _ => Err(rt.throw_str("TypeError: Invalid file access mode")),
    }
}
pub(super) fn open(rt: &mut JsRuntime, h: Handle, opts: &JsVal, sync: bool) -> ResultVal {
    let keep = !sync && option(rt, opts, "keepExistingData")?.to_bool();
    let mode = mode(rt, sync, opts)?;
    let ticket = rt.indexed.ticket();
    let Answer::Data(data, _) = h.query(rt, Action::Open(h.path.clone(), ticket, mode, keep))?
    else {
        return Err(error(rt, "UnknownError"));
    };
    let mut s = Stream {
        bucket: h.bucket,
        ticket: Some(ticket),
        mode,
        data,
        position: 0,
        writer: None,
    };
    if s.data.len() + rt.indexed.files.writes.staged > broker::ORIGIN_LIMIT {
        s.close(rt.indexed.client.as_ref());
        return Err(error(rt, "QuotaExceededError"));
    }
    let id = instance(
        rt,
        if sync {
            "FileSystemSyncAccessHandle"
        } else {
            "FileSystemWritableFileStream"
        },
    );
    let streams = &mut rt.indexed.files.writes;
    streams.staged += s.data.len();
    streams.files.insert(id, s);
    Ok(JsVal::Object(id))
}

enum Change {
    Bytes(Vec<u8>, Option<u64>),
    Seek(u64),
    Truncate(u64),
}
fn offset(rt: &mut JsRuntime, v: &JsVal) -> Result<u64, JsVal> {
    unsigned(rt, v, 18446744073709551616.)
}
fn bytes(rt: &mut JsRuntime, v: &JsVal) -> Result<Vec<u8>, JsVal> {
    if let Some(b) = blob::read(rt, v) {
        if let JsVal::Object(id) = *v
            && let Some(h) = rt.indexed.files.snapshots.get(&id).cloned()
        {
            h.query(rt, Action::Get(h.path.clone(), false, false))?;
        }
        if b.bytes().len() > broker::DATABASE_LIMIT {
            return Err(error(rt, "QuotaExceededError"));
        }
        return Ok(b.bytes().to_vec());
    }
    if let Some(src) = rt.extract_buffer_source(v) {
        return Ok(src);
    }
    if v.is_nullish() {
        return Err(rt.throw_str("TypeError: Missing write data"));
    }
    Ok(rt.checked_text(v)?.as_bytes().to_vec())
}
fn parse(rt: &mut JsRuntime, k: &str, args: &[JsVal]) -> Result<Change, JsVal> {
    required(rt, args, 1)?;
    let v = &args[0];
    if k == "seek" {
        return offset(rt, v).map(Change::Seek);
    }
    if k == "truncate" {
        return offset(rt, v).map(Change::Truncate);
    }
    if let JsVal::Object(o) = *v
        && !matches!(
            rt.heap[o.0].kind,
            ObjectKind::ArrayBuffer(_)
                | ObjectKind::TypedArray { .. }
                | ObjectKind::DataView { .. }
                | ObjectKind::Blob(_)
        )
    {
        let data = rt.get_prop(v, "data")?;
        let pos = rt.get_prop(v, "position")?;
        let size = rt.get_prop(v, "size")?;
        let ty = rt.get_prop(v, "type")?;
        match &*rt.checked_text(&ty)? {
            "write" if !matches!(data, JsVal::Undefined) => {
                let at = if pos.is_nullish() {
                    None
                } else {
                    Some(offset(rt, &pos)?)
                };
                return Ok(Change::Bytes(bytes(rt, &data)?, at));
            }
            "seek" if !pos.is_nullish() => return offset(rt, &pos).map(Change::Seek),
            "truncate" if !size.is_nullish() => return offset(rt, &size).map(Change::Truncate),
            "write" | "seek" | "truncate" => return Err(error(rt, "SyntaxError")),
            _ => return Err(rt.throw_str("TypeError: Unknown write operation")),
        }
    }
    Ok(Change::Bytes(bytes(rt, v)?, None))
}
fn update(rt: &mut JsRuntime, id: ObjId, change: Change) -> ResultVal {
    let handles = &mut rt.indexed.files.writes;
    let Some(stream) = handles.files.get_mut(&id).filter(|s| s.ticket.is_some()) else {
        return Err(illegal(rt));
    };
    let old = stream.data.len();
    let len = match &change {
        Change::Seek(pos) => {
            stream.position = *pos;
            return Ok(JsVal::Undefined);
        }
        Change::Truncate(size) => *size,
        Change::Bytes(data, pos) => pos
            .unwrap_or(stream.position)
            .saturating_add(data.len() as u64)
            .max(old as u64),
    };
    if len > broker::DATABASE_LIMIT as u64
        || handles.staged - old + len as usize > broker::ORIGIN_LIMIT
    {
        return Err(error(rt, "QuotaExceededError"));
    }
    let len = len as usize;
    if len > old && stream.data.try_reserve_exact(len - old).is_err() {
        return Err(error(rt, "QuotaExceededError"));
    }
    stream.data.resize(len, 0);
    handles.staged = handles.staged - old + len;
    match change {
        Change::Truncate(size) => stream.position = stream.position.min(size),
        Change::Bytes(data, pos) => {
            let at = pos.unwrap_or(stream.position) as usize;
            stream.data[at..at + data.len()].copy_from_slice(&data);
            stream.position = (at + data.len()) as u64;
        }
        Change::Seek(_) => unreachable!(),
    }
    Ok(JsVal::Undefined)
}
fn finish(rt: &mut JsRuntime, id: ObjId, commit: bool, reason: Option<JsVal>) -> ResultVal {
    let streams = &mut rt.indexed.files.writes;
    let Some(s) = streams.files.get_mut(&id) else {
        return Err(illegal(rt));
    };
    let Some(ticket) = s.ticket else {
        return Err(illegal(rt));
    };
    let data = std::mem::take(&mut s.data);
    streams.staged -= data.len();
    let bucket = s.bucket;
    let promise = s
        .writer
        .and_then(|o| streams.writers.get(&o))
        .map(|w| w.closed);
    let r = if commit {
        issue(rt, bucket, Action::Commit(ticket, data)).map(|_| JsVal::Undefined)
    } else {
        Ok(JsVal::Undefined)
    };
    rt.indexed
        .files
        .writes
        .files
        .get_mut(&id)
        .unwrap()
        .close(rt.indexed.client.as_ref());
    if let Some(p) = promise {
        let e = reason.or_else(|| r.as_ref().err().cloned());
        let reject = e.is_some();
        rt.settle_promise(p, e.unwrap_or(JsVal::Undefined), reject);
    }
    r
}
pub(crate) fn write(
    rt: &mut JsRuntime,
    t: JsVal,
    args: &[JsVal],
    k: &str,
    writer: bool,
) -> ResultVal {
    let id = receiver(rt, t)?;
    let streams = &rt.indexed.files.writes;
    let file = if writer {
        let Some(o) = streams.writers.get(&id).and_then(|w| w.stream) else {
            return Err(illegal(rt));
        };
        o
    } else {
        id
    };
    let Some(s) = streams.files.get(&file) else {
        return Err(illegal(rt));
    };
    if s.sync() || s.writer != writer.then_some(id) {
        return Err(illegal(rt));
    }
    if k == "abort" && s.ticket.is_none() {
        return Ok(JsVal::Undefined);
    }
    if s.ticket.is_none() {
        return Err(rt.throw_str("TypeError: File writer is closed"));
    }
    match k {
        "abort" => finish(rt, file, false, Some(arg(args, 0).clone())),
        "close" => finish(rt, file, true, None),
        _ => {
            let r = parse(rt, k, args).and_then(|change| update(rt, file, change));
            if let Err(e) = &r {
                let _ = finish(rt, file, false, Some(e.clone()));
            }
            r
        }
    }
}
pub(crate) fn acquire(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> ResultVal {
    let id = receiver(rt, t)?;
    let Some(s) = rt.indexed.files.writes.files.get(&id) else {
        return Err(illegal(rt));
    };
    if s.sync() || s.writer.is_some() {
        return Err(illegal(rt));
    }
    let closed = if s.ticket.is_some() {
        PromiseState::Pending
    } else {
        PromiseState::Fulfilled(JsVal::Undefined)
    };
    let closed = rt.create_promise(closed);
    let ready = rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
    let writer = instance(rt, "WritableStreamDefaultWriter");
    let streams = &mut rt.indexed.files.writes;
    streams.files.get_mut(&id).unwrap().writer = Some(writer);
    streams.writers.insert(
        writer,
        Writer {
            stream: Some(id),
            ready,
            closed,
        },
    );
    Ok(JsVal::Object(writer))
}
pub(crate) fn release(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> ResultVal {
    let id = receiver(rt, t)?;
    let streams = &mut rt.indexed.files.writes;
    let Some(w) = streams.writers.get_mut(&id) else {
        return Err(illegal(rt));
    };
    if let Some(s) = w.stream.take() {
        streams.files.get_mut(&s).unwrap().writer = None;
        let p = w.closed;
        let reason = rt.throw_str("TypeError: Writer released");
        rt.settle_promise(p, reason, true);
    }
    Ok(JsVal::Undefined)
}
pub(crate) fn prop(rt: &mut JsRuntime, t: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, t)?;
    let streams = &rt.indexed.files.writes;
    if let Some(s) = streams.files.get(&id) {
        return match k {
            "mode" => Ok(JsVal::str(s.mode.name())),
            "locked" if !s.sync() => Ok(JsVal::Bool(s.writer.is_some())),
            _ => Err(illegal(rt)),
        };
    }
    let Some(w) = streams.writers.get(&id) else {
        return Err(illegal(rt));
    };
    match k {
        "ready" => Ok(JsVal::Object(w.ready)),
        "closed" => Ok(JsVal::Object(w.closed)),
        "desiredSize" => {
            if let Some(s) = w.stream {
                Ok(number(u64::from(streams.files[&s].ticket.is_some())))
            } else {
                Err(illegal(rt))
            }
        }
        _ => Err(illegal(rt)),
    }
}
fn copy_back(rt: &mut JsRuntime, v: &JsVal, bytes: &[u8]) -> Result<(), JsVal> {
    let JsVal::Object(o) = *v else {
        return Err(illegal(rt));
    };
    let (storage, off, len) = match &rt.heap[o.0].kind {
        ObjectKind::ArrayBuffer(b) => (b, 0, b.len()),
        ObjectKind::DataView { view } | ObjectKind::TypedArray { view, .. } => (
            &view.buffer,
            view.byte_offset,
            rt.view_bytes(view).unwrap_or(0),
        ),
        _ => return Err(illegal(rt)),
    };
    let flags = rt.buffer_limits(storage);
    if bytes.len() > len || flags.detached || flags.immutable {
        return Err(illegal(rt));
    }
    storage.write(off, bytes);
    Ok(())
}
fn sync(rt: &mut JsRuntime, t: JsVal, a: &[JsVal], k: &str) -> ResultVal {
    let id = receiver(rt, t)?;
    let Some(s) = rt.indexed.files.writes.files.get(&id).filter(|s| s.sync()) else {
        return Err(illegal(rt));
    };
    if k == "close" {
        rt.indexed
            .files
            .writes
            .files
            .get_mut(&id)
            .unwrap()
            .close(rt.indexed.client.as_ref());
        return Ok(JsVal::Undefined);
    }
    let Some(ticket) = s.ticket else {
        return Err(error(rt, "InvalidStateError"));
    };
    let bucket = s.bucket;
    match k {
        "getSize" | "flush" => {
            let Answer::Size(size) = issue(rt, bucket, Action::Size(ticket))? else {
                return Err(error(rt, "UnknownError"));
            };
            Ok(if k == "getSize" {
                number(size)
            } else {
                JsVal::Undefined
            })
        }
        "truncate" => {
            let size = offset(rt, arg(a, 0))?;
            issue(rt, bucket, Action::Truncate(ticket, size))?;
            let s = rt.indexed.files.writes.files.get_mut(&id).unwrap();
            s.position = s.position.min(size);
            Ok(JsVal::Undefined)
        }
        _ => {
            required(rt, a, 1)?;
            let at = option(rt, arg(a, 1), "at")?;
            let position = if matches!(at, JsVal::Undefined) {
                rt.indexed.files.writes.files[&id].position
            } else {
                offset(rt, &at)?
            };
            let Some(data) = rt.extract_buffer_source(&a[0]) else {
                return Err(illegal(rt));
            };
            let len = if k == "read" {
                let Answer::Data(bytes, _) =
                    issue(rt, bucket, Action::Range(ticket, position, data.len()))?
                else {
                    return Err(error(rt, "UnknownError"));
                };
                copy_back(rt, &a[0], &bytes)?;
                bytes.len()
            } else {
                let len = data.len();
                issue(rt, bucket, Action::Write(ticket, position, data))?;
                len
            };
            rt.indexed.files.writes.files.get_mut(&id).unwrap().position =
                position.saturating_add(len as u64);
            Ok(number(len as u64))
        }
    }
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, stream) = interface(rt, "FileSystemWritableFileStream", false);
    getters!(rt, stream, prop, "mode");
    macro_rules! methods{
        ($owner:expr,$writer:literal,$($name:literal),+)=>{$(
            rt.set_native_method($owner,$name,|rt,t,a|{
                let r=write(rt,t,a,$name,$writer);
                buckets::task(rt,r)
            });
        )+};
    }
    methods!(stream, false, "write", "seek", "truncate");
    idl::finish(
        rt,
        "FileSystemWritableFileStream",
        Some("WritableStream"),
        0,
        "write seek truncate",
        "",
    );
    if rt.workers.dedicated() {
        let (_, s) = interface(rt, "FileSystemSyncAccessHandle", false);
        getters!(rt, s, prop, "mode");
        macro_rules! methods{($($name:literal),+)=>{$(rt.set_native_method(s,$name,|rt,t,a|sync(rt,t,a,$name));)+};}
        methods!("getSize", "read", "write", "truncate", "flush", "close");
        idl::finish(
            rt,
            "FileSystemSyncAccessHandle",
            None,
            0,
            "truncate read write",
            "",
        );
    }
}
