//! Bounded, document-local performance timeline. Wall clock time is used
//! only for timeOrigin. Relative timestamps use the runtime's monotonic clock.
use crate::structured::Snapshot;
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::{ConsoleEntry, JsRuntime, LogLevel};
use ferrum_net::{HttpResponse, Url};
use crate::value::JsString;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const TYPES: [&str; 5] = ["mark", "measure", "navigation", "resource", "paint"];
const LIMIT: usize = 4096;
#[derive(Clone)]
pub struct Entry {
    pub id: ObjId,
    name: JsString,
    kind: &'static str,
    start: f64,
}
#[derive(Clone)]
pub struct Listener {
    pub callback: ObjId,
    filter: Vec<&'static str>,
    pub pending: Vec<Entry>,
    single: Option<bool>,
}
pub(crate) struct Timeline {
    queued: bool,
    listeners: Vec<ObjId>,
    entries: Vec<Entry>,
    resource_limit: usize,
    origin: f64,
    timing: Option<ObjId>,
    navigation: Option<ObjId>,
    performance: Option<ObjId>,
    painted: bool,
}
impl Default for Timeline {
    fn default() -> Self {
        Self {
            queued: false,
            listeners: Vec::new(),
            entries: Vec::new(),
            resource_limit: 250,
            origin: 0.,
            timing: None,
            navigation: None,
            performance: None,
            painted: false,
        }
    }
}

