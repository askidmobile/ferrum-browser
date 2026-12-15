//! CacheStorage is script-controlled storage, separate from HTTP caching.
//! Vary and request matching happen inside the renderer. The host performs
//! partition checks, generation checks, quota accounting and publication.
use super::*;
use crate::body::cache::{Key as Request, Options, Reply as Response};
use crate::value::PromiseState;
use broker::cache::Action as Command;
use ferrum_platform::ipc::Wire;

type Entry = (Request, Response);
type Records = Vec<Entry>;
const MAX_RECORDS: usize = 8192;
const MAX_BATCH: usize = 64;

#[derive(Clone, Copy)]
struct Cache {
    bucket: u64,
    id: u64,
}
#[derive(Default)]
pub(super) struct Handles {
    global: Option<ObjId>,
    stores: HashMap<ObjId, u64>,
    caches: HashMap<ObjId, Cache>,
}
impl Handles {
    pub(super) fn sweep(&mut self, live: &[bool], client: Option<&broker::Client>) {
        self.stores.retain(|id, _| live[id.0]);
        let mut released = std::collections::BTreeSet::new();
        self.caches.retain(|id, entry| {
            if !live[id.0] {
                released.insert((entry.bucket, entry.id));
            }
            live[id.0]
        });
        if !released.is_empty()
            && let Some(c) = client
        {
            for entry in self.caches.values() {
                released.remove(&(entry.bucket, entry.id));
            }
            for (bucket, id) in released {
                c.issue("", bucket, Op::Cache(Command::Release(id)));
            }
        }
    }
    pub(super) fn trace(&self, visit: &mut dyn FnMut(ObjId)) {
        if let Some(id) = self.global {
            visit(id)
        }
    }
}
pub(super) fn storage(rt: &mut JsRuntime, bucket: u64) -> ObjId {
    let id = instance(rt, "CacheStorage");
    rt.indexed.cache.stores.insert(id, bucket);
    id
}
fn issue(rt: &mut JsRuntime, bucket: u64, command: Command) -> Result<Reply, JsVal> {
    factory::attach(rt)?;
    let result = rt
        .indexed
        .client
        .as_ref()
        .unwrap()
        .issue("", bucket, Op::Cache(command));
    match result {
        Reply::Closed | Reply::Error => Err(error(rt, "UnknownError")),
        Reply::Quota => Err(error(rt, "QuotaExceededError")),
        other => Ok(other),
    }
}
fn names(rt: &mut JsRuntime, bucket: u64) -> Result<Vec<(String, u64)>, JsVal> {
    if let Reply::List(data) = issue(rt, bucket, Command::Names)? {
        Ok(data)
    } else {
        Err(error(rt, "UnknownError"))
    }
}
fn sequence(rt: &mut JsRuntime, values: Vec<JsVal>) -> JsVal {
    let id = rt.alloc_array(values);
    let array = &mut rt.heap[id.0];
    array.extensible = false;
    array.sealed_elements = true;
    array.frozen_elements = true;
    array.length_readonly = true;
    JsVal::Object(id)
}
impl Cache {
    fn load(&self, rt: &mut JsRuntime) -> Result<(u64, Records), JsVal> {
        let Reply::Ready(revision, Some(bytes)) = issue(rt, self.bucket, Command::Read(self.id))?
        else {
            return Err(error(rt, "UnknownError"));
        };
        if bytes.is_empty() {
            return Ok((revision, Vec::new()));
        }
        if bytes.len() > broker::DATABASE_LIMIT {
            return Err(error(rt, "UnknownError"));
        }
        let data = Records::decode(&bytes).map_err(|_| error(rt, "UnknownError"))?;
        if data.len() > MAX_RECORDS || !data.iter().all(|(k, r)| k.valid() && r.valid()) {
            return Err(error(rt, "UnknownError"));
        }
        Ok((revision, data))
    }
    fn edit(
        &self,
        rt: &mut JsRuntime,
        mut change: impl FnMut(&mut Records) -> bool,
    ) -> Result<bool, JsVal> {
        for _ in 0..8 {
            let (revision, mut data) = self.load(rt)?;
            if !change(&mut data) {
                return Ok(false);
            }
            if data.len() > MAX_RECORDS {
                return Err(error(rt, "QuotaExceededError"));
            }
            let bytes = data.encode().map_err(|_| error(rt, "QuotaExceededError"))?;
            if bytes.len() > broker::DATABASE_LIMIT {
                return Err(error(rt, "QuotaExceededError"));
            }
            match issue(rt, self.bucket, Command::Write(self.id, revision, bytes))? {
                Reply::Done(_) => return Ok(true),
                Reply::Wait => continue,
                _ => break,
            }
        }
        Err(error(rt, "UnknownError"))
    }
    fn put(&self, rt: &mut JsRuntime, batch: &[Entry]) -> ResultVal {
        if batch.is_empty() {
            return Ok(JsVal::Undefined);
        }
        let opts = Options::default();
        for (i, (input, _)) in batch.iter().enumerate() {
            if batch[..i]
                .iter()
                .any(|(req, response)| input.matches(req, response, &opts))
            {
                return Err(error(rt, "InvalidStateError"));
            }
        }
        // One compare-and-swap publishes the entire batch. A failed
        // fetch or duplicate key never leaves a prefix in storage.
        self.edit(rt, |items| {
            items.retain(|(k, r)| !batch.iter().any(|(input, _)| input.matches(k, r, &opts)));
            items.extend_from_slice(batch);
            true
        })?;
        Ok(JsVal::Undefined)
    }
    fn query(&self, rt: &mut JsRuntime, filter: &Filter, op: &str) -> ResultVal {
        if op == "delete" {
            return self
                .edit(rt, |data| {
                    let n = data.len();
                    data.retain(|e| !filter.matches(e));
                    n != data.len()
                })
                .map(JsVal::Bool);
        }
        let (_, data) = self.load(rt)?;
        let mut values = Vec::new();
        for (key, resp) in data.into_iter().filter(|e| filter.matches(e)) {
            match op {
                "match" => return Ok(resp.restore(rt)),
                "matchAll" => values.push(resp.restore(rt)),
                _ => values.push(key.restore(rt)?),
            }
        }
        if op == "match" {
            Ok(JsVal::Undefined)
        } else {
            Ok(sequence(rt, values))
        }
    }
}
struct Filter {
    input: Option<Request>,
    name: Option<String>,
    opts: Options,
}
impl Filter {
    fn parse(
        rt: &mut JsRuntime,
        args: &[JsVal],
        multi: bool,
        optional: bool,
    ) -> Result<Self, JsVal> {
        if !optional {
            required(rt, args, 1)?
        }
        let input = if optional && matches!(arg(args, 0), JsVal::Undefined) {
            None
        } else {
            Some(Request::parse(rt, &args[0])?.0)
        };
        let init = arg(args, 1);
        let opts = Options {
            ignore_method: option(rt, init, "ignoreMethod")?.to_bool(),
            ignore_search: option(rt, init, "ignoreSearch")?.to_bool(),
            ignore_vary: option(rt, init, "ignoreVary")?.to_bool(),
        };
        let name = if multi {
            let key = option(rt, init, "cacheName")?;
            if matches!(key, JsVal::Undefined) {
                None
            } else {
                Some(name(rt, &key)?)
            }
        } else {
            None
        };
        Ok(Self { input, name, opts })
    }
    fn matches(&self, (key, response): &Entry) -> bool {
        self.input
            .as_ref()
            .is_none_or(|q| q.matches(key, response, &self.opts))
    }
}
fn manage(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], method: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(&bucket) = rt.indexed.cache.stores.get(&id) else {
        return Err(illegal(rt));
    };
    if method == "keys" {
        let keys = names(rt, bucket)?
            .into_iter()
            .map(|(name, _)| symbols::key(&name))
            .collect();
        return Ok(JsVal::Object(rt.alloc_array(keys)));
    }
    required(rt, a, 1)?;
    if method == "match" {
        let filter = Filter::parse(rt, a, true, false)?;
        for (name, id) in names(rt, bucket)? {
            if filter.name.as_ref().is_some_and(|k| *k != name) {
                continue;
            }
            let result = Cache { bucket, id }.query(rt, &filter, "match")?;
            if !matches!(result, JsVal::Undefined) {
                return Ok(result);
            }
        }
        return Ok(JsVal::Undefined);
    }
    let label = name(rt, &a[0])?;
    match method {
        "open" => {
            let Reply::Done(id) = issue(rt, bucket, Command::Open(label))? else {
                return Err(error(rt, "UnknownError"));
            };
            let cache = instance(rt, "Cache");
            rt.indexed.cache.caches.insert(cache, Cache { bucket, id });
            Ok(JsVal::Object(cache))
        }
        "delete" => Ok(JsVal::Bool(matches!(
            issue(rt, bucket, Command::Delete(label))?,
            Reply::Done(1)
        ))),
        _ => Ok(JsVal::Bool(
            names(rt, bucket)?.iter().any(|(k, _)| k == &label),
        )),
    }
}

