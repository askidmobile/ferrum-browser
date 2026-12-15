//! IDB operations split into synchronous Web IDL argument conversion and a
//! queued database step. Retain structured data, never user-owned live objects.
use super::*;
use crate::structured::Snapshot;

pub(super) fn queue(
    rt: &mut JsRuntime,
    src: &Source,
    owner: ObjId,
    repeat: Option<ObjId>,
    action: Action,
) -> ResultVal {
    let t = &rt.indexed.transactions[&src.tx];
    let size = match &action {
        Action::Put { key, value, .. } => value.size + key.as_ref().map_or(0, Key::size),
        Action::Read { range, .. } | Action::Delete(range) => {
            range.lower.as_ref().map_or(0, Key::size) + range.upper.as_ref().map_or(0, Key::size)
        }
        Action::Iterate { .. } | Action::Clear => 0,
    };
    if size + t.bytes > 2 * broker::DATABASE_LIMIT || t.queue.len() >= 32768 {
        return Err(error(rt, "QuotaExceededError"));
    }
    let request = if let Some(id) = repeat {
        rt.indexed.requests.get_mut(&id).unwrap().done = None;
        id
    } else {
        let id = instance(rt, "IDBRequest");
        rt.indexed.requests.insert(
            id,
            Request {
                tx: Some(src.tx),
                source: Some(owner),
                done: None,
            },
        );
        id
    };
    let t = rt.indexed.transactions.get_mut(&src.tx).unwrap();
    t.bytes += size;
    t.queue.push_back(Pending::Request(Work {
        request,
        store: src.store,
        index: src.index,
        size,
        action,
    }));
    Ok(JsVal::Object(request))
}
fn capture(rt: &mut JsRuntime, tx: ObjId, v: &JsVal) -> Result<Snapshot, JsVal> {
    // Getters encountered by structured cloning must not be able to insert
    // requests into this transaction between validation and queueing.
    rt.indexed.transactions.get_mut(&tx).unwrap().active = false;
    let result = Snapshot::capture(rt, v, data::VALUE_LIMIT);
    let t = rt.indexed.transactions.get_mut(&tx).unwrap();
    if t.alive() {
        t.active = true;
    }
    result
}
pub(super) fn put(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], add: bool) -> ResultVal {
    let id = receiver(rt, this.clone())?;
    required(rt, a, 1)?;
    let s = handles::resolve(rt, this, false)?;
    handles::active(rt, &s, true)?;
    let path = rt.indexed.transactions[&s.tx]
        .store(s.store)
        .unwrap()
        .path
        .clone();
    let inline = !matches!(path, Path::Absent);
    let supplied = !matches!(arg(a, 1), JsVal::Undefined);
    if inline && supplied || !inline && !supplied && !s.auto {
        return Err(error(rt, "DataError"));
    }
    let mut key = if supplied {
        Some(key::convert(rt, &a[1])?)
    } else {
        None
    };
    handles::active(rt, &s, true)?;
    let mut value = capture(rt, s.tx, &a[0])?;
    handles::active(rt, &s, true)?;
    if inline {
        key = value.extract(&path).map_err(|_| error(rt, "DataError"))?;
        if key.is_none() && (!s.auto || !value.inject(&path, None)) {
            return Err(error(rt, "DataError"));
        }
    }
    queue(rt, &s, id, None, Action::Put { key, value, add })
}
pub(super) fn update(
    rt: &mut JsRuntime,
    src: &Source,
    owner: ObjId,
    pk: Key,
    input: &JsVal,
) -> ResultVal {
    let value = capture(rt, src.tx, input)?;
    handles::active(rt, src, true)?;
    let path = &rt.indexed.transactions[&src.tx]
        .store(src.store)
        .unwrap()
        .path;
    if !matches!(path, Path::Absent) && value.extract(path).ok().flatten().as_ref() != Some(&pk) {
        return Err(error(rt, "DataError"));
    }
    queue(
        rt,
        src,
        owner,
        None,
        Action::Put {
            value,
            key: Some(pk),
            add: false,
        },
    )
}
pub(super) fn remove(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    let id = receiver(rt, this.clone())?;
    required(rt, a, 1)?;
    let s = handles::resolve(rt, this, false)?;
    handles::active(rt, &s, true)?;
    let query = Range::query(rt, &a[0], true)?;
    handles::active(rt, &s, true)?;
    queue(rt, &s, id, None, Action::Delete(query))
}
pub(super) fn clear(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let id = receiver(rt, this.clone())?;
    let s = handles::resolve(rt, this, false)?;
    handles::active(rt, &s, true)?;
    queue(rt, &s, id, None, Action::Clear)
}
pub(super) fn direction(rt: &mut JsRuntime, v: &JsVal) -> Result<Direction, JsVal> {
    if matches!(v, JsVal::Undefined) {
        return Ok(Direction::Next);
    }
    Ok(match &*rt.checked_text(v)? {
        "next" => Direction::Next,
        "prev" => Direction::Prev,
        "nextunique" => Direction::NextUnique,
        "prevunique" => Direction::PrevUnique,
        _ => return Err(rt.throw_str("TypeError: invalid cursor direction")),
    })
}
pub(super) fn resolve(rt: &mut JsRuntime, id: ObjId) -> Result<Source, JsVal> {
    let Some(s) = rt.indexed.sources.get(&id).cloned() else {
        return Err(illegal(rt));
    };
    handles::active(rt, &s, false)?;
    Ok(s)
}
fn read(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], output: Output) -> ResultVal {
    let id = receiver(rt, this)?;
    let single = matches!(output, Output::Value | Output::Key);
    if single {
        required(rt, a, 1)?;
    }
    let mut query = arg(a, 0).clone();
    let mut count = arg(a, 1).clone();
    let mut dir = Direction::Next;
    let multiple = matches!(output, Output::Keys | Output::Values | Output::Records);
    if output == Output::Records
        || multiple
            && matches!(query,JsVal::Object(o) if
        matches!(rt.heap[o.0].kind,ObjectKind::Ordinary|ObjectKind::Proxy{..}|ObjectKind::RevokedProxy{..}))
    {
        count = option(rt, &query, "count")?;
        let v = option(rt, &query, "direction")?;
        dir = direction(rt, &v)?;
        query = option(rt, &query, "query")?;
    }
    let limit = if single {
        1
    } else if multiple && !matches!(count, JsVal::Undefined) {
        match unsigned(rt, &count, 4294967296.)? {
            0 => usize::MAX,
            n => n as usize,
        }
    } else {
        usize::MAX
    };
    let s = resolve(rt, id)?;
    let range = Range::query(rt, &query, single)?;
    handles::active(rt, &s, false)?;
    queue(
        rt,
        &s,
        id,
        None,
        Action::Read {
            range,
            output,
            direction: dir,
            limit,
        },
    )
}
pub(super) fn install(rt: &mut JsRuntime, p: ObjId) {
    rt.set_native_method(p, "get", |rt, t, a| read(rt, t, a, Output::Value));
    rt.set_native_method(p, "getKey", |rt, t, a| read(rt, t, a, Output::Key));
    rt.set_native_method(p, "getAll", |rt, t, a| read(rt, t, a, Output::Values));
    rt.set_native_method(p, "getAllKeys", |rt, t, a| read(rt, t, a, Output::Keys));
    rt.set_native_method(p, "getAllRecords", |rt, t, a| {
        read(rt, t, a, Output::Records)
    });
    rt.set_native_method(p, "count", |rt, t, a| read(rt, t, a, Output::Count));
    rt.set_native_method(p, "openCursor", |rt, t, a| cursor::open(rt, t, a, true));
    rt.set_native_method(p, "openKeyCursor", |rt, t, a| cursor::open(rt, t, a, false));
}
pub(super) fn restore(rt: &mut JsRuntime, packet: &[u8]) -> ResultVal {
    let graph = data::read(packet).map_err(|e| error(rt, e))?;
    if !graph.allowed(rt) {return Err(error(rt,"DataCloneError"))}
    Ok(graph.restore(rt))
}
fn project(rt: &mut JsRuntime, hit: &data::Hit, output: Output) -> ResultVal {
    if matches!(output, Output::Keys | Output::Key) {
        return Ok(hit.pk.js(rt));
    }
    let value = restore(rt, &hit.packet)?;
    if output != Output::Records {
        return Ok(value);
    }
    let obj = instance(rt, "IDBRecord");
    let values = [hit.key.js(rt), hit.pk.js(rt), value];
    rt.indexed.records.insert(obj, values);
    Ok(JsVal::Object(obj))
}
pub(super) fn execute(rt: &mut JsRuntime, id: ObjId, w: Work) -> ResultVal {
    let tx = rt.indexed.transactions.get_mut(&id).unwrap();
    let db = tx.image.as_mut().unwrap();
    match w.action {
        Action::Read {
            range,
            output,
            direction,
            limit,
        } => {
            let table = match db.table(w.store) {
                Ok(t) => t,
                Err(e) => return Err(error(rt, e)),
            };
            if output == Output::Count {
                return Ok(JsVal::Number(table.count(w.index, &range) as f64));
            }
            let values = !matches!(output, Output::Key | Output::Keys);
            let hits = table
                .select(w.index, &range, direction, None, 0, limit, values)
                .map_err(|e| error(rt, e))?;
            if matches!(output, Output::Key | Output::Value) {
                return match hits.first() {
                    None => Ok(JsVal::Undefined),
                    Some(hit) => project(rt, hit, output),
                };
            }
            let mut result = Vec::with_capacity(hits.len());
            for h in hits {
                if crate::interrupt::requested() {
                    return Err(error(rt, "AbortError"));
                }
                result.push(project(rt, &h, output)?);
            }
            Ok(JsVal::Object(rt.alloc_array(result)))
        }
        Action::Iterate { cursor, seek, skip } => {
            cursor::execute(rt, id, cursor, w.store, w.index, seek, skip)
        }
        Action::Put { key, value, add } => {
            tx.dirty = true;
            let Some(s) = db.schema.store(w.store).cloned() else {
                return Err(error(rt, "InvalidStateError"));
            };
            let key = db
                .table_mut(w.store)
                .and_then(|t| t.put(&s, key, value, add))
                .map_err(|e| error(rt, e))?;
            Ok(key.js(rt))
        }
        action => {
            tx.dirty = true;
            let table = match db.table_mut(w.store) {
                Ok(t) => t,
                Err(e) => return Err(error(rt, e)),
            };
            match action {
                Action::Clear => table.clear(),
                Action::Delete(r) => table.delete(&r),
                _ => unreachable!(),
            }
            Ok(JsVal::Undefined)
        }
    }
}