impl Timeline {
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.listeners
            .iter()
            .copied()
            .chain(self.entries.iter().map(|e| e.id))
            .chain(self.timing)
            .chain(self.navigation)
            .chain(self.performance)
    }
    pub fn busy(&self) -> bool {
        self.queued
    }
}
fn queue(rt: &mut JsRuntime, e: Entry) {
    for &id in &rt.timeline.listeners {
        if let ObjectKind::PerformanceObserver(listener) = &mut rt.heap[id.0].kind
            && listener.filter.contains(&e.kind)
            && listener.pending.len() < LIMIT
        {
            listener.pending.push(e.clone());
            rt.timeline.queued = true;
        }
    }
    if e.kind == "resource"
        && rt
            .timeline
            .entries
            .iter()
            .filter(|e| e.kind == "resource")
            .count()
            >= rt.timeline.resource_limit
    {
        return;
    }
    if rt.timeline.entries.len() >= LIMIT {
        if let Some(i) = rt
            .timeline
            .entries
            .iter()
            .position(|item| matches!(item.kind, "measure" | "mark"))
        {
            rt.timeline.entries.remove(i);
        } else {
            return;
        }
    }
    rt.timeline.entries.push(e);
}
fn entry(rt: &mut JsRuntime, kind: &'static str, name: &str, start: f64, duration: f64) -> Entry {
    let proto = match kind {
        "resource" => "PerformanceResourceTiming",
        "navigation" => "PerformanceNavigationTiming",
        "mark" => "PerformanceMark",
        "measure" => "PerformanceMeasure",
        _ => "PerformancePaintTiming",
    };
    let id = rt.alloc_obj(Some(rt.dom_interfaces[proto]), ObjectKind::Ordinary);
    let name = JsString::from(name);
    rt.set_prop_raw(id, "name", JsVal::Str(name.clone()));
    rt.set_prop_raw(id, "entryType", JsVal::str(kind));
    rt.set_prop_raw(id, "startTime", JsVal::Number(start));
    rt.set_prop_raw(id, "duration", JsVal::Number(duration));
    Entry {
        id,
        kind,
        name,
        start,
    }
}
fn add_detail(rt: &mut JsRuntime, id: ObjId, opts: &JsVal) -> Result<(), JsVal> {
    let mut value = JsVal::Null;
    if matches!(opts, JsVal::Object(_)) {
        let detail = rt.get_prop(opts, "detail")?;
        if !matches!(detail, JsVal::Undefined) {
            value = Snapshot::capture(rt, &detail, 1024 * 1024)?.restore(rt);
        }
    }
    rt.set_prop_raw(id, "detail", value);
    Ok(())
}
fn time(rt: &mut JsRuntime, v: &JsVal, fallback: f64) -> Result<f64, JsVal> {
    match v {
        JsVal::Undefined => Ok(fallback),
        JsVal::Number(t) if t.is_finite() && *t >= 0. => Ok(*t),
        JsVal::Number(_) => Err(rt.throw_str("TypeError: invalid performance timestamp")),
        _ => {
            let k = rt.val_to_string(v);
            if let Some(e) = rt
                .timeline
                .entries
                .iter()
                .rev()
                .find(|e| e.kind == "mark" && &*e.name == k)
            {
                return Ok(e.start);
            }
            if let Some(n) = rt.timeline.navigation
                && let Some(slot) = rt.heap[n.0].props.get(&k)
                && let JsVal::Number(value) = slot.value
            {
                return Ok(value);
            }
            Err(rt.throw_str("SyntaxError: performance mark not found"))
        }
    }
}
fn user(rt: &mut JsRuntime, args: &[JsVal], kind: &'static str) -> Result<JsVal, JsVal> {
    let Some(arg) = args.first() else {
        return Err(rt.throw_str("TypeError: performance entry name is required"));
    };
    let name = rt.val_to_string(arg);
    let opts = args.get(1).unwrap_or(&JsVal::Undefined);
    let now = rt.now_ms();
    let (start, duration) = if kind == "mark" {
        let raw = if matches!(opts, JsVal::Object(_)) {
            rt.get_prop(opts, "startTime")?
        } else {
            JsVal::Undefined
        };
        let t = raw.to_number();
        if !matches!(raw, JsVal::Undefined) && (!t.is_finite() || t < 0.) {
            return Err(rt.throw_str("TypeError: invalid mark startTime"));
        }
        (
            if matches!(raw, JsVal::Undefined) {
                now
            } else {
                t
            },
            0.,
        )
    } else if matches!(opts, JsVal::Object(_)) {
        let a = rt.get_prop(opts, "start")?;
        let b = rt.get_prop(opts, "end")?;
        let d = rt.get_prop(opts, "duration")?;
        let duration = d.to_number();
        let (start, end, has_duration) = (
            !matches!(a, JsVal::Undefined),
            !matches!(b, JsVal::Undefined),
            !matches!(d, JsVal::Undefined),
        );
        if args.get(2).is_some_and(|v| !matches!(v, JsVal::Undefined))
            || (has_duration && (start == end || duration < 0. || !duration.is_finite()))
        {
            return Err(rt.throw_str("TypeError: invalid performance measure options"));
        }
        let mut from = time(rt, &a, 0.)?;
        let mut to = time(rt, &b, now)?;
        if has_duration {
            if start {
                to = from + duration
            } else {
                from = to - duration
            }
        }
        (from, to - from)
    } else {
        let from = time(rt, opts, 0.)?;
        let to = time(rt, args.get(2).unwrap_or(&JsVal::Undefined), now)?;
        (from, to - from)
    };
    let e = entry(rt, kind, &name, start, duration);
    let id = e.id;
    add_detail(rt, id, opts)?;
    queue(rt, e);
    Ok(JsVal::Object(id))
}

