//! IDB factory and ordered connection queue. Upgrade listeners run with an
//! active versionchange transaction before the open request can succeed.
use super::*;
use crate::{events, value::PromiseState};

fn ensure(rt: &mut JsRuntime, this: JsVal) -> Result<u64, JsVal> {
    let Some(bucket) = rt.indexed.buckets.factory(rt, &this) else {
        return Err(illegal(rt));
    };
    if let JsVal::Object(o) = this {
        let r = rt.heap.get(o.0).map_or(0, |obj| obj.realm);
        if r != 0 && !rt.realms.is_active(r) {
            return Err(error(rt, "InvalidStateError"));
        }
    }
    attach(rt)?;
    Ok(bucket)
}
pub(super) fn attach(rt: &mut JsRuntime) -> Result<(), JsVal> {
    if rt.frames.opaque || !matches!(rt.base_url.scheme.as_str(), "http" | "https") {
        return Err(error(rt, "SecurityError"));
    }
    if rt.realms.current != 0 && !rt.realms.is_active(rt.realms.current) {
        return Err(error(rt, "InvalidStateError"));
    }
    if rt.indexed.client.is_none() {
        let partition = rt
            .indexed
            .partition
            .clone()
            .unwrap_or_else(|| rt.base_url.origin());
        rt.indexed.client = Client::connect(
            &rt.indexed.profile,
            partition,
            rt.http_client.renderer.as_ref(),
            &rt.base_url,
        );
    }
    if rt.indexed.client.is_none() {
        return Err(error(rt, "SecurityError"));
    }
    if rt.indexed.jobs.len() >= 1024 {
        return Err(error(rt, "QuotaExceededError"));
    }
    Ok(())
}

fn open(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], delete: bool) -> ResultVal {
    required(rt, a, 1)?;
    let name = name(rt, &a[0])?;
    let version = if delete {
        None
    } else if matches!(arg(a, 1), JsVal::Undefined) {
        Some(0)
    } else {
        let v = unsigned(rt, &a[1], 9007199254740992.0)?;
        if v == 0 {
            return Err(rt.throw_str("TypeError: version must be positive"));
        }
        Some(v)
    };
    let name = Address {
        label: name,
        bucket: ensure(rt, this)?,
    };
    let ticket = rt.indexed.ticket();
    let request = instance(rt, "IDBOpenDBRequest");
    rt.indexed.requests.insert(
        request,
        Request {
            tx: None,
            source: None,
            done: None,
        },
    );
    rt.indexed.jobs.push_back(Job::Open {
        request,
        name,
        ticket,
        version,
        blocked: false,
    });
    Ok(JsVal::Object(request))
}
fn databases(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let result = ensure(rt, this);
    let p = rt.create_promise(PromiseState::Pending);
    if let Ok(bucket) = result {
        // Capture the catalog at invocation, even if an in-progress
        // version change commits before the promise gets its turn.
        let reply = rt.indexed.send(
            &Address {
                label: String::new(),
                bucket,
            },
            Op::List,
        );
        rt.indexed.jobs.push_back(Job::List(p, reply))
    } else if let Err(e) = result {
        rt.settle_promise(p, e, true)
    }
    Ok(JsVal::Object(p))
}
pub(super) fn list(rt: &mut JsRuntime, p: ObjId, reply: Reply) {
    if let Reply::List(entries) = reply {
        let values = entries
            .into_iter()
            .map(|(name, v)| {
                let item = rt.alloc_plain_obj();
                rt.set_prop_raw(item, "name", symbols::key(&name));
                rt.set_prop_raw(item, "version", number(v));
                JsVal::Object(item)
            })
            .collect();
        let array = rt.alloc_array(values);
        rt.settle_promise(p, JsVal::Object(array), false);
    } else {
        let e = error(rt, "UnknownError");
        rt.settle_promise(p, e, true);
    }
    rt.drain_microtasks();
}

