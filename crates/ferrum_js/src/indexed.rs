//! Indexed Database API. Requests and event handlers run on the realm's task
//! queue. Only value snapshots and origin-bound leases cross the process boundary.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsString, ObjectKind},
    vm::symbols,
};
use std::collections::HashMap;

macro_rules! getters {
    ($rt:expr,$p:expr,$get:path,$($k:literal),+ $(,)?)=>{
        $($rt.native_getter($p,$k,concat!("get ",$k),|rt,this,_|$get(rt,this,$k));)+
    }
}
macro_rules! handlers {
    ($rt:expr,$p:expr,$kind:literal,$($k:literal),+ $(,)?) => {$({
        $rt.native_getter($p,$k,concat!("get ",$k),|rt,this,_| {
            let id=handler_target(rt,this,$kind)?;
            Ok(rt.indexed.callback(id,$k).map_or(JsVal::Null,JsVal::Object))
        });
        let f=$rt.alloc_native_fn(concat!("set ",$k),|rt,this,args|{
            let id=handler_target(rt,this,$kind)?;
            let Some(val)=args.first() else{return Err(illegal(rt))};
            crate::events::assignment(rt,id,$k,val);
            if let JsVal::Object(cb)=val && matches!(rt.heap[cb.0].kind,ObjectKind::Function(_)){
                rt.indexed.callbacks.entry(id).or_default().insert($k,*cb);
            }else if let Some(map)=rt.indexed.callbacks.get_mut(&id){map.remove($k);}
            Ok(JsVal::Undefined)
        });
        $rt.heap[f.0].constructible=false;
        $rt.heap[$p.0].accessor($k,f,false,true);
    })+}
}
pub(crate) mod broker;
mod disk;
pub(crate) mod key;
pub(crate) mod schema;
type ResultVal = Result<JsVal, JsVal>;
fn error(rt: &mut JsRuntime, name: &str) -> JsVal {
    crate::errors::dom(rt, name, name, None)
}
fn illegal(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: incompatible storage receiver")
}
fn required(rt: &mut JsRuntime, a: &[JsVal], n: usize) -> Result<(), JsVal> {
    if a.len() < n {
        Err(rt.throw_str("TypeError: missing required argument"))
    } else {
        Ok(())
    }
}
fn arg(a: &[JsVal], n: usize) -> &JsVal {
    a.get(n).unwrap_or(&JsVal::Undefined)
}
fn receiver(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && matches!(rt.heap[id.0].kind, ObjectKind::Indexed)
    {
        Ok(id)
    } else {
        Err(illegal(rt))
    }
}
fn handler_target(rt: &mut JsRuntime, this: JsVal, kind: &str) -> Result<ObjId, JsVal> {
    let id = receiver(rt, this)?;
    let ok = match kind {
        "database" => rt.indexed.connections.contains_key(&id),
        "transaction" => rt.indexed.transactions.contains_key(&id),
        "open" => rt
            .indexed
            .requests
            .get(&id)
            .is_some_and(|r| r.source.is_none()),
        _ => rt.indexed.requests.contains_key(&id),
    };
    if ok { Ok(id) } else { Err(illegal(rt)) }
}

fn instance(rt: &mut JsRuntime, name: &str) -> ObjId {
    rt.alloc_obj(Some(rt.dom_interfaces[name]), ObjectKind::Indexed)
}
fn interface(rt: &mut JsRuntime, name: &'static str, event: bool) -> (ObjId, ObjId) {
    crate::channels::interface(
        rt,
        name,
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        event,
    )
}
fn name(rt: &mut JsRuntime, v: &JsVal) -> Result<String, JsVal> {
    let text = rt.checked_text(v)?;
    if text.len() > broker::NAME_LIMIT {
        return Err(error(rt, "QuotaExceededError"));
    }
    let k = symbols::encode_name(text);
    if k.len() > broker::NAME_LIMIT {
        return Err(error(rt, "QuotaExceededError"));
    }
    Ok(k.to_string())
}
fn option(rt: &mut JsRuntime, o: &JsVal, k: &str) -> ResultVal {
    if o.is_nullish() {
        return Ok(JsVal::Undefined);
    }
    if !matches!(o, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: expected a dictionary"));
    }
    rt.get_prop(o, k)
}
fn object(id: Option<ObjId>) -> JsVal {
    id.map_or(JsVal::Null, JsVal::Object)
}
fn number(n: u64) -> JsVal {
    JsVal::Number(n as f64)
}
fn unsigned(rt: &mut JsRuntime, v: &JsVal, limit: f64) -> Result<u64, JsVal> {
    let n = rt.number_checked(v)?.trunc();
    if !n.is_finite() || n < 0. || n >= limit {
        return Err(rt.throw_str("TypeError: integer out of range"));
    }
    Ok(n as u64)
}