fn filter(
    rt: &mut JsRuntime,
    this: JsVal,
    ty: Option<String>,
    name: Option<String>,
) -> Result<JsVal, JsVal> {
    let entries = if let JsVal::Object(id) = this
        && let ObjectKind::PerformanceList(entries) = &rt.heap[id.0].kind
    {
        entries
    } else {
        &rt.timeline.entries
    };
    let mut selected: Vec<_> = entries
        .iter()
        .filter(|e| {
            ty.as_ref().is_none_or(|s| e.kind == s) && name.as_ref().is_none_or(|s| &*e.name == s)
        })
        .collect();
    selected.sort_by(|a, b| a.start.total_cmp(&b.start));
    let ids = selected.into_iter().map(|e| JsVal::Object(e.id)).collect();
    Ok(JsVal::Object(rt.alloc_array(ids)))
}
fn getters(rt: &mut JsRuntime, o: ObjId) {
    rt.set_native_method(o, "getEntries", |rt, t, _| filter(rt, t, None, None));
    rt.set_native_method(o, "getEntriesByType", |rt, t, a| {
        let kind = rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined));
        filter(rt, t, Some(kind), None)
    });
    rt.set_native_method(o, "getEntriesByName", |rt, t, a| {
        let name = rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined));
        let kind = a
            .get(1)
            .filter(|v| !matches!(v, JsVal::Undefined))
            .map(|v| rt.val_to_string(v));
        filter(rt, t, kind, Some(name))
    });
}
fn clear(rt: &mut JsRuntime, args: &[JsVal], kind: &str) -> Result<JsVal, JsVal> {
    let name = args
        .first()
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(|v| rt.val_to_string(v));
    rt.timeline
        .entries
        .retain(|e| e.kind != kind || name.as_ref().is_some_and(|s| s != &*e.name));
    Ok(JsVal::Undefined)
}
fn receiver(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(o) = this
        && matches!(rt.heap[o.0].kind, ObjectKind::PerformanceObserver(_))
    {
        Ok(o)
    } else {
        Err(rt.throw_str("TypeError: invalid performance observer"))
    }
}
fn observe(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let id = receiver(rt, this)?;
    let Some(opts @ JsVal::Object(_)) = args.first() else {
        return Err(rt.throw_str("TypeError: expected observer options"));
    };
    let many = rt.get_prop(opts, "entryTypes")?;
    let kind = rt.get_prop(opts, "type")?;
    let buffered = rt.get_prop(opts, "buffered")?;
    let single = matches!(many, JsVal::Undefined);
    if single == matches!(kind, JsVal::Undefined)
        || !single && !matches!(buffered, JsVal::Undefined)
    {
        return Err(rt.throw_str("TypeError: use type or entryTypes"));
    }
    let names = if single {
        vec![rt.val_to_string(&kind)]
    } else {
        rt.iterable_to_vec(&many)?
            .iter()
            .map(|v| rt.val_to_string(v))
            .collect()
    };
    let types = TYPES
        .into_iter()
        .filter(|&t| names.iter().any(|s| s == t))
        .collect::<Vec<_>>();
    if types.is_empty() {
        return Ok(JsVal::Undefined);
    }
    let ObjectKind::PerformanceObserver(obs) = &mut rt.heap[id.0].kind else {
        unreachable!()
    };
    if obs.single.is_some_and(|mode| mode != single) {
        return Err(rt.throw_str("InvalidModificationError: incompatible observer type"));
    }
    obs.single = Some(single);
    if !single {
        obs.filter.clear();
    }
    for &ty in &types {
        if !obs.filter.contains(&ty) {
            obs.filter.push(ty);
        }
    }
    if buffered.to_bool() {
        obs.pending.extend(
            rt.timeline
                .entries
                .iter()
                .filter(|e| types.contains(&e.kind))
                .take(LIMIT.saturating_sub(obs.pending.len()))
                .cloned(),
        );
        rt.timeline.queued |= !obs.pending.is_empty();
    }
    if !rt.timeline.listeners.contains(&id) {
        rt.timeline.listeners.push(id);
    }
    Ok(JsVal::Undefined)
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if !std::mem::take(&mut rt.timeline.queued) {
        return false;
    }
    let mut ran = false;
    for id in rt.timeline.listeners.clone() {
        let ObjectKind::PerformanceObserver(obs) = &mut rt.heap[id.0].kind else {
            continue;
        };
        if obs.pending.is_empty() {
            continue;
        }
        let callback = obs.callback;
        let entries = std::mem::take(&mut obs.pending);
        let list = rt.alloc_obj(
            Some(rt.dom_interfaces["PerformanceObserverEntryList"]),
            ObjectKind::PerformanceList(entries),
        );
        let this = JsVal::Object(id);
        rt.step_budget = rt.task_budget();
        if let Err(err) = rt.call_function(callback, this.clone(), &[JsVal::Object(list), this]) {
            let message = rt.format_console_val(&err, 0);
            rt.console.push(ConsoleEntry {
                level: LogLevel::Error,
                text: format!("PerformanceObserver: {message}"),
            });
        }
        rt.drain_microtasks();
        ran = true;
    }
    ran
}

