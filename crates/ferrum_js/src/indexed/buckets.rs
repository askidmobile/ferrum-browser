//! StorageManager and StorageBucket for Window and dedicated workers.
//! The profile chooses the generation and applies all limits and expiries.
//! Script gets only opaque JS objects, never file names or broker tickets.
use super::*;
use crate::value::PromiseState;
use crate::web_apis::idl;
use broker::buckets::{Control, Info, Settings, valid};

struct Bucket {
    name: String,
    id: u64,
    db: ObjId,
    caches: ObjId,
}
#[derive(Default)]
pub(super) struct Handles {
    navigator: Option<ObjId>,
    manager: Option<ObjId>,
    storage: Option<ObjId>,
    buckets: HashMap<ObjId, Bucket>,
    factories: HashMap<ObjId, u64>,
}

impl Handles {
    pub(super) fn swap_realm_handles(&mut self, other: &mut [Option<ObjId>; 3]) {
        std::mem::swap(&mut self.navigator, &mut other[0]);
        std::mem::swap(&mut self.manager, &mut other[1]);
        std::mem::swap(&mut self.storage, &mut other[2]);
    }
    #[inline]
    pub(super) fn realm_handles(&self) -> [Option<ObjId>; 3] {
        [self.navigator, self.manager, self.storage]
    }
    pub(super) fn roots(&self, visit: &mut dyn FnMut(ObjId)) {
        for id in [self.navigator, self.manager, self.storage]
            .into_iter()
            .flatten()
        {
            visit(id)
        }
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(bucket) = self.buckets.get(&id) {
            visit(bucket.db);
            visit(bucket.caches)
        }
    }
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.buckets.retain(|id, _| live[id.0]);
        self.factories.retain(|id, _| live[id.0]);
    }
    pub(super) fn factory(&self, rt: &JsRuntime, this: &JsVal) -> Option<u64> {
        let JsVal::Object(id) = this else { return None };
        if Some(*id) == rt.indexed.factory {
            Some(0)
        } else {
            self.factories.get(id).copied()
        }
    }
}

fn response(rt: &mut JsRuntime, op: Control) -> Result<Reply, JsVal> {
    factory::attach(rt)?;
    let reply = rt
        .indexed
        .client
        .as_ref()
        .unwrap()
        .send("", Op::Control(op));
    match reply {
        Reply::Error | Reply::Closed => Err(error(rt, "UnknownError")),
        Reply::Quota => Err(error(rt, "QuotaExceededError")),
        _ => Ok(reply),
    }
}
fn label(rt: &mut JsRuntime, args: &[JsVal]) -> Result<String, JsVal> {
    required(rt, args, 1)?;
    let name = rt.checked_text(&args[0])?.to_string();
    if !valid(&name) {
        return Err(rt.throw_str("TypeError: Invalid storage bucket name"));
    }
    Ok(name)
}
fn deadline(rt: &mut JsRuntime, v: &JsVal) -> Result<f64, JsVal> {
    let n = rt.number_checked(v)?;
    if !n.is_finite() {
        return Err(rt.throw_str("TypeError: Invalid expiration"));
    }
    Ok(n)
}
fn open(rt: &mut JsRuntime, args: &[JsVal]) -> ResultVal {
    let name = label(rt, args)?;
    let options = arg(args, 1);
    let strict = match option(rt, options, "durability")? {
        JsVal::Undefined => false,
        v => match &*rt.checked_text(&v)? {
            "strict" => true,
            "relaxed" => false,
            _ => return Err(rt.throw_str("TypeError: Invalid durability")),
        },
    };
    let expires = match option(rt, options, "expires")? {
        JsVal::Undefined => None,
        v => Some(deadline(rt, &v)?),
    };
    // No permission to bypass user eviction is granted implicitly.
    let _requested = option(rt, options, "persisted")?.to_bool();
    let quota = match option(rt, options, "quota")? {
        JsVal::Undefined => broker::ORIGIN_LIMIT,
        v => {
            let n = rt.number_checked(&v)?.trunc();
            if !(1.0..=9007199254740991.0).contains(&n) {
                return Err(rt.throw_str("TypeError: Invalid bucket quota"));
            }
            (n as usize).min(broker::ORIGIN_LIMIT)
        }
    };
    let Reply::Details(info) = response(
        rt,
        Control::Open(
            name.clone(),
            Settings {
                quota,
                expires,
                strict,
            },
        ),
    )?
    else {
        return Err(error(rt, "UnknownError"));
    };
    let obj = instance(rt, "StorageBucket");
    let db = instance(rt, "IDBFactory");
    let caches = cache::storage(rt, info.id);
    rt.indexed.buckets.factories.insert(db, info.id);
    rt.indexed.buckets.buckets.insert(
        obj,
        Bucket {
            name,
            id: info.id,
            db,
            caches,
        },
    );
    Ok(JsVal::Object(obj))
}

