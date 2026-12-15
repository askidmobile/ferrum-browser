//! Turn-based transaction scheduling. A transaction is active during creation
//! and its own request events, including their promise microtasks. Every other
//! JS task observes it as inactive. Terminal events run after durable commit.
use super::*;

fn get(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(t) = rt.indexed.transactions.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "mode" => JsVal::str(match t.mode {
            Mode::Read => "readonly",
            Mode::Write => "readwrite",
            Mode::Upgrade => "versionchange",
        }),
        "db" => JsVal::Object(t.db),
        "objectStoreNames" => JsVal::Object(t.names),
        "error" => t.error.clone(),
        _ => JsVal::str(&t.durability),
    })
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = interface(rt, "IDBTransaction", true);
    getters!(
        rt,
        p,
        get,
        "mode",
        "db",
        "objectStoreNames",
        "error",
        "durability"
    );
    handlers!(rt, p, "transaction", "onerror", "onabort", "oncomplete");
    rt.set_native_method(p, "objectStore", |rt, this, args| {
        let id = receiver(rt, this)?;
        required(rt, args, 1)?;
        let n = name(rt, &args[0])?;
        let Some(t) = rt.indexed.transactions.get(&id) else {
            return Err(illegal(rt));
        };
        if !t.alive() {
            return Err(error(rt, "InvalidStateError"));
        }
        let Some(store) = t.schema().find(&n) else {
            return Err(error(rt, "NotFoundError"));
        };
        handles::source(rt, id, store, None)
    });
    rt.set_native_method(p, "abort", |rt, this, _| {
        let id = receiver(rt, this)?;
        let Some(t) = rt.indexed.transactions.get_mut(&id) else {
            return Err(illegal(rt));
        };
        if !t.alive() {
            return Err(error(rt, "InvalidStateError"));
        }
        t.aborting = true;
        t.active = false;
        rollback(rt, id);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(p, "commit", |rt, this, _| {
        let id = receiver(rt, this)?;
        let Some(t) = rt.indexed.transactions.get_mut(&id) else {
            return Err(illegal(rt));
        };
        if !t.active || !t.alive() {
            return Err(error(rt, "InvalidStateError"));
        }
        t.committing = true;
        t.active = false;
        Ok(JsVal::Undefined)
    });
}
fn create(
    rt: &mut JsRuntime,
    db: ObjId,
    mode: Mode,
    scope: Vec<u64>,
    durability: String,
    upgrade: Option<(ObjId, u64)>,
) -> ObjId {
    let connection = &rt.indexed.connections[&db];
    let schema = connection.data.schema.clone();
    let (ticket, image) = if mode == Mode::Upgrade {
        (connection.ticket, Some((*connection.data).clone()))
    } else {
        (rt.indexed.ticket(), None)
    };
    let names = handles::list(
        rt,
        schema
            .stores
            .iter()
            .filter(|s| mode == Mode::Upgrade || scope.contains(&s.id))
            .map(|s| s.name.clone()),
    );
    let tx = instance(rt, "IDBTransaction");
    let t = Transaction {
        ticket,
        db,
        scope,
        mode,
        durability,
        schema,
        image,
        active: true,
        committing: false,
        aborting: false,
        finished: false,
        error: JsVal::Null,
        queue: VecDeque::new(),
        bytes: 0,
        dirty: mode == Mode::Upgrade,
        names,
        sources: HashMap::new(),
        upgrade,
    };
    rt.indexed.transactions.insert(tx, t);
    rt.indexed.jobs.push_back(Job::Transaction(tx));
    tx
}
pub(super) fn upgrade(rt: &mut JsRuntime, db: ObjId, request: ObjId, old: u64) -> ObjId {
    let tx = create(
        rt,
        db,
        Mode::Upgrade,
        Vec::new(),
        "default".into(),
        Some((request, old)),
    );
    rt.indexed.connections.get_mut(&db).unwrap().upgrade = Some(tx);
    tx
}
pub(super) fn start(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    required(rt, args, 1)?;
    let db = receiver(rt, this)?;
    let mut names = Vec::new();
    let list = &args[0];
    if matches!(list, JsVal::Object(_))
        && matches!(rt.get_prop(list, "@@iterator")?, JsVal::Object(_))
    {
        for v in rt.iterable_to_vec(list)? {
            names.push(name(rt, &v)?)
        }
    } else {
        names.push(name(rt, list)?);
    }
    let mode = if matches!(arg(args, 1), JsVal::Undefined) {
        Mode::Read
    } else {
        match &*rt.checked_text(&args[1])? {
            "readonly" => Mode::Read,
            "readwrite" => Mode::Write,
            "versionchange" => Mode::Upgrade,
            _ => return Err(rt.throw_str("TypeError: invalid transaction mode")),
        }
    };
    let durability = match option(rt, arg(args, 2), "durability")? {
        JsVal::Undefined => "default".into(),
        v => match &*rt.checked_text(&v)? {
            d @ ("default" | "relaxed" | "strict") => d.to_owned(),
            _ => return Err(rt.throw_str("TypeError: invalid durability")),
        },
    };
    let Some(c) = rt.indexed.connections.get(&db) else {
        return Err(illegal(rt));
    };
    if c.closing || c.closed || c.upgrade.is_some() {
        return Err(error(rt, "InvalidStateError"));
    }
    if names.is_empty() {
        return Err(error(rt, "InvalidAccessError"));
    }
    if rt.indexed.jobs.len() >= 1024 {
        return Err(error(rt, "QuotaExceededError"));
    }
    let mut scope = Vec::new();
    for n in names {
        let Some(id) = c.data.schema.find(&n) else {
            return Err(error(rt, "NotFoundError"));
        };
        if !scope.contains(&id) {
            scope.push(id);
        }
    }
    if mode == Mode::Upgrade {
        return Err(rt.throw_str("TypeError: versionchange requires an upgrade"));
    }
    Ok(JsVal::Object(create(rt, db, mode, scope, durability, None)))
}

fn rollback(rt: &mut JsRuntime, id: ObjId) {
    let tx = rt.indexed.transactions.get_mut(&id).unwrap();
    tx.image = None;
    if let Some((_, old)) = tx.upgrade {
        let db = rt.indexed.connections.get_mut(&tx.db).unwrap();
        db.version = old;
        tx.schema = db.data.schema.clone();
        handles::refresh_schema(rt, id);
    }
}
pub(super) fn fail(rt: &mut JsRuntime, id: ObjId, why: &str) {
    let e = error(rt, why);
    let Some(t) = rt.indexed.transactions.get_mut(&id) else {
        return;
    };
    if t.finished || t.aborting {
        return;
    }
    t.aborting = true;
    t.error = e;
    t.active = false;
    rollback(rt, id)
}
fn terminal(rt: &mut JsRuntime, id: ObjId, committed: bool) {
    let t = rt.indexed.transactions.get_mut(&id).unwrap();
    t.active = false;
    t.finished = true;
    let (db, upgrade) = (t.db, t.upgrade.take());
    let c = rt.indexed.connections.get_mut(&db).unwrap();
    if upgrade.is_some() {
        c.upgrade = None;
        c.closing |= !committed;
    }
    factory::maybe_close(rt, db);
    let kind = if committed { "complete" } else { "abort" };
    factory::fire(rt, id, kind, !committed, false);
    if let Some((req, _)) = upgrade {
        let r = rt.indexed.requests.get_mut(&req).unwrap();
        r.tx = None;
        r.done = None;
        rt.indexed
            .jobs
            .push_front(Job::OpenResult(req, committed.then_some(db)));
    }
}
fn abort(rt: &mut JsRuntime, id: ObjId) {
    let t = &rt.indexed.transactions[&id];
    let c = &rt.indexed.connections[&t.db];
    if t.upgrade.is_some() {
        rt.indexed.send(&c.name, Op::FinishUpgrade(t.ticket, None));
    } else {
        rt.indexed.send(&c.name, Op::Finish(t.ticket, None));
    }
    let remaining = std::mem::take(&mut rt.indexed.transactions.get_mut(&id).unwrap().queue);
    for work in remaining {
        let Pending::Request(work) = work else {
            continue;
        };
        let e = error(rt, "AbortError");
        if let Some(r) = rt.indexed.requests.get_mut(&work.request) {
            r.done = Some(Err(e));
            factory::fire(rt, work.request, "error", true, true);
        }
    }
    terminal(rt, id, false)
}
fn commit(rt: &mut JsRuntime, id: ObjId) {
    let t = rt.indexed.transactions.get_mut(&id).unwrap();
    if t.mode == Mode::Upgrade
        && let Some(image) = t.image.as_mut()
    {
        image.schema = t.schema.clone();
    }
    let c = &rt.indexed.connections[&t.db];
    let (bytes, append) = if t.dirty {
        match t
            .image
            .as_ref()
            .ok_or("UnknownError")
            .and_then(|db| db.publish(t.mode == Mode::Upgrade))
        {
            Ok((data, append)) => (Some(data), append),
            Err(e) => {
                fail(rt, id, e);
                return abort(rt, id);
            }
        }
    } else {
        (None, false)
    };
    let len = bytes.as_ref().map_or(0, Vec::len);
    let op = if t.mode == Mode::Upgrade {
        Op::FinishUpgrade(t.ticket, bytes)
    } else if append {
        Op::Append(t.ticket, bytes.unwrap())
    } else {
        Op::Finish(t.ticket, bytes)
    };
    match rt.indexed.send(&c.name, op) {
        Reply::Ready(_, Some(bytes)) => {
            let t = rt.indexed.transactions.get_mut(&id).unwrap();
            let result = t
                .image
                .as_mut()
                .ok_or("UnknownError")
                .and_then(|image| image.rebase(&t.scope, &bytes));
            if let Err(e) = result {
                fail(rt, id, e);
                return abort(rt, id);
            }
            t.committing = true;
            t.active = false;
            rt.indexed.jobs.push_back(Job::Transaction(id));
        }
        Reply::Done(rev) => {
            let t = rt.indexed.transactions.get_mut(&id).unwrap();
            let mut data = t.image.take().unwrap();
            if t.dirty {
                data.published(len, append);
            }
            t.schema = data.schema.clone();
            let c = rt.indexed.connections.get_mut(&t.db).unwrap();
            if t.dirty {
                c.data = Rc::new(data);
                c.revision = rev;
            }
            terminal(rt, id, true)
        }
        reply => {
            fail(
                rt,
                id,
                if matches!(reply, Reply::Quota) {
                    "QuotaExceededError"
                } else {
                    "UnknownError"
                },
            );
            abort(rt, id);
        }
    }
}
fn acquire(rt: &mut JsRuntime, id: ObjId) -> bool {
    let t = &rt.indexed.transactions[&id];
    let db = t.db;
    let c = &rt.indexed.connections[&db];
    match rt.indexed.send(
        &c.name,
        Op::Start(
            t.ticket,
            c.ticket,
            t.mode == Mode::Write,
            c.revision,
            t.scope.clone(),
        ),
    ) {
        Reply::Wait => return false,
        Reply::Ready(revision, bytes) => {
            let c = rt.indexed.connections.get_mut(&db).unwrap();
            if let Some(data) = bytes {
                match Database::decode(&data) {
                    Ok(data) => {
                        c.data = Rc::new(data);
                        c.revision = revision;
                    }
                    Err(e) => {
                        fail(rt, id, e);
                        return true;
                    }
                }
            }
            rt.indexed.transactions.get_mut(&id).unwrap().image = Some((*c.data).clone());
        }
        Reply::Quota => fail(rt, id, "QuotaExceededError"),
        Reply::Closed => factory::force_close(rt, db),
        _ => fail(rt, id, "UnknownError"),
    }
    true
}
pub(super) fn process(rt: &mut JsRuntime, id: ObjId) -> bool {
    let Some(t) = rt.indexed.transactions.get(&id) else {
        return false;
    };
    if t.finished {
        return false;
    }
    if !t.aborting && t.image.is_none() && !acquire(rt, id) {
        rt.indexed.jobs.push_back(Job::Transaction(id));
        return false;
    }
    let t = rt.indexed.transactions.get_mut(&id).unwrap();
    if t.aborting {
        abort(rt, id);
        return true;
    }
    if let Some(next) = t.queue.pop_front() {
        let work = match next {
            Pending::Request(work) => work,
            op => {
                if let Err(e) = op.apply(t.image.as_mut().unwrap()) {
                    fail(rt, id, e)
                }
                rt.indexed.jobs.push_back(Job::Transaction(id));
                return true;
            }
        };
        t.bytes = t.bytes.saturating_sub(work.size);
        let req = work.request;
        let result = requests::execute(rt, id, work);
        let problem = result.as_ref().err().cloned();
        rt.indexed.requests.get_mut(&req).unwrap().done = Some(result);
        let t = rt.indexed.transactions.get_mut(&id).unwrap();
        t.active = t.alive();
        let failed = problem.is_some();
        let (canceled, threw) = factory::fire(
            rt,
            req,
            if failed { "error" } else { "success" },
            failed,
            failed,
        );
        let t = rt.indexed.transactions.get_mut(&id).unwrap();
        t.active = false;
        if threw && !t.committing {
            fail(rt, id, "AbortError")
        } else if let Some(e) = problem
            && !canceled
            && !t.aborting
        {
            t.aborting = true;
            t.error = e;
            rollback(rt, id);
        }
        rt.indexed.jobs.push_back(Job::Transaction(id));
    } else {
        commit(rt, id);
    }
    true
}