mod buckets;
pub(crate) mod cache;
mod cursor;
mod data;
mod factory;
pub(crate) mod files;
mod handles;
mod requests;
mod store;
mod transaction;
use broker::{Client, Op, Reply};
use data::{Database, Direction, Seek};
use key::{Key, Range};
use schema::{Path, Schema};
use std::{
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};
use store::Pending;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) profile: broker::Profile,
    pub(crate) partition: Option<String>,
    client: Option<Client>,
    dispatch_tx: Option<ObjId>,
    records: HashMap<ObjId, [JsVal; 3]>,
    versions: HashMap<ObjId, [JsVal; 2]>,
    callbacks: HashMap<ObjId, HashMap<&'static str, ObjId>>,
    next: u64,
    factory: Option<ObjId>,
    buckets: buckets::Handles,
    cache: cache::Handles,
    files: files::Handles,
    ranges: HashMap<ObjId, Range>,
    lists: HashMap<ObjId, Vec<JsVal>>,
    requests: HashMap<ObjId, Request>,
    connections: HashMap<ObjId, Connection>,
    transactions: HashMap<ObjId, Transaction>,
    sources: HashMap<ObjId, Source>,
    cursors: HashMap<ObjId, Cursor>,
    jobs: VecDeque<Job>,
    last_poll: Option<Instant>,
}
struct Request {
    tx: Option<ObjId>,
    source: Option<ObjId>,
    done: Option<ResultVal>,
}
struct Address {
    label: String,
    bucket: u64,
}
struct Connection {
    ticket: u64,
    name: Address,
    version: u64,
    revision: u64,
    data: Rc<Database>,
    names: ObjId,
    upgrade: Option<ObjId>,
    closing: bool,
    closed: bool,
}
impl State {
    pub(crate) fn swap_realm_handles(
        &mut self,
        factory: &mut Option<ObjId>,
        buckets: &mut [Option<ObjId>; 3],
        cache_global: &mut Option<ObjId>,
    ) {
        std::mem::swap(&mut self.factory, factory);
        self.buckets.swap_realm_handles(buckets);
        self.cache.swap_realm_handles(cache_global);
    }

