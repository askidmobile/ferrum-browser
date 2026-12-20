//! FileSystemObserver records cross the same storage partition as file
//! operations. Subscription stamps rule out replay on rapid re-observe.
use super::*;
use backend::{Change, Kind};
use std::collections::BTreeMap;
const MAX_SCOPES: usize = 128;
const MAX_RECORDS: usize = 1024;
#[derive(Clone)]
struct Scope {
    root: Handle,
    start: u64,
    recursive: bool,
}
struct Subscription {
    callback: ObjId,
    scopes: Vec<Scope>,
}
#[derive(Default)]
pub(super) struct Observers {
    listeners: BTreeMap<usize, Subscription>,
    last_poll: Option<Instant>,
}
impl Observers {
    pub(super) fn roots(&self, visit: &mut dyn FnMut(ObjId)) {
        for (&id, s) in &self.listeners {
            if !s.scopes.is_empty() {
                visit(ObjId::new(id))
            }
        }
    }
    pub(super) fn edges(&self, id: ObjId, visit: &mut dyn FnMut(ObjId)) {
        if let Some(s) = self.listeners.get(&id.0) {
            visit(s.callback)
        }
    }
    pub(super) fn sweep(&mut self, live: &[bool]) {
        self.listeners.retain(|i, _| live[*i])
    }
    pub(super) fn discard_realm(
        &mut self,
        realm: u16,
        heap: &[crate::value::JsObject],
        client: Option<&Client>,
    ) {
        let mut cleared = false;
        for (&id, sub) in &mut self.listeners {
            if !sub.scopes.is_empty() && heap.get(id).is_some_and(|o| o.realm == realm) {
                sub.scopes.clear();
                cleared = true;
            }
        }
        if cleared
            && self.len() == 0
            && let Some(c) = client
        {
            c.issue("", 0, Op::File(Action::Disconnect));
        }
    }
    fn len(&self) -> usize {
        self.listeners.values().map(|l| l.scopes.len()).sum()
    }
    pub(super) fn due(&self) -> bool {
        !self.listeners.is_empty()
            && self
                .last_poll
                .is_none_or(|v| v.elapsed() >= Duration::from_millis(40))
            && self.listeners.values().any(|s| !s.scopes.is_empty())
    }
    pub(super) fn changed(&mut self) {
        self.last_poll = None
    }
}
fn observe(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ResultVal {
    let id = receiver(rt, t)?;
    if !rt.indexed.files.observers.listeners.contains_key(&id.0) {
        return Err(illegal(rt));
    }
    let h = entry(rt, arg(args, 0))?;
    let recursive = option(rt, arg(args, 1), "recursive")?.to_bool();
    if rt.indexed.files.observers.len() >= MAX_SCOPES {
        return Err(error(rt, "QuotaExceededError"));
    }
    let Answer::Size(start) = h.query(rt, Action::Observe(h.path.clone(), h.directory))? else {
        return Err(error(rt, "UnknownError"));
    };
    let listener = rt.indexed.files.observers.listeners.get_mut(&id.0).unwrap();
    listener.scopes.retain(|s| s.root != h);
    listener.scopes.push(Scope {
        root: h,
        start,
        recursive,
    });
    Ok(JsVal::Undefined)
}
fn stop(rt: &mut JsRuntime, t: JsVal, h: Option<Handle>) -> ResultVal {
    let id = receiver(rt, t)?;
    let list = &mut rt.indexed.files.observers;
    let Some(s) = list.listeners.get_mut(&id.0) else {
        return Err(illegal(rt));
    };
    s.scopes
        .retain(|v| h.as_ref().is_some_and(|h| v.root != *h));
    if list.len() == 0
        && let Some(c) = &rt.indexed.client
    {
        c.issue("", 0, Op::File(Action::Disconnect));
    }
    Ok(JsVal::Undefined)
}
fn parts(rt: &mut JsRuntime, base: &str, path: &str) -> JsVal {
    let a = path
        .strip_prefix(base)
        .unwrap_or("")
        .split('/')
        .filter(|c| !c.is_empty())
        .map(JsVal::str)
        .collect();
    JsVal::Object(rt.alloc_array(a))
}
impl Scope {
    fn contains(&self, path: &str) -> bool {
        let r = &self.root;
        r.path == path
            || r.directory
                && if self.recursive {
                    backend::inside(&r.path, path)
                } else {
                    !path.is_empty() && backend::parent(path) == r.path
                }
    }
    fn record(&self, rt: &mut JsRuntime, c: &Change) -> Option<JsVal> {
        if c.seq <= self.start || c.kind != Kind::Unknown && self.root.bucket != c.bucket {
            return None;
        }
        let current = self.contains(&c.path);
        let before = c.from.as_ref().filter(|v| self.contains(v));
        let (label, path) = match c.kind {
            Kind::Unknown => ("unknown", self.root.path.as_str()),
            Kind::Moved if current && before.is_some() => ("moved", c.path.as_str()),
            Kind::Moved if !current => ("disappeared", before?.as_str()),
            _ if !current => return None,
            Kind::Disappeared => ("disappeared", c.path.as_str()),
            Kind::Modified => ("modified", c.path.as_str()),
            _ => ("appeared", c.path.as_str()),
        };
        let o = rt.alloc_plain_obj();
        let root = self.root.clone().value(rt);
        let changed = if matches!(label, "disappeared" | "unknown") {
            JsVal::Null
        } else {
            Handle {
                bucket: c.bucket,
                path: path.to_string(),
                directory: c.directory,
            }
            .value(rt)
        };
        let rel = parts(rt, &self.root.path, path);
        let old = if label == "moved" {
            parts(rt, &self.root.path, before?)
        } else {
            JsVal::Null
        };
        rt.set_prop_raw(o, "root", root);
        rt.set_prop_raw(o, "changedHandle", changed);
        rt.set_prop_raw(o, "type", JsVal::str(label));
        rt.set_prop_raw(o, "relativePathComponents", rel);
        rt.set_prop_raw(o, "relativePathMovedFrom", old);
        Some(JsVal::Object(o))
    }
}
pub(super) fn poll(rt: &mut JsRuntime) -> bool {
    let watchers = &mut rt.indexed.files.observers;
    if !watchers.due() {
        return false;
    }
    watchers.last_poll = Some(Instant::now());
    let Some(client) = &rt.indexed.client else {
        return false;
    };
    let changes = match client.issue("", 0, Op::File(Action::Poll)) {
        Reply::File(Answer::Changes(items)) => items,
        _ => {
            for s in watchers.listeners.values_mut() {
                s.scopes.clear()
            }
            return false;
        }
    };
    if changes.is_empty() {
        return false;
    }
    let ids: Vec<_> = rt
        .indexed
        .files
        .observers
        .listeners
        .iter()
        .filter(|(_, s)| !s.scopes.is_empty())
        .map(|(id, _)| *id)
        .collect();
    let mut count = 0;
    for id in ids {
        let realm = rt.heap.get(id).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            continue;
        }
        let Some(sub) = rt.indexed.files.observers.listeners.get(&id) else {
            continue;
        };
        let callback = sub.callback;
        let scopes = sub.scopes.clone();
        rt.with_realm(realm, |rt| {
            let mut records = Vec::new();
            'events: for change in &changes {
                for s in &scopes {
                    if count == MAX_RECORDS {
                        break 'events;
                    }
                    if let Some(r) = s.record(rt, change) {
                        records.push(r);
                        count += 1
                    }
                }
            }
            if count == MAX_RECORDS {
                records.clear();
                for scope in &scopes {
                    let unknown = Change {
                        seq: u64::MAX,
                        bucket: scope.root.bucket,
                        path: String::new(),
                        kind: Kind::Unknown,
                        from: None,
                        directory: true,
                    };
                    if let Some(v) = scope.record(rt, &unknown) {
                        records.push(v)
                    }
                }
            }
            if !records.is_empty() {
                rt.begin_task();
                let list = JsVal::Object(rt.alloc_array(records));
                let observer = JsVal::Object(ObjId::new(id));
                if let Err(e) = rt.call_function(callback, observer.clone(), &[list, observer]) {
                    let text = rt.val_to_string(&e);
                    rt.push_console_entry(crate::ConsoleEntry {
                        level: crate::LogLevel::Error,
                        text,
                    });
                }
                rt.drain_microtasks();
            }
        });
    }
    true
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = crate::channels::interface(
        rt,
        "FileSystemObserver",
        |rt, _, a| {
            let Some(&JsVal::Object(callback))=a.first().filter(|v|matches!(v,JsVal::Object(f) if matches!(rt.heap[f.0].kind,ObjectKind::Function(_)|ObjectKind::Proxy{..})))else{
            return Err(illegal(rt))
        };
            let id = instance(rt, "FileSystemObserver");
            rt.indexed.files.observers.listeners.insert(
                id.0,
                Subscription {
                    callback,
                    scopes: Vec::new(),
                },
            );
            Ok(JsVal::Object(id))
        },
        false,
    );
    rt.set_native_method(p, "observe", |rt, t, a| {
        let r = observe(rt, t, a);
        buckets::task(rt, r)
    });
    rt.set_native_method(p, "unobserve", |rt, t, a| {
        let h = entry(rt, arg(a, 0))?;
        stop(rt, t, Some(h))
    });
    rt.set_native_method(p, "disconnect", |rt, t, _| stop(rt, t, None));
    idl::finish(rt, "FileSystemObserver", None, 1, "observe unobserve", "");
}