type ByteSlot = std::rc::Rc<std::cell::Cell<Option<Vec<u8>>>>;

enum Stage {
    Fetch(Option<ObjId>, ObjId),
    Body(Response, ObjId, ByteSlot),
    Done(Response),
}

pub(super) struct Batch {
    handle: ObjId,
    cache: Cache,
    promise: ObjId,
    todo: VecDeque<(Request, Option<ObjId>)>,
    pending: VecDeque<(Request, Stage)>,
    ready: Records,
    bytes: usize,
}
impl Batch {
    pub(super) fn trace(&self, visit: &mut dyn FnMut(ObjId)) {
        visit(self.handle);
        visit(self.promise);
        for (_, stage) in &self.pending {
            match stage {
                Stage::Fetch(signal, p) => {
                    if let Some(id) = signal {
                        visit(*id);
                    }
                    visit(*p);
                }
                Stage::Body(_, p, _) => visit(*p),
                Stage::Done(_) => {}
            }
        }
        for (_, s) in &self.todo {
            if let Some(id) = s {
                visit(*id)
            }
        }
    }
    fn start(&mut self, rt: &mut JsRuntime) {
        while self.pending.len() < 4 {
            let Some((request, signal)) = self.todo.pop_front() else {
                break;
            };
            let p = request.fetch(rt, signal);
            self.pending.push_back((request, Stage::Fetch(signal, p)));
        }
    }
    fn poll(&mut self, rt: &mut JsRuntime) -> Result<bool, JsVal> {
        // Check all in-flight entries so a later failed fetch/header/body
        // rejects immediately without waiting for an earlier streaming body.
        loop {
            let mut advanced = false;
            for idx in 0..self.pending.len() {
                match &self.pending[idx].1 {
                    Stage::Fetch(signal, p) => {
                        let signal = *signal;
                        let p = *p;
                        match &rt.heap[p.0].kind {
                            ObjectKind::Promise {
                                state: PromiseState::Rejected(e),
                                ..
                            } => return Err(e.clone()),
                            ObjectKind::Promise {
                                state: PromiseState::Fulfilled(value),
                                ..
                            } => {
                                let v = value.clone();
                                let (mut reply, stream) = Response::head(rt, &v, true)?;
                                let next_stage = if let Some(s) = stream {
                                    if crate::byte_stream::buffered(rt, s) {
                                        reply.bytes = Some(std::rc::Rc::unwrap_or_clone(
                                            crate::byte_stream::data(rt, s, true)?,
                                        ));
                                        Stage::Done(reply)
                                    } else {
                                        let slot: ByteSlot = std::rc::Rc::default();
                                        let JsVal::Object(bp) = crate::streams::consume(
                                            rt,
                                            s,
                                            crate::streams::Target::Bytes(slot.clone(), signal),
                                        )?
                                        else {
                                            return Err(error(rt, "UnknownError"));
                                        };
                                        rt.drain_microtasks();
                                        Stage::Body(reply, bp, slot)
                                    }
                                } else {
                                    Stage::Done(reply)
                                };
                                self.pending[idx].1 = next_stage;
                                advanced = true;
                            }
                            ObjectKind::Promise {
                                state: PromiseState::Pending,
                                ..
                            } => {}
                            _ => return Err(error(rt, "UnknownError")),
                        }
                    }
                    Stage::Body(_, bp, _) => {
                        let bp = *bp;
                        match &rt.heap[bp.0].kind {
                            ObjectKind::Promise {
                                state: PromiseState::Rejected(e),
                                ..
                            } => return Err(e.clone()),
                            ObjectKind::Promise {
                                state: PromiseState::Fulfilled(_),
                                ..
                            } => {
                                let Stage::Body(mut reply, _, slot) = std::mem::replace(
                                    &mut self.pending[idx].1,
                                    Stage::Fetch(None, bp),
                                ) else {
                                    unreachable!();
                                };
                                reply.bytes = Some(slot.take().unwrap_or_default());
                                self.pending[idx].1 = Stage::Done(reply);
                                advanced = true;
                            }
                            ObjectKind::Promise {
                                state: PromiseState::Pending,
                                ..
                            } => {}
                            _ => return Err(error(rt, "UnknownError")),
                        }
                    }
                    Stage::Done(_) => {}
                }
            }

            while matches!(self.pending.front(), Some((_, Stage::Done(_)))) {
                let (request, Stage::Done(reply)) = self.pending.pop_front().unwrap() else {
                    unreachable!();
                };
                let entry = (request, reply);
                self.bytes += entry
                    .encode()
                    .map_err(|_| error(rt, "QuotaExceededError"))?
                    .len();
                if self.bytes > broker::DATABASE_LIMIT {
                    return Err(error(rt, "QuotaExceededError"));
                }
                self.ready.push(entry);
                self.start(rt);
                advanced = true;
            }

            if !advanced {
                break;
            }
        }
        Ok(self.pending.is_empty() && self.todo.is_empty())
    }
    pub(super) fn process(mut self: Box<Self>, rt: &mut JsRuntime) -> bool {
        let result = match self.poll(rt) {
            Ok(false) => {
                rt.indexed.jobs.push_back(Job::Adding(self));
                return false;
            }
            Ok(true) => self.cache.put(rt, &self.ready),
            Err(e) => Err(e),
        };
        let reject = result.is_err();
        rt.settle_promise(self.promise, result.unwrap_or_else(|e| e), reject);
        rt.drain_microtasks();
        true
    }
}
fn get(rt: &mut JsRuntime, this: JsVal) -> Result<Cache, JsVal> {
    let id = receiver(rt, this)?;
    rt.indexed
        .cache
        .caches
        .get(&id)
        .copied()
        .ok_or_else(|| illegal(rt))
}
fn input(rt: &mut JsRuntime, value: &JsVal) -> Result<(Request, Option<ObjId>), JsVal> {
    let item = Request::parse(rt, value)?;
    if !item.0.valid() {
        return Err(rt.throw_str("TypeError: Cache entries require GET and HTTP(S)"));
    }
    Ok(item)
}
fn add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], all: bool) -> ResultVal {
    let handle = receiver(rt, this)?;
    let cache = get(rt, JsVal::Object(handle))?;
    required(rt, args, 1)?;
    if rt.indexed.jobs.len() >= 1024 {
        return Err(error(rt, "QuotaExceededError"));
    }
    let mut todo = VecDeque::new();
    if all {
        if !matches!(args[0], JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: Expected request sequence"));
        }
        let requests = rt.iterable_to_vec(&args[0])?;
        if requests.len() > MAX_BATCH {
            return Err(error(rt, "QuotaExceededError"));
        }
        for req in requests {
            todo.push_back(input(rt, &req)?)
        }
    } else {
        todo.push_back(input(rt, &args[0])?)
    }
    factory::attach(rt)?;
    let promise = rt.create_promise(PromiseState::Pending);
    let mut batch = Box::new(Batch {
        handle,
        cache,
        promise,
        todo,
        pending: VecDeque::new(),
        ready: Vec::new(),
        bytes: 0,
    });
    batch.start(rt);
    rt.indexed.jobs.push_back(Job::Adding(batch));
    Ok(JsVal::Object(promise))
}
fn perform(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], method: &str) -> ResultVal {
    let cache = get(rt, this)?;
    let filter = Filter::parse(rt, a, false, matches!(method, "keys" | "matchAll"))?;
    cache.query(rt, &filter, method)
}
pub(crate) fn put_bytes(
    rt: &mut JsRuntime,
    id: ObjId,
    (key, mut response): Entry,
    data: Vec<u8>,
) -> ResultVal {
    let cache = get(rt, JsVal::Object(id))?;
    response.bytes = Some(data);
    cache.put(rt, &[(key, response)])
}
fn put(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    let id = receiver(rt, t)?;
    let cache = get(rt, JsVal::Object(id))?;
    required(rt, a, 2)?;
    let key = input(rt, &a[0])?.0;
    let (mut response, stream) = Response::head(rt, &a[1], false)?;
    if let Some(stream) = stream {
        if !crate::byte_stream::buffered(rt, stream) {
            return crate::streams::consume(
                rt,
                stream,
                crate::streams::Target::Cache(id, Box::new((key, response))),
            );
        }
        response.bytes = Some(std::rc::Rc::unwrap_or_clone(crate::byte_stream::data(
            rt, stream, true,
        )?))
    }
    let r = cache.put(rt, &[(key, response)]);
    buckets::task(rt, r)
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, manager) = interface(rt, "CacheStorage", false);
    let (_, cache) = interface(rt, "Cache", false);
    let id = storage(rt, 0);
    rt.indexed.cache.global = Some(id);
    rt.native_getter(rt.global_obj, "caches", "get caches", |rt, t, _| {
        if !matches!(t,JsVal::Object(id) if id==rt.global_obj) && !t.is_nullish() {
            return Err(illegal(rt));
        }
        if rt.frames.opaque {
            return Err(error(rt, "SecurityError"));
        }
        Ok(object(rt.indexed.cache.global))
    });
    rt.heap[rt.global_obj.0]
        .props
        .get_mut("caches")
        .unwrap()
        .enumerable = true;
    macro_rules! methods{
        ($owner:expr,$f:ident,$($name:literal),+)=>{$(
            rt.set_native_method($owner,$name,|rt,t,a|{
                let result=$f(rt,t,a,$name);
                buckets::task(rt,result)
            });
        )+};
    }
    methods!(manager, manage, "open", "delete", "has", "keys", "match");
    methods!(cache, perform, "match", "matchAll", "keys", "delete");
    rt.set_native_method(cache, "put", |rt, t, a| match put(rt, t, a) {
        Ok(v) => Ok(v),
        Err(e) => buckets::task(rt, Err(e)),
    });
    for (name, func) in [
        ("add", single as crate::value::NativeFn),
        ("addAll", many as crate::value::NativeFn),
    ] {
        rt.set_native_method(cache, name, func);
    }
    crate::web_apis::idl::finish(rt, "CacheStorage", None, 0, "match has open delete", "");
    crate::web_apis::idl::finish(rt, "Cache", None, 0, "match add addAll delete", "put");
}
fn single(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    match add(rt, t, a, false) {
        Ok(p) => Ok(p),
        Err(e) => buckets::task(rt, Err(e)),
    }
}
fn many(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> ResultVal {
    match add(rt, t, a, true) {
        Ok(p) => Ok(p),
        Err(e) => buckets::task(rt, Err(e)),
    }
}