    #[inline]
    pub(crate) fn bucket_handles(&self) -> [Option<ObjId>; 3] {
        self.buckets.realm_handles()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Read,
    Write,
    Upgrade,
}
struct Transaction {
    ticket: u64,
    db: ObjId,
    scope: Vec<u64>,
    mode: Mode,
    durability: String,
    schema: Schema,
    image: Option<Database>,
    active: bool,
    committing: bool,
    finished: bool,
    aborting: bool,
    error: JsVal,
    queue: VecDeque<Pending>,
    bytes: usize,
    dirty: bool,
    names: ObjId,
    sources: HashMap<(u64, Option<u64>), ObjId>,
    upgrade: Option<(ObjId, u64)>,
}
impl Transaction {
    fn schema(&self) -> &Schema {
        &self.schema
    }
    fn store(&self, id: u64) -> Option<&schema::Store> {
        self.schema().store(id)
    }
    fn alive(&self) -> bool {
        !self.finished && !self.aborting && !self.committing
    }
}
#[derive(Clone)]
struct Source {
    tx: ObjId,
    store: u64,
    index: Option<u64>,
    owner: Option<ObjId>,
    name: String,
    key_path: JsVal,
    names: Option<ObjId>,
    auto: bool,
    unique: bool,
    multi: bool,
}
impl Source {
    fn exists(&self, tx: &Transaction) -> bool {
        tx.store(self.store)
            .is_some_and(|s| self.index.is_none_or(|id| s.index(id).is_some()))
    }
}
struct Cursor {
    source: ObjId,
    request: ObjId,
    range: Range,
    direction: Direction,
    values: bool,
    position: Option<(Key, Key)>,
    ready: bool,
    key: JsVal,
    primary: JsVal,
    value: JsVal,
}
enum Job {
    Open {
        request: ObjId,
        name: Address,
        ticket: u64,
        version: Option<u64>,
        blocked: bool,
    },
    Transaction(ObjId),
    List(ObjId, Reply),
    Resolve(ObjId, ResultVal),
    Adding(Box<cache::Batch>),
    OpenResult(ObjId, Option<ObjId>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Count,
    Key,
    Value,
    Keys,
    Values,
    Records,
}
enum Action {
    Put {
        key: Option<Key>,
        value: crate::structured::Snapshot,
        add: bool,
    },
    Delete(Range),
    Clear,
    Read {
        range: Range,
        output: Output,
        direction: Direction,
        limit: usize,
    },
    Iterate {
        cursor: ObjId,
        seek: Option<Seek>,
        skip: usize,
    },
}
struct Work {
    request: ObjId,
    store: u64,
    index: Option<u64>,
    size: usize,
    action: Action,
}
impl State {
    pub(crate) fn callback(&self, id: ObjId, key: &str) -> Option<ObjId> {
        self.callbacks.get(&id)?.get(key).copied()
    }
    fn ticket(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    fn send(&self, name: &Address, op: Op) -> Reply {
        if let Some(client) = &self.client {
            client.issue(&name.label, name.bucket, op)
        } else {
            Reply::Closed
        }
    }
    fn poll_due(&self) -> bool {
        self.connections
            .values()
            .any(|c| !c.closed && c.upgrade.is_none())
            && self
                .last_poll
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(80))
    }
    pub(crate) fn busy(&self) -> bool {
        !self.jobs.is_empty() || self.poll_due() || self.files.due()
    }
    /// True while a live `IDBDatabase` connection is still open. A parked
    /// realm stops polling its connections, so an open lease would stall a
    /// same-origin upgrade or delete in the broker until the snapshot is
    /// restored or evicted. `db.close()` flips `closed` synchronously when
    /// no transaction is pending, so a closed connection no longer blocks.
    pub(crate) fn has_open_connections(&self) -> bool {
        self.connections.values().any(|c| !c.closed)
    }
    pub(crate) fn deactivate(&mut self) {
        for (id, tx) in &mut self.transactions {
            if self.dispatch_tx != Some(*id) {
                tx.active = false;
            }
        }
    }
    pub(crate) fn trace(&self, rt: &JsRuntime, mut visit: impl FnMut(ObjId)) {
        if let Some(id) = self.factory {
            visit(id)
        }
        self.buckets.roots(&mut visit);
        self.files.roots(&mut visit);
        self.cache.trace(&mut visit);
        for job in &self.jobs {
            match *job {
                Job::Open { request, .. } | Job::Transaction(request) | Job::List(request, _) => {
                    visit(request)
                }
                Job::Adding(ref batch) => batch.trace(&mut visit),
                Job::Resolve(p, ref r) => {
                    visit(p);
                    if let Ok(JsVal::Object(obj)) | Err(JsVal::Object(obj)) = r {
                        visit(*obj)
                    }
                }
                Job::OpenResult(request, db) => {
                    visit(request);
                    if let Some(id) = db {
                        visit(id)
                    }
                }
            }
        }
        for (&id, c) in &self.connections {
            if !c.closed && rt.events.observes_any(id) {
                visit(id);
            }
        }
    }
    pub(crate) fn edges(&self, id: ObjId, mut visit: impl FnMut(ObjId)) {
        self.buckets.edges(id, &mut visit);
        self.files.edges(id, &mut visit);
        if let Some(map) = self.callbacks.get(&id) {
            for &cb in map.values() {
                visit(cb);
            }
        }
        let mark = |f: &mut dyn FnMut(ObjId), v: &JsVal| {
            if let JsVal::Object(o) = v {
                f(*o)
            }
        };
        if let Some(req) = self.requests.get(&id) {
            if let Some(t) = req.tx {
                visit(t)
            }
            if let Some(s) = req.source {
                visit(s)
            }
            if let Some(Ok(v) | Err(v)) = &req.done {
                mark(&mut visit, v)
            }
        } else if let Some(c) = self.connections.get(&id) {
            visit(c.names);
            if let Some(tx) = c.upgrade {
                visit(tx)
            }
        } else if let Some(tx) = self.transactions.get(&id) {
            visit(tx.db);
            visit(tx.names);
            mark(&mut visit, &tx.error);
            if let Some((r, _)) = tx.upgrade {
                visit(r)
            }
            for &o in tx.sources.values() {
                visit(o)
            }
            for work in &tx.queue {
                let Pending::Request(w) = work else { continue };
                visit(w.request);
                if let Action::Iterate { cursor, .. } = w.action {
                    visit(cursor)
                }
            }
        } else if let Some(s) = self.sources.get(&id) {
            visit(s.tx);
            if let Some(o) = s.owner {
                visit(o)
            }
            if let Some(n) = s.names {
                visit(n)
            }
            mark(&mut visit, &s.key_path);
        } else if let Some(values) = self.records.get(&id) {
            for value in values {
                mark(&mut visit, value);
            }
        } else if let Some(c) = self.cursors.get(&id) {
            visit(c.source);
            visit(c.request);
            for v in [&c.key, &c.primary, &c.value] {
                mark(&mut visit, v)
            }
        }
    }
    pub(crate) fn sweep(&mut self, live: &[bool]) {
        let client = self.client.as_ref();
        self.connections.retain(|id, c| {
            if !live[id.0]
                && !c.closed
                && let Some(client) = client
            {
                client.issue(&c.name.label, c.name.bucket, Op::Close(c.ticket));
            }
            live[id.0]
        });
        self.buckets.sweep(live);
        self.cache.sweep(live, client);
        self.files.sweep(live, client);
        self.versions.retain(|id, _| live[id.0]);
        self.callbacks.retain(|id, _| live[id.0]);
        self.records.retain(|id, _| live[id.0]);
        self.ranges.retain(|id, _| live[id.0]);
        self.lists.retain(|id, _| live[id.0]);
        self.requests.retain(|id, _| live[id.0]);
        self.transactions.retain(|id, _| live[id.0]);
        self.sources.retain(|id, _| live[id.0]);
        self.cursors.retain(|id, _| live[id.0]);
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        if realm == 0 {
            return;
        }
        let client = self.client.as_ref();
        self.files.discard_realm(realm, heap, client);
        for (&tx_id, tx) in &mut self.transactions {
            if !tx.finished && heap.get(tx_id.0).is_some_and(|o| o.realm == realm) {
                tx.active = false;
                tx.aborting = true;
                tx.finished = true;
                tx.queue.clear();
                if let Some(client) = client
                    && let Some(c) = self.connections.get(&tx.db)
                {
                    if tx.upgrade.is_some() {
                        client.issue(&c.name.label, c.name.bucket, Op::FinishUpgrade(tx.ticket, None));
                    } else {
                        client.issue(&c.name.label, c.name.bucket, Op::Finish(tx.ticket, None));
                    }
                }
            }
        }
        for (&id, c) in &mut self.connections {
            if !c.closed && heap.get(id.0).is_some_and(|o| o.realm == realm) {
                c.closing = true;
                c.closed = true;
                c.upgrade = None;
                if let Some(client) = client {
                    client.issue(&c.name.label, c.name.bucket, Op::Close(c.ticket));
                }
            }
        }
        let connections = &mut self.connections;
        self.jobs.retain(|job| {
            let owner_obj = match job {
                Job::Open { request, .. } => *request,
                Job::Transaction(id) => *id,
                Job::List(p, _) => *p,
                Job::Adding(batch) => batch.promise,
                Job::Resolve(p, _) => *p,
                Job::OpenResult(req, _) => *req,
            };
            let belongs = heap.get(owner_obj.0).is_some_and(|o| o.realm == realm);
            if belongs && let Some(client) = client {
                match job {
                    Job::Open { name, ticket, .. } => {
                        client.issue(&name.label, name.bucket, Op::Close(*ticket));
                    }
                    Job::OpenResult(_, Some(db_id)) => {
                        if let Some(c) = connections.get_mut(db_id)
                            && !c.closed
                        {
                            c.closing = true;
                            c.closed = true;
                            c.upgrade = None;
                            client.issue(&c.name.label, c.name.bucket, Op::Close(c.ticket));
                        }
                    }
                    _ => {}
                }
            }
            !belongs
        });
    }
    pub(crate) fn ancestors(&self, id: ObjId, path: &mut Vec<ObjId>) {
        let mut target = id;
        if let Some(tx) = self.requests.get(&id).and_then(|r| r.tx) {
            path.push(tx);
            target = tx;
        }
        if let Some(tx) = self.transactions.get(&target) {
            path.push(tx.db);
        }
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    key::install(rt);
    handles::install(rt);
    transaction::install(rt);
    store::install(rt);
    cursor::install(rt);
    let (_, p) = interface(rt, "IDBFactory", false);
    rt.set_native_method(p, "cmp", key::cmp);
    factory::install(rt, p);
    let id = instance(rt, "IDBFactory");
    rt.indexed.factory = Some(id);
    buckets::install(rt);
    let g = rt.global_obj;
    rt.native_getter(g, "indexedDB", "get indexedDB", |rt, this, _| {
        if !matches!(this,JsVal::Object(i) if i==rt.global_obj) && !this.is_nullish() {
            return Err(illegal(rt));
        }
        Ok(object(rt.indexed.factory))
    });
    rt.heap[g.0].props.get_mut("indexedDB").unwrap().enumerable = true;
    for (name, parent, n, one, two) in [
        ("DOMStringList", None, 0, "item contains", ""),
        ("IDBRequest", Some("EventTarget"), 0, "", ""),
        ("IDBOpenDBRequest", Some("IDBRequest"), 0, "", ""),
        ("IDBVersionChangeEvent", Some("Event"), 1, "", ""),
        ("IDBFactory", None, 0, "open deleteDatabase", "cmp"),
        (
            "IDBDatabase",
            Some("EventTarget"),
            0,
            "transaction createObjectStore deleteObjectStore",
            "",
        ),
        (
            "IDBObjectStore",
            None,
            0,
            "put add delete get getKey index deleteIndex",
            "createIndex",
        ),
        ("IDBIndex", None, 0, "get getKey", ""),
        (
            "IDBKeyRange",
            None,
            0,
            "only upperBound lowerBound includes",
            "bound",
        ),
        ("IDBRecord", None, 0, "", ""),
        ("IDBCursor", None, 0, "advance update", "continuePrimaryKey"),
        ("IDBCursorWithValue", Some("IDBCursor"), 0, "", ""),
        ("IDBTransaction", Some("EventTarget"), 0, "objectStore", ""),
    ] {
        crate::web_apis::idl::finish(rt, name, parent, n, one, two);
    }
}

/// Fairly service small bursts. Blocked requests must not keep the event loop
/// spinning or prevent the other connection from closing.
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let deadline = rt.now_ms() + 5.0;
    tick_inner(rt, deadline, 64, false)
}

/// Bounded IndexedDB drain used during active scroll frames so database opens,
/// transactions, and request completions make steady progress without hitching.
pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_jobs: usize) -> bool {
    tick_inner(rt, deadline, max_jobs.max(1), true)
}

fn tick_inner(rt: &mut JsRuntime, deadline: f64, max_jobs: usize, respect_yield: bool) -> bool {
    if !rt.indexed.busy() {
        return false;
    }
    let mut ran = factory::poll(rt);
    let mut progressed_jobs = 0usize;
    let mut waits = 0;
    for _ in 0..max_jobs {
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (progressed_jobs > 0
                && ((respect_yield && crate::interrupt::yield_requested())
                    || rt.now_ms() >= deadline))
        {
            break;
        }
        let Some(job) = rt.indexed.jobs.pop_front() else {
            break;
        };
        let owner_obj = match &job {
            Job::Open { request, .. } => *request,
            Job::Transaction(id) => *id,
            Job::List(p, _) => *p,
            Job::Adding(batch) => batch.promise,
            Job::Resolve(p, _) => *p,
            Job::OpenResult(req, _) => *req,
        };
        let realm = rt.heap.get(owner_obj.0).map_or(0, |o| o.realm);
        if !rt.is_live_context_realm(realm) {
            if let Job::Open { name, ticket, .. } = job
                && let Some(client) = &rt.indexed.client
            {
                client.issue(&name.label, name.bucket, Op::Close(ticket));
            }
            continue;
        }
        let progressed = rt.with_realm(realm, |rt| match job {
            Job::Open {
                request,
                name,
                ticket,
                version,
                blocked,
            } => factory::process(rt, request, name, ticket, version, blocked),
            Job::Transaction(id) => transaction::process(rt, id),
            Job::List(p, reply) => {
                factory::list(rt, p, reply);
                true
            }
            Job::Adding(batch) => batch.process(rt),
            Job::Resolve(p, result) => {
                let reject = result.is_err();
                rt.settle_promise(p, result.unwrap_or_else(|e| e), reject);
                rt.drain_microtasks();
                true
            }
            Job::OpenResult(req, db) => {
                let result = match db {
                    Some(id) if !rt.indexed.connections[&id].closing => Ok(JsVal::Object(id)),
                    _ => Err(error(rt, "AbortError")),
                };
                factory::finish(rt, req, result);
                true
            }
        });
        if progressed {
            ran = true;
            progressed_jobs += 1;
            waits = 0;
        } else {
            waits += 1;
            if waits >= rt.indexed.jobs.len() {
                break;
            }
        }
    }
    files::poll(rt) || ran
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_net::{HttpClient, Url};
    use std::time::{Duration, Instant};

    fn open_database(rt: &mut JsRuntime, name: &str) -> bool {
        let source = format!(
            "var __db = null, __opened = false, __error = ''; \
             var __req = indexedDB.open('{name}', 1); \
             __req.onupgradeneeded = () => {{ __req.result.createObjectStore('s'); }}; \
             __req.onsuccess = () => {{ __db = __req.result; __opened = true; }}; \
             __req.onerror = () => {{ __error = String(__req.error && __req.error.name); }};"
        );
        rt.eval_script(&source).expect("open script");
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            rt.tick_timers_and_raf();
            let opened = rt
                .eval_script("__opened")
                .ok()
                .is_some_and(|v| matches!(v, JsVal::Bool(true)));
            if opened {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("IndexedDB open timed out");
    }

    #[test]
    fn open_connection_blocks_bfcache_admission_until_close() {
        let profile = crate::StorageNamespace::default();
        let tab_storage = crate::StorageNamespace::default();
        let base = Url::parse("https://idb-bfcache.test/").unwrap();
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body><div id=idb></div></body>"),
            base.clone(),
            HttpClient::new(),
        );
        rt.connect_storage(&profile, &tab_storage, &base);
        assert!(
            rt.bfcache_eligible(),
            "a fresh document without IndexedDB resources is eligible"
        );
        assert!(open_database(&mut rt, "bfcache_db"));
        assert!(
            rt.indexed.has_open_connections(),
            "IDBOpenDBRequest success must leave a live connection registered"
        );
        assert!(
            !rt.bfcache_eligible(),
            "an idle open IDB connection must block cache admission"
        );
        rt.eval_script("__db.close();").unwrap();
        // Let any microtask from the close settle.
        for _ in 0..8 {
            rt.tick_timers_and_raf();
        }
        assert!(
            !rt.indexed.has_open_connections(),
            "db.close() must drop the live connection from the eligibility check"
        );
        assert!(
            rt.bfcache_eligible(),
            "a closed IDB connection must not block cache admission"
        );
    }
}