fn keys(rt: &mut JsRuntime) -> ResultVal {
    let Reply::Names(names) = response(rt, Control::Keys)? else {
        return Err(error(rt, "UnknownError"));
    };
    Ok(JsVal::Object(
        rt.alloc_array(names.into_iter().map(JsVal::str).collect()),
    ))
}
fn remove(rt: &mut JsRuntime, a: &[JsVal]) -> ResultVal {
    let name = label(rt, a)?;
    response(rt, Control::Remove(name))?;
    rt.indexed.last_poll = None;
    Ok(JsVal::Undefined)
}
fn estimate(rt: &mut JsRuntime, info: Info) -> JsVal {
    let out = rt.alloc_plain_obj();
    let local = if info.id == 0 {
        rt.web_storage.usage()
    } else {
        0
    };
    let usage = local + info.usage;
    rt.set_prop_raw(out, "usage", number(usage as u64));
    rt.set_prop_raw(out, "quota", number(info.settings.quota.max(usage) as u64));
    JsVal::Object(out)
}
fn lookup(rt: &mut JsRuntime, this: JsVal, k: &str) -> ResultVal {
    let id = receiver(rt, this)?;
    let Some(bucket) = rt.indexed.buckets.buckets.get(&id) else {
        return Err(illegal(rt));
    };
    Ok(match k {
        "name" => JsVal::str(&bucket.name),
        "caches" => JsVal::Object(bucket.caches),
        _ => JsVal::Object(bucket.db),
    })
}
fn call(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], k: &str, global: bool) -> ResultVal {
    let id = receiver(rt, this)?;
    let bucket = if global {
        // WebIDL brand check: any same-agent realm's StorageManager.
        if own_handle(rt, id, 2) != Some(id) {
            return Err(illegal(rt));
        }
        0
    } else if let Some(bucket) = rt.indexed.buckets.buckets.get(&id) {
        bucket.id
    } else {
        return Err(illegal(rt));
    };
    if k == "getDirectory" {
        return files::root(rt, bucket);
    }
    if k == "setExpires" {
        required(rt, a, 1)?;
        let time = deadline(rt, &a[0])?;
        response(rt, Control::Expire(bucket, time))?;
        return Ok(JsVal::Undefined);
    }
    let Reply::Details(info) = response(rt, Control::Stat(bucket))? else {
        return Err(error(rt, "UnknownError"));
    };
    Ok(match k {
        "estimate" => estimate(rt, info),
        "durability" => JsVal::str(if info.settings.strict {
            "strict"
        } else {
            "relaxed"
        }),
        "expires" => info.settings.expires.map_or(JsVal::Null, JsVal::Number),
        _ => JsVal::Bool(false),
    })
}
/// Returns handle `idx` (`0` navigator, `1` manager, `2` storage) registered in
/// the realm that owns `id`.
fn own_handle(rt: &JsRuntime, id: ObjId, idx: usize) -> Option<ObjId> {
    let realm = rt.heap.get(id.0)?.realm;
    let cur = [
        rt.indexed.buckets.navigator,
        rt.indexed.buckets.manager,
        rt.indexed.buckets.storage,
    ];
    rt.realms.indexed_buckets_for(realm, cur)?[idx]
}
fn manage(rt: &mut JsRuntime, this: JsVal, a: &[JsVal], k: &str) -> ResultVal {
    if !matches!(this, JsVal::Object(id) if own_handle(rt, id, 1) == Some(id)) {
        return Err(illegal(rt));
    }
    match k {
        "keys" => keys(rt),
        "open" => open(rt, a),
        _ => remove(rt, a),
    }
}
pub(super) fn task(rt: &mut JsRuntime, r: ResultVal) -> ResultVal {
    let p = rt.create_promise(PromiseState::Pending);
    if rt.indexed.jobs.len() >= 1024 {
        let e = error(rt, "QuotaExceededError");
        rt.settle_promise(p, e, true);
    } else {
        rt.indexed.jobs.push_back(Job::Resolve(p, r));
    }
    Ok(JsVal::Object(p))
}
pub(super) fn install(rt: &mut JsRuntime) {
    if !crate::webcrypto::is_secure_context(rt) {
        return;
    }
    let Some(JsVal::Object(nav)) = rt.heap[rt.global_obj.0]
        .props
        .get("navigator")
        .map(|s| s.value.clone())
    else {
        return;
    };
    cache::install(rt);
    let (_, manager) = interface(rt, "StorageBucketManager", false);
    let (_, storage) = interface(rt, "StorageManager", false);
    let (_, bucket) = interface(rt, "StorageBucket", false);
    let m = instance(rt, "StorageBucketManager");
    let s = instance(rt, "StorageManager");
    let handles = &mut rt.indexed.buckets;
    handles.navigator = Some(nav);
    handles.manager = Some(m);
    handles.storage = Some(s);
    let class = if rt.workers.dedicated() {
        "WorkerNavigator"
    } else {
        "Navigator"
    };
    let proto = rt.dom_interfaces[class];
    macro_rules! property{
        ($name:literal,$idx:expr)=>{
            rt.native_getter(proto,$name,concat!("get ",$name),|rt,t,_|{
                let Some(recv_realm) = crate::web_apis::navigator_realm(rt, &t) else {
                    return Err(illegal(rt));
                };
                let cur = [
                    rt.indexed.buckets.navigator,
                    rt.indexed.buckets.manager,
                    rt.indexed.buckets.storage,
                ];
                let Some(handles) = rt.realms.indexed_buckets_for(recv_realm, cur) else {
                    return Err(illegal(rt));
                };
                Ok(object(handles[$idx]))
            });
            rt.heap[proto.0].props.get_mut($name).unwrap().enumerable=true;
        }
    }
    property!("storage", 2);
    property!("storageBuckets", 1);
    macro_rules! operations{
        ($proto:expr,$global:literal,$($name:literal),+)=>{$(
            rt.set_native_method($proto,$name,|rt,t,a|{
                let r=call(rt,t,a,$name,$global);
                task(rt,r)
            });
        )+};
    }
    macro_rules! manager_operations{
        ($($name:literal),+)=>{$(
            rt.set_native_method(manager,$name,|rt,t,a|{
                let r=manage(rt,t,a,$name);
                task(rt,r)
            });
        )+};
    }
    manager_operations!("open", "delete", "keys");
    operations!(storage, true, "estimate", "persisted", "getDirectory");
    operations!(
        bucket,
        false,
        "estimate",
        "persisted",
        "expires",
        "setExpires",
        "durability",
        "getDirectory"
    );
    if !rt.workers.dedicated() {
        operations!(storage, true, "persist");
        operations!(bucket, false, "persist");
    }
    getters!(rt, bucket, lookup, "name", "indexedDB", "caches");
    files::install(rt);
    idl::finish(rt, "StorageManager", None, 0, "", "");
    idl::finish(rt, "StorageBucketManager", None, 0, "open delete", "");
    idl::finish(rt, "StorageBucket", None, 0, "setExpires", "");
}