fn connect(
    rt: &mut JsRuntime,
    name: Address,
    ticket: u64,
    version: u64,
    rev: u64,
    data: Database,
) -> ObjId {
    let db = instance(rt, "IDBDatabase");
    let names = handles::list(rt, data.schema.stores.iter().map(|s| s.name.clone()));
    rt.indexed.connections.insert(
        db,
        Connection {
            ticket,
            name,
            version,
            revision: rev,
            names,
            data: Rc::new(data),
            upgrade: None,
            closing: false,
            closed: false,
        },
    );
    db
}
pub(super) fn process(
    rt: &mut JsRuntime,
    req: ObjId,
    name: Address,
    ticket: u64,
    version: Option<u64>,
    blocked: bool,
) -> bool {
    let result = match rt.indexed.send(&name, Op::Open(ticket, version)) {
        Reply::Opened(version, revision, bytes) => match Database::decode(&bytes) {
            Ok(data) => Ok(JsVal::Object(connect(
                rt, name, ticket, version, revision, data,
            ))),
            Err(e) => {
                rt.indexed.send(&name, Op::Close(ticket));
                Err(error(rt, e))
            }
        },
        Reply::Upgrade(old, new, bytes) => {
            let decoded = if old == 0 {
                Ok(Database::default())
            } else {
                Database::decode(&bytes)
            };
            if let Ok(data) = decoded {
                let db = connect(rt, name, ticket, new, 0, data);
                let tx = transaction::upgrade(rt, db, req, old);
                let request = rt.indexed.requests.get_mut(&req).unwrap();
                request.tx = Some(tx);
                request.done = Some(Ok(JsVal::Object(db)));
                if version_event(rt, req, "upgradeneeded", old, Some(new)) {
                    transaction::fail(rt, tx, "AbortError")
                }
                return true;
            }
            rt.indexed.send(&name, Op::FinishUpgrade(ticket, None));
            Err(error(rt, "UnknownError"))
        }
        Reply::Done(old) if version.is_none() => {
            rt.indexed.requests.get_mut(&req).unwrap().done = Some(Ok(JsVal::Undefined));
            version_event(rt, req, "success", old, None);
            return true;
        }
        r @ (Reply::Wait | Reply::Blocked(_)) => {
            let fire = !blocked && matches!(r, Reply::Blocked(_));
            rt.indexed.jobs.push_back(Job::Open {
                request: req,
                name,
                ticket,
                version,
                blocked: blocked || fire,
            });
            if fire && let Reply::Blocked(old) = r {
                version_event(rt, req, "blocked", old, version);
            }
            return fire;
        }
        Reply::Version => Err(error(rt, "VersionError")),
        Reply::Quota => Err(error(rt, "QuotaExceededError")),
        _ => Err(error(rt, "UnknownError")),
    };
    finish(rt, req, result);
    true
}
pub(super) fn finish(rt: &mut JsRuntime, req: ObjId, result: ResultVal) {
    let failed = result.is_err();
    let r = rt.indexed.requests.get_mut(&req).unwrap();
    r.done = Some(result);
    r.tx = None;
    fire(
        rt,
        req,
        if failed { "error" } else { "success" },
        failed,
        failed,
    );
}