const NAV_TIMES: [&str; 19] = [
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "secureConnectionStart",
    "connectEnd",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];
fn wall_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0., |d| d.as_secs_f64() * 1000.)
}
impl JsRuntime {
    pub fn navigation_clock(&mut self, start: Instant, response: Option<(u64, usize, Option<ferrum_net::HttpVersion>)>) {
        self.start_instant = start;
        self.timeline.origin = wall_ms() - self.now_ms();
        let (Some(perf), Some(timing), Some(nav)) = (
            self.timeline.performance,
            self.timeline.timing,
            self.timeline.navigation,
        ) else {
            return;
        };
        self.set_prop_raw(perf, "timeOrigin", JsVal::Number(self.timeline.origin));
        self.set_prop_raw(
            timing,
            "navigationStart",
            JsVal::Number(self.timeline.origin),
        );
        self.set_prop_raw(timing, "fetchStart", JsVal::Number(self.timeline.origin));
        self.set_prop_raw(timing, "domLoading", JsVal::Number(wall_ms()));
        if let Some((duration, decoded, version)) = response {
            self.set_prop_raw(nav, "nextHopProtocol", JsVal::str(version.map(|v| v.alpn()).unwrap_or_default()));
            let response_end = (duration as f64).min(self.now_ms());
            self.set_prop_raw(nav, "responseEnd", JsVal::Number(response_end));
            self.set_prop_raw(
                timing,
                "responseEnd",
                JsVal::Number(self.timeline.origin + response_end),
            );
            self.set_prop_raw(nav, "decodedBodySize", JsVal::Number(decoded as f64));
        }
    }
    pub fn navigation_event(&mut self, name: &'static str) {
        if let (Some(id), Some(legacy)) = (self.timeline.navigation, self.timeline.timing) {
            let now = self.now_ms();
            self.set_prop_raw(id, name, JsVal::Number(now));
            self.set_prop_raw(legacy, name, JsVal::Number(self.timeline.origin + now));
            if name == "loadEventEnd" {
                self.set_prop_raw(id, "duration", JsVal::Number(now));
            }
        }
    }
    pub fn record_paint(&mut self) {
        if self.timeline.painted {
            return;
        }
        self.timeline.painted = true;
        let t = self.now_ms();
        let e = entry(self, "paint", "first-paint", t, 0.);
        queue(self, e);
    }
    pub fn record_resource(&mut self, initial: &str, resp: &HttpResponse, initiator: &str) {
        self.record_resource_bytes(initial,resp,initiator,resp.body.len());
    }
    pub(crate) fn record_resource_bytes(&mut self, initial:&str,resp:&HttpResponse,initiator:&str,decoded:usize) {
        let Ok(url) = Url::parse(initial) else {
            return;
        };
        if !matches!(url.scheme.as_str(), "http" | "https") {
            return;
        }
        let end = self.now_ms();
        let elapsed = (resp.duration_ms as f64).min(end);
        let start = end - elapsed;
        let e = entry(self, "resource", initial, start, elapsed);
        let same_origin = url.same_origin(&self.base_url)
            && resp.final_url.same_origin(&self.base_url)
            && !self.frames.opaque;
        self.set_prop_raw(e.id, "initiatorType", JsVal::str(initiator));
        self.set_prop_raw(e.id, "fetchStart", JsVal::Number(start));
        self.set_prop_raw(e.id, "responseEnd", JsVal::Number(end));
        // Only expose data that the HTTP transport actually measured.
        for key in [
            "redirectStart",
            "redirectEnd",
            "domainLookupStart",
            "domainLookupEnd",
            "connectStart",
            "connectEnd",
            "secureConnectionStart",
            "requestStart",
            "responseStart",
            "transferSize",
            "encodedBodySize",
        ] {
            self.set_prop_raw(e.id, key, JsVal::Number(0.));
        }
        self.set_prop_raw(
            e.id,
            "decodedBodySize",
            JsVal::Number(if same_origin {
                decoded as f64
            } else {
                0.
            }),
        );
        self.set_prop_raw(
            e.id,
            "responseStatus",
            JsVal::Number(if same_origin { resp.status as f64 } else { 0. }),
        );
        let protocol = resp.version.filter(|_| same_origin).map(|v| v.alpn()).unwrap_or_default();
        self.set_prop_raw(e.id, "nextHopProtocol", JsVal::str(protocol));
        queue(self, e);
    }
}
pub(crate) fn install(rt: &mut JsRuntime) {
    for name in [
        "PerformanceEntry",
        "PerformanceResourceTiming",
        "PerformanceNavigationTiming",
        "PerformancePaintTiming",
        "PerformanceMark",
        "PerformanceMeasure",
        "PerformanceObserverEntryList",
    ] {
        let base = match name {
            "PerformanceEntry" | "PerformanceObserverEntryList" => rt.object_proto,
            "PerformanceNavigationTiming" => rt.dom_interfaces["PerformanceResourceTiming"],
            _ => rt.dom_interfaces["PerformanceEntry"],
        };
        let proto = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
        let ctor = if name == "PerformanceMark" {
            rt.alloc_native_fn(name, |rt, _, args| user(rt, args, "mark"))
        } else {
            rt.alloc_native_fn(name, |rt, _, _| {
                Err(rt.throw_str("TypeError: illegal constructor"))
            })
        };
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
        rt.set_global(name, JsVal::Object(ctor));
        rt.dom_interfaces.insert(name, proto);
    }
    rt.set_native_method(
        rt.dom_interfaces["PerformanceEntry"],
        "toJSON",
        |rt, this, _| {
            let obj = rt.alloc_plain_obj();
            for key in rt.enumerable_keys(&this) {
                let val = rt.get_prop(&this, &key)?;
                rt.set_prop_raw(obj, &key, val);
            }
            Ok(JsVal::Object(obj))
        },
    );
    getters(rt, rt.dom_interfaces["PerformanceObserverEntryList"]);
    let perf = rt.alloc_plain_obj();
    rt.timeline.performance = Some(perf);
    rt.set_global("performance", JsVal::Object(perf));
    getters(rt, perf);
    rt.set_native_method(perf, "now", |rt, _, _| Ok(JsVal::Number(rt.now_ms())));
    rt.set_native_method(perf, "mark", |rt, _, args| user(rt, args, "mark"));
    rt.set_native_method(perf, "measure", |rt, _, args| user(rt, args, "measure"));
    rt.set_native_method(perf, "clearMarks", |rt, _, args| clear(rt, args, "mark"));
    rt.set_native_method(perf, "clearMeasures", |rt, _, args| {
        clear(rt, args, "measure")
    });
    rt.set_native_method(perf, "clearResourceTimings", |rt, _, _| {
        clear(rt, &[], "resource")
    });
    rt.set_native_method(perf, "setResourceTimingBufferSize", |rt, _, args| {
        rt.timeline.resource_limit =
            args.first().map_or(0, JsVal::to_u32).min(LIMIT as u32) as usize;
        Ok(JsVal::Undefined)
    });
    let legacy = rt.alloc_plain_obj();
    let nav = entry(rt, "navigation", &rt.base_url.to_string(), 0., 0.);
    rt.timeline.timing = Some(legacy);
    rt.timeline.navigation = Some(nav.id);
    for key in NAV_TIMES {
        rt.set_prop_raw(nav.id, key, JsVal::Number(0.));
        rt.set_prop_raw(legacy, key, JsVal::Number(0.));
    }
    for key in [
        "redirectCount",
        "transferSize",
        "encodedBodySize",
        "decodedBodySize",
    ] {
        rt.set_prop_raw(nav.id, key, JsVal::Number(0.));
    }
    rt.set_prop_raw(nav.id, "type", JsVal::str("navigate"));
    rt.set_prop_raw(nav.id, "initiatorType", JsVal::str("navigation"));
    rt.set_prop_raw(nav.id, "nextHopProtocol", JsVal::str(""));
    rt.set_prop_raw(perf, "timing", JsVal::Object(legacy));
    let mem = rt.alloc_plain_obj();
    rt.set_prop_raw(mem, "jsHeapSizeLimit", JsVal::Number(4395630592.0));
    rt.set_prop_raw(mem, "totalJSHeapSize", JsVal::Number(84000000.0));
    rt.set_prop_raw(mem, "usedJSHeapSize", JsVal::Number(77000000.0));
    rt.set_native_method(mem, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(mem, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(mem, "dispatchEvent", |_, _, _| Ok(JsVal::Bool(true)));
    rt.set_prop_raw(perf, "memory", JsVal::Object(mem));
    rt.set_native_method(perf, "toJSON", |rt, this, _| {
        let o = rt.alloc_plain_obj();
        if let Ok(v) = rt.get_prop(&this, "timing") {
            rt.set_prop_raw(o, "timing", v);
        }
        if let Ok(v) = rt.get_prop(&this, "timeOrigin") {
            rt.set_prop_raw(o, "timeOrigin", v);
        }
        Ok(JsVal::Object(o))
    });
    let oldnav = rt.alloc_plain_obj();
    rt.set_prop_raw(oldnav, "type", JsVal::Number(0.));
    rt.set_prop_raw(oldnav, "redirectCount", JsVal::Number(0.));
    rt.set_prop_raw(perf, "navigation", JsVal::Object(oldnav));
    rt.navigation_clock(rt.start_instant, None);
    queue(rt, nav);
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("PerformanceObserver", proto);
    let ctor=rt.alloc_native_fn("PerformanceObserver",|rt,_,args|{
        let Some(&JsVal::Object(callback))=args.first().filter(|v|matches!(v,JsVal::Object(f) if matches!(rt.heap[f.0].kind,ObjectKind::Function(_)|ObjectKind::Proxy{..})))else{
            return Err(rt.throw_str("TypeError: observer callback must be callable"));
        };
        let proto=rt.dom_interfaces["PerformanceObserver"];
        let listener=Listener{callback,pending:Vec::new(),filter:Vec::new(),single:None};
        Ok(JsVal::Object(rt.alloc_obj(Some(proto),ObjectKind::PerformanceObserver(Box::new(listener)))))
    });
    let supported = rt.alloc_array(TYPES.into_iter().map(JsVal::str).collect());
    rt.set_prop_raw(ctor, "supportedEntryTypes", JsVal::Object(supported));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_native_method(proto, "observe", observe);
    rt.set_native_method(proto, "disconnect", |rt, this, _| {
        let id = receiver(rt, this)?;
        rt.timeline.listeners.retain(|&n| id != n);
        if let ObjectKind::PerformanceObserver(o) = &mut rt.heap[id.0].kind {
            o.pending.clear();
            o.filter.clear();
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "takeRecords", |rt, this, _| {
        let id = receiver(rt, this)?;
        let ObjectKind::PerformanceObserver(o) = &mut rt.heap[id.0].kind else {
            unreachable!()
        };
        let entries = o.pending.drain(..).map(|e| JsVal::Object(e.id)).collect();
        Ok(JsVal::Object(rt.alloc_array(entries)))
    });
    rt.set_global("PerformanceObserver", JsVal::Object(ctor));
}