fn dispatch(rt: &mut JsRuntime, target: ObjId, ev: ObjId) -> (bool, bool) {
    let current = rt.indexed.requests.get(&target).and_then(|r| r.tx);
    let outer = std::mem::replace(&mut rt.indexed.dispatch_tx, current);
    let result = events::dispatch_checked(rt, target, ev);
    rt.indexed.dispatch_tx = outer;
    if let Some(t) = current.and_then(|id| rt.indexed.transactions.get_mut(&id)) {
        t.active = false;
    }
    result
}
pub(super) fn fire(
    rt: &mut JsRuntime,
    target: ObjId,
    name: &str,
    bubbles: bool,
    cancelable: bool,
) -> (bool, bool) {
    let ev = events::create_as(rt, "Event", name, true);
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(bubbles));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(cancelable));
    dispatch(rt, target, ev)
}
fn version_event(rt: &mut JsRuntime, target: ObjId, ty: &str, old: u64, new: Option<u64>) -> bool {
    let ev = events::create_as(rt, "IDBVersionChangeEvent", ty, true);
    rt.indexed
        .versions
        .insert(ev, [number(old), new.map_or(JsVal::Null, number)]);
    dispatch(rt, target, ev).1
}
fn event(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let ty = rt.checked_text(&args[0])?;
    let ev = events::create_as(rt, "IDBVersionChangeEvent", &ty, false);
    let options = arg(args, 1);
    for k in ["bubbles", "cancelable", "composed"] {
        let v = option(rt, options, k)?.to_bool();
        rt.set_prop_raw(ev, k, JsVal::Bool(v));
    }
    let mut versions = [JsVal::Null, JsVal::Null];
    for (idx, k) in ["newVersion", "oldVersion"].into_iter().enumerate() {
        let v = option(rt, options, k)?;
        let n = if k == "newVersion" && v.is_nullish() {
            JsVal::Null
        } else {
            let n = rt.number_checked(&v)?;
            JsVal::Number(if n.is_finite() {
                n.trunc().rem_euclid(18446744073709551616.)
            } else {
                0.
            })
        };
        versions[1 - idx] = n;
    }
    rt.indexed.versions.insert(ev, versions);
    Ok(JsVal::Object(ev))
}
pub(super) fn poll(rt: &mut JsRuntime) -> bool {
    if !rt.indexed.poll_due() {
        return false;
    }
    rt.indexed.last_poll = Some(Instant::now());
    let targets: Vec<_> = rt
        .indexed
        .connections
        .iter()
        .filter_map(|(&db, c)| (!c.closed && c.upgrade.is_none()).then_some(db))
        .collect();
    let mut ran = false;
    for db in targets {
        let realm = rt.heap.get(db.0).map_or(0, |o| o.realm);
        let Some(c) = rt.indexed.connections.get(&db) else {
            continue;
        };
        if c.closed {
            continue;
        }
        if realm != 0 && !rt.realms.is_active(realm) {
            if let Some(c) = rt.indexed.connections.get_mut(&db) {
                c.closing = true;
                c.closed = true;
                let (label, bucket, ticket) = (c.name.label.clone(), c.name.bucket, c.ticket);
                if let Some(client) = &rt.indexed.client {
                    client.issue(&label, bucket, Op::Close(ticket));
                }
            }
            continue;
        }
        let old = c.version;
        match rt.indexed.send(&c.name, Op::Poll(c.ticket)) {
            Reply::Change(new) if !c.closing => {
                rt.with_realm(realm, |rt| {
                    version_event(rt, db, "versionchange", old, new);
                });
                ran = true;
            }
            Reply::Closed | Reply::Error => {
                rt.with_realm(realm, |rt| {
                    force_close(rt, db);
                });
                ran = true;
            }
            _ => {}
        }
    }
    ran
}
pub(super) fn force_close(rt: &mut JsRuntime, db: ObjId) {
    let Some(c) = rt.indexed.connections.get_mut(&db) else {
        return;
    };
    if c.closed {
        return;
    }
    c.closing = true;
    let tasks: Vec<_> = rt
        .indexed
        .transactions
        .iter()
        .filter_map(|(&id, t)| (!t.finished && t.db == db).then_some(id))
        .collect();
    for id in tasks {
        transaction::fail(rt, id, "AbortError");
    }
    maybe_close(rt, db);
    fire(rt, db, "close", false, false);
}
pub(super) fn maybe_close(rt: &mut JsRuntime, db: ObjId) {
    let c = &rt.indexed.connections[&db];
    if !c.closing
        || c.closed
        || rt
            .indexed
            .transactions
            .values()
            .any(|t| t.db == db && !t.finished)
    {
        return;
    }
    rt.indexed.send(&c.name, Op::Close(c.ticket));
    let c = rt.indexed.connections.get_mut(&db).unwrap();
    c.closed = true;
    // Keep schema attributes readable, release all payloads.
    c.data = Rc::new(Database::metadata(c.data.schema.clone()));
}
fn close(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(c) = rt.indexed.connections.get_mut(&id) else {
        return Err(illegal(rt));
    };
    c.closing = true;
    maybe_close(rt, id);
    Ok(JsVal::Undefined)
}
fn db_get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(c) = rt.indexed.connections.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "name" => symbols::key(&c.name.label),
        "version" => number(c.version),
        _ => JsVal::Object(c.names),
    })
}
fn request_get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(r) = rt.indexed.requests.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "source" => object(r.source),
        "transaction" => object(r.tx),
        "readyState" => JsVal::str(if r.done.is_some() { "done" } else { "pending" }),
        _ => match (&r.done, k) {
            (None, _) => return Err(error(rt, "InvalidStateError")),
            (Some(Ok(v)), "result") | (Some(Err(v)), "error") => v.clone(),
            (Some(Ok(_)), _) => JsVal::Null,
            _ => JsVal::Undefined,
        },
    })
}
pub(super) fn install(rt: &mut JsRuntime, p: ObjId) {
    rt.set_native_method(p, "open", |rt, this, a| open(rt, this, a, false));
    rt.set_native_method(p, "deleteDatabase", |rt, this, a| open(rt, this, a, true));
    rt.set_native_method(p, "databases", databases);
    let (_, r) = interface(rt, "IDBRequest", true);
    getters!(
        rt,
        r,
        request_get,
        "source",
        "transaction",
        "readyState",
        "error",
        "result"
    );
    let (_, o) = interface(rt, "IDBOpenDBRequest", true);
    rt.heap[o.0].proto = Some(r);
    let (_, db) = interface(rt, "IDBDatabase", true);
    getters!(rt, db, db_get, "name", "version", "objectStoreNames");
    rt.set_native_method(db, "close", close);
    rt.set_native_method(db, "transaction", transaction::start);
    rt.set_native_method(db, "createObjectStore", store::create);
    rt.set_native_method(db, "deleteObjectStore", store::remove);
    let (_, ev) = crate::channels::interface(rt, "IDBVersionChangeEvent", event, false);
    getters!(rt, ev, version_get, "oldVersion", "newVersion");
    handlers!(rt, r, "request", "onsuccess", "onerror");
    handlers!(rt, o, "open", "onblocked", "onupgradeneeded");
    handlers!(
        rt,
        db,
        "database",
        "onabort",
        "onclose",
        "onerror",
        "onversionchange"
    );
}

fn version_get(rt: &mut JsRuntime, this: JsVal, key: &str) -> ResultVal {
    if let JsVal::Object(id) = this
        && let Some(v) = rt.indexed.versions.get(&id)
    {
        Ok(v[usize::from(key == "newVersion")].clone())
    } else {
        Err(illegal(rt))
    }
}
