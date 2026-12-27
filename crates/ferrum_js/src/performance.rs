//! Bounded, document-local performance timeline. Wall clock time is used
//! only for timeOrigin. Relative timestamps use the runtime's monotonic clock.
use crate::structured::Snapshot;
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::web_apis::throw_dom_exception;
use crate::{ConsoleEntry, JsRuntime, LogLevel};
use ferrum_net::{HttpResponse, NetworkTiming, Url};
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
    pub(crate) profilers: crate::profiler::Registry,
    queued: bool,
    listeners: Vec<ObjId>,
    entries: Vec<Entry>,
    resource_limit: usize,
    origin: f64,
    timing: Option<ObjId>,
    timing_values: [u64; 21],
    old_navigation: Option<ObjId>,
    navigation: Option<ObjId>,
    performance: Option<ObjId>,
    painted: bool,
}
impl Default for Timeline {
    fn default() -> Self {
        Self {
            profilers: Default::default(),
            queued: false,
            listeners: Vec::new(),
            entries: Vec::new(),
            resource_limit: 250,
            origin: 0.,
            timing: None,
            timing_values: [0; 21],
            old_navigation: None,
            navigation: None,
            performance: None,
            painted: false,
        }
    }
}

fn timing_index(name: &str) -> Option<usize> {
    TIMING_JSON.iter().position(|&k| k == name)
}

#[inline]
fn to_legacy_ms(stamp: f64) -> u64 {
    if stamp.is_finite() && stamp > 0.0 {
        stamp.floor() as u64
    } else {
        0
    }
}

impl Timeline {
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.listeners
            .iter()
            .copied()
            .chain(self.entries.iter().map(|e| e.id))
            .chain(self.timing)
            .chain(self.old_navigation)
            .chain(self.navigation)
            .chain(self.performance)
            .chain(self.profilers.events.iter().copied())
    }
    pub fn busy(&self) -> bool {
        self.queued || self.profilers.busy()
    }
    /// Advances the wall-clock time origin across a parked interval so
    /// `timeOrigin + performance.now()` keeps tracking `Date.now()`.
    pub(crate) fn shift_origin_ms(&mut self, ms: f64) {
        if ms.is_finite() && ms > 0.0 {
            self.origin += ms;
        }
    }
    pub(crate) fn is_platform_object(&self, id: ObjId) -> bool {
        Some(id) == self.performance || Some(id) == self.timing || Some(id) == self.old_navigation
    }
    #[inline]
    pub(crate) fn set_timing(&mut self, name: &str, stamp: f64) {
        if let Some(idx) = timing_index(name) {
            self.timing_values[idx] = to_legacy_ms(stamp);
        }
    }
    #[inline]
    pub(crate) fn get_timing(&self, name: &str) -> u64 {
        timing_index(name).map_or(0, |idx| self.timing_values[idx])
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
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces[proto]),
        ObjectKind::PerformanceEntry(proto),
    );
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
fn legacy_name(name: &str) -> bool {
    matches!(name, "navigationStart" | "domLoading") || NAV_TIMES.contains(&name)
}

// User Timing accepts the legacy PerformanceTiming attributes as names,
// not arbitrary numeric fields of PerformanceNavigationTiming. An absent
// milestone has an absolute stamp of zero. A real event at the navigation
// origin also has a *relative* stamp of zero and must remain valid.
fn legacy_time(rt: &mut JsRuntime, name: &str) -> Result<f64, JsVal> {
    if rt.workers.dedicated() {
        return Err(rt.throw_str("TypeError: navigation timing requires a window"));
    }
    if name == "navigationStart" {
        return Ok(0.);
    }
    if rt.timeline.timing.is_some() {
        let value = rt.timeline.get_timing(name);
        if value > 0 {
            let nav_start = rt.timeline.timing_values[0];
            return Ok((value as f64 - nav_start as f64).max(0.));
        }
    }
    Err(throw_dom_exception(rt, 15, "InvalidAccessError"))
}

fn time(rt: &mut JsRuntime, v: &JsVal, fallback: f64) -> Result<f64, JsVal> {
    match v {
        JsVal::Undefined => Ok(fallback),
        JsVal::Number(t) if t.is_finite() && *t >= 0. => Ok(*t),
        JsVal::Number(_) => Err(rt.throw_str("TypeError: invalid performance timestamp")),
        _ => {
            let k = rt.checked_text(v)?;
            if legacy_name(&k) {
                return legacy_time(rt, &k);
            }
            if let Some(e) = rt
                .timeline
                .entries
                .iter()
                .rev()
                .find(|e| e.kind == "mark" && e.name == k)
            {
                return Ok(e.start);
            }
            Err(crate::errors::dom(
                rt,
                "SyntaxError",
                &format!("The mark '{k}' does not exist."),
                Some(12),
            ))
        }
    }
}
fn user_entry(rt: &mut JsRuntime, args: &[JsVal], kind: &'static str) -> Result<Entry, JsVal> {
    let Some(arg) = args.first() else {
        return Err(rt.throw_str("TypeError: performance entry name is required"));
    };
    let name = rt.checked_text(arg)?;
    let opts = args.get(1).unwrap_or(&JsVal::Undefined);
    // Web IDL reads dictionary members once in lexicographic order.
    // Clone detail only after the time options have been validated.
    let detail = if matches!(opts, JsVal::Object(_)) {
        rt.get_prop(opts, "detail")?
    } else {
        JsVal::Undefined
    };
    let (start, duration) = if kind == "mark" {
        let raw = if matches!(opts, JsVal::Object(_)) {
            rt.get_prop(opts, "startTime")?
        } else if !opts.is_nullish() {
            return Err(rt.throw_str("TypeError: invalid mark options"));
        } else {
            JsVal::Undefined
        };
        let t = if matches!(raw, JsVal::Undefined) {
            rt.now_ms()
        } else {
            rt.number_checked(&raw)?
        };
        if !t.is_finite() || t < 0. {
            return Err(rt.throw_str("TypeError: invalid mark startTime"));
        }
        if !rt.workers.dedicated() && legacy_name(&name) {
            return Err(throw_dom_exception(rt, 12, "SyntaxError"));
        }
        (t, 0.)
    } else if matches!(opts, JsVal::Object(_)) {
        let d = rt.get_prop(opts, "duration")?;
        let has_duration = !matches!(d, JsVal::Undefined);
        let duration = rt.number_checked(&d)?;
        if has_duration && !duration.is_finite() {
            return Err(rt.throw_str("TypeError: invalid performance measure options"));
        }
        let b = rt.get_prop(opts, "end")?;
        let a = rt.get_prop(opts, "start")?;
        let start = !matches!(a, JsVal::Undefined);
        let end = !matches!(b, JsVal::Undefined);
        let nonempty = start || end || has_duration || !matches!(detail, JsVal::Undefined);
        let end_mark = args.get(2).filter(|v| !matches!(v, JsVal::Undefined));
        if nonempty && (end_mark.is_some() || !start && !end)
            || has_duration && (start && end || duration < 0.)
        {
            return Err(rt.throw_str("TypeError: invalid performance measure options"));
        }
        let now = rt.now_ms();
        let mut to = time(rt, end_mark.unwrap_or(&b), now)?;
        let mut from = time(rt, &a, 0.)?;
        if has_duration {
            if start {
                to = from + duration
            } else {
                from = to - duration
            }
        }
        (from, to - from)
    } else {
        let now = rt.now_ms();
        let to = time(rt, args.get(2).unwrap_or(&JsVal::Undefined), now)?;
        let from = time(rt, opts, 0.)?;
        (from, to - from)
    };
    let value = if matches!(detail, JsVal::Undefined) {
        JsVal::Null
    } else {
        Snapshot::capture(rt, &detail, 1024 * 1024)?.restore(rt)
    };
    let e = entry(rt, kind, &name, start, duration);
    rt.set_prop_raw(e.id, "detail", value);
    Ok(e)
}

fn user(rt: &mut JsRuntime, args: &[JsVal], kind: &'static str) -> Result<JsVal, JsVal> {
    // A standalone PerformanceMark is not published to the timeline.
    let e = user_entry(rt, args, kind)?;
    let id = e.id;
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
fn tick_current(rt: &mut JsRuntime) -> bool {
    let mut ran = crate::profiler::tick(rt);
    if !std::mem::take(&mut rt.timeline.queued) {
        return ran;
    }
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
            rt.push_console_entry(ConsoleEntry {
                level: LogLevel::Error,
                text: format!("PerformanceObserver: {message}"),
            });
        }
        rt.drain_microtasks();
        ran = true;
    }
    ran
}
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let mut ran = tick_current(rt);
    if !rt.realms.has_children() {
        return ran;
    }
    for realm in rt.realms.active_realm_ids() {
        if realm != 0 && rt.realms.is_active(realm) {
            ran |= rt.with_realm(realm, tick_current);
        }
    }
    ran
}

const ENTRY_JSON: [&str; 4] = ["name", "entryType", "startTime", "duration"];
const RESOURCE_JSON: [&str; 19] = [
    "initiatorType",
    "deliveryType",
    "nextHopProtocol",
    "workerStart",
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
    "transferSize",
    "encodedBodySize",
    "decodedBodySize",
    "responseStatus",
];
const NAV_ENTRY_JSON: [&str; 10] = [
    "unloadEventStart",
    "unloadEventEnd",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
    "type",
    "redirectCount",
];
const TIMING_JSON: [&str; 21] = [
    "navigationStart",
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
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];
const LEGACY_NAV_JSON: [&str; 2] = ["type", "redirectCount"];

fn illegal(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: Illegal invocation")
}

fn performance_realm(rt: &JsRuntime, this: &JsVal) -> Option<u16> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.timeline_in_realm(realm)?.performance == Some(id)).then_some(realm)
}

fn timing_realm(rt: &JsRuntime, this: &JsVal) -> Option<(ObjId, u16)> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.timeline_in_realm(realm)?.timing == Some(id)).then_some((id, realm))
}

fn old_navigation_realm(rt: &JsRuntime, this: &JsVal) -> Option<(ObjId, u16)> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    let realm = rt.heap.get(id.0)?.realm;
    (rt.timeline_in_realm(realm)?.old_navigation == Some(id)).then_some((id, realm))
}

fn timing_getter<const I: usize>(
    rt: &mut JsRuntime,
    this: JsVal,
    _: &[JsVal],
) -> Result<JsVal, JsVal> {
    let Some((_, realm)) = timing_realm(rt, &this) else {
        return Err(illegal(rt));
    };
    let v = rt
        .timeline_in_realm(realm)
        .map_or(0, |tl| tl.timing_values[I]);
    Ok(JsVal::Number(v as f64))
}

fn entry_brand(rt: &JsRuntime, this: &JsVal) -> Option<(ObjId, &'static str)> {
    if let JsVal::Object(id) = *this
        && let ObjectKind::PerformanceEntry(kind) = rt.heap[id.0].kind
    {
        Some((id, kind))
    } else {
        None
    }
}

fn copy_own_fields(rt: &mut JsRuntime, source: ObjId, groups: &[&[&str]]) -> JsVal {
    let out = rt.alloc_plain_obj();
    for &keys in groups {
        for &key in keys {
            let val = rt.heap[source.0]
                .props
                .get(key)
                .map(|slot| slot.value.clone())
                .unwrap_or(JsVal::Undefined);
            rt.set_prop_raw(out, key, val);
        }
    }
    JsVal::Object(out)
}

fn getter_enum(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    name: &'static str,
    func: crate::value::NativeFn,
) {
    let getter = rt.alloc_native_fn(name, func);
    rt.heap[getter.0].constructible = false;
    rt.heap[proto.0].accessor(key, getter, true, true);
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

// High-resolution entries use document-relative milliseconds. Preserve
// absent milestones separately so the legacy API never adds timeOrigin
// to a nonexistent redirect, unencrypted TLS phase or masked timestamp.
fn phases(
    t: NetworkTiming, start: f64, end: f64, secure: bool, exposed: bool,
) -> [(&'static str, Option<f64>); 10] {
    let point = |delta: f64| (start + delta).min(end);
    let fetch = if exposed { point(t.fetch_start) } else { start };
    let dns_start = t.dns_start.map(point).unwrap_or(fetch);
    let dns_end = t.dns_end.map(point).unwrap_or(dns_start);
    let connect_start = t.connect_start.map(point).unwrap_or(dns_end);
    let connect_end = t.connect_end.map(point).unwrap_or(connect_start);
    let tls = t.secure_start.map(point)
        .or_else(|| (secure && t.connect_start.is_none()).then_some(fetch));
    let redirected = exposed && t.redirect_count > 0;
    [
        ("redirectStart", redirected.then_some(start)),
        ("redirectEnd", redirected.then_some(fetch)),
        ("fetchStart", Some(fetch)),
        ("domainLookupStart", exposed.then_some(dns_start)),
        ("domainLookupEnd", exposed.then_some(dns_end)),
        ("connectStart", exposed.then_some(connect_start)),
        ("secureConnectionStart", tls.filter(|_| exposed && secure)),
        ("connectEnd", exposed.then_some(connect_end)),
        ("requestStart", t.request_start.map(point).filter(|_| exposed)),
        ("responseStart", t.response_start.map(point).filter(|_| exposed)),
    ]
}

fn network_interval(now: f64, t: NetworkTiming, fallback: u64) -> (f64, f64) {
    let age = t.elapsed_since_completion_ms();
    let end = (now - age.unwrap_or(0.)).max(0.);
    let duration = if age.is_some() { t.response_end } else { fallback as f64 };
    ((end - duration).max(0.), end)
}

impl JsRuntime {
    pub fn navigation_clock(&mut self, start: Instant, response: Option<(u64, usize, Option<ferrum_net::HttpVersion>)>) {
        self.start_instant = start;
        self.timeline.origin = wall_ms() - self.now_ms();
        let (Some(_), Some(nav)) = (
            self.timeline.timing,
            self.timeline.navigation,
        ) else {
            return;
        };
        let origin = self.timeline.origin;
        let now = self.now_ms();
        self.timeline.set_timing("navigationStart", origin);
        self.timeline.set_timing("fetchStart", origin);
        self.timeline.set_timing("domLoading", origin + now);
        if let Some((duration, decoded, version)) = response {
            self.set_prop_raw(nav, "nextHopProtocol", JsVal::str(version.map(|v| v.alpn()).unwrap_or_default()));
            let response_end = (duration as f64).min(now);
            self.set_prop_raw(nav, "responseEnd", JsVal::Number(response_end));
            self.timeline.set_timing("responseEnd", origin + response_end);
            self.set_prop_raw(nav, "decodedBodySize", JsVal::Number(decoded as f64));
        }
    }
    pub fn navigation_network(&mut self, network: NetworkTiming, status: u16) {
        let (Some(nav), Some(_)) = (self.timeline.navigation, self.timeline.timing) else { return };
        if network.masked || !matches!(self.base_url.scheme.as_str(), "http" | "https") {
            return;
        }
        let origin = self.timeline.origin;
        let (start, end) = network_interval(self.now_ms(), network, 0);
        for (name, stamp) in phases(network, start, end, self.base_url.is_https(), true)
            .into_iter().chain([("responseEnd", Some(end))])
        {
            self.set_prop_raw(nav, name, JsVal::Number(stamp.unwrap_or(0.)));
            self.timeline.set_timing(name, stamp.map_or(0., |v| origin + v));
        }
        self.set_prop_raw(nav, "responseStatus", JsVal::Number(status as f64));
        let count = JsVal::Number(network.redirect_count as f64);
        self.set_prop_raw(nav, "redirectCount", count.clone());
        if let Some(old) = self.timeline.old_navigation {
            self.set_prop_raw(old, "redirectCount", count);
        }
    }
    pub fn navigation_sizes(&mut self, encoded: usize, transferred: usize, cached: bool) {
        if let Some(nav) = self.timeline.navigation {
            self.set_prop_raw(nav, "encodedBodySize", JsVal::Number(encoded as f64));
            self.set_prop_raw(nav, "transferSize", JsVal::Number(transferred as f64));
            self.set_prop_raw(nav, "deliveryType", JsVal::str(if cached { "cache" } else { "" }));
        }
    }
    pub fn navigation_event(&mut self, name: &'static str) {
        if let (Some(id), Some(_)) = (self.timeline.navigation, self.timeline.timing) {
            let now = self.now_ms();
            let origin = self.timeline.origin;
            self.set_prop_raw(id, name, JsVal::Number(now));
            self.timeline.set_timing(name, origin + now);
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
    /// Read built-in milestones without evaluating code in the page or
    /// calling a page-supplied getter. Zero is the API's pending sentinel.
    pub fn document_milestones(&self) -> [(&'static str, Option<f64>); 5] {
        let timing = |name: &str| {
            let nav = self.timeline.navigation?;
            let slot = self.heap[nav.0].props.get(name)?;
            match slot.value {
                JsVal::Number(n) if !slot.accessor && n.is_finite() && n > 0. => Some(n),
                _ => None,
            }
        };
        let painted = self.timeline.entries.iter()
            .find(|item| item.kind == "paint" && item.name.as_ref() == "first-paint")
            .map(|item| item.start);
        [
            ("responseStart", timing("responseStart")),
            ("responseEnd", timing("responseEnd")),
            ("firstPaint", painted),
            ("domContentLoadedEventEnd", timing("domContentLoadedEventEnd")),
            ("loadEventEnd", timing("loadEventEnd")),
        ]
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
        let (start, end) = network_interval(self.now_ms(), resp.timing, resp.duration_ms);
        let e = entry(self, "resource", initial, start, end - start);
        let access = if self.frames.opaque {
            None
        } else {
            resp.resource_timing_access(&self.base_url, &url)
        };
        // A cross-origin no-CORS fetch with TAO can reveal the network
        // phases. Response metadata stays hidden for opaque resources.
        let readable = access.is_some_and(|a| a.readable);
        let secure = access.is_some_and(|a| a.secure);
        self.set_prop_raw(e.id, "initiatorType", JsVal::str(initiator));
        self.set_prop_raw(e.id, "workerStart", JsVal::Number(0.));
        self.set_prop_raw(e.id, "responseEnd", JsVal::Number(end));
        for (key, stamp) in phases(resp.timing, start, end, secure, access.is_some()) {
            self.set_prop_raw(e.id, key, JsVal::Number(stamp.unwrap_or(0.)));
        }
        for (key, size) in [
            ("transferSize", resp.transfer_size()),
            ("encodedBodySize", resp.encoded_body_size),
        ] {
            self.set_prop_raw(e.id, key, JsVal::Number(if readable { size as f64 } else { 0. }));
        }
        self.set_prop_raw(
            e.id,
            "deliveryType",
            JsVal::str(if readable && resp.from_cache { "cache" } else { "" }),
        );
        self.set_prop_raw(
            e.id,
            "decodedBodySize",
            JsVal::Number(if readable {
                decoded as f64
            } else {
                0.
            }),
        );
        self.set_prop_raw(
            e.id,
            "responseStatus",
            JsVal::Number(if readable { resp.status as f64 } else { 0. }),
        );
        let protocol = access.and_then(|a| a.protocol).map(|v| v.alpn()).unwrap_or_default();
        self.set_prop_raw(e.id, "nextHopProtocol", JsVal::str(protocol));
        queue(self, e);
    }
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let illegal_ctor: crate::value::NativeFn =
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor"));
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
            rt.alloc_native_fn(name, |rt, _, args| {
                user_entry(rt, args, "mark").map(|entry| JsVal::Object(entry.id))
            })
        } else {
            rt.alloc_native_fn(name, illegal_ctor)
        };
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
        rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
        rt.set_global(name, JsVal::Object(ctor));
        rt.dom_interfaces.insert(name, proto);
    }
    rt.set_native_method(
        rt.dom_interfaces["PerformanceEntry"],
        "toJSON",
        |rt, this, _| {
            let Some((id, _)) = entry_brand(rt, &this) else {
                return Err(illegal(rt));
            };
            Ok(copy_own_fields(rt, id, &[&ENTRY_JSON]))
        },
    );
    rt.set_native_method(
        rt.dom_interfaces["PerformanceResourceTiming"],
        "toJSON",
        |rt, this, _| {
            let Some((id, kind)) = entry_brand(rt, &this) else {
                return Err(illegal(rt));
            };
            if !matches!(
                kind,
                "PerformanceResourceTiming" | "PerformanceNavigationTiming"
            ) {
                return Err(illegal(rt));
            }
            Ok(copy_own_fields(rt, id, &[&ENTRY_JSON, &RESOURCE_JSON]))
        },
    );
    rt.set_native_method(
        rt.dom_interfaces["PerformanceNavigationTiming"],
        "toJSON",
        |rt, this, _| {
            let Some((id, kind)) = entry_brand(rt, &this) else {
                return Err(illegal(rt));
            };
            if kind != "PerformanceNavigationTiming" {
                return Err(illegal(rt));
            }
            Ok(copy_own_fields(
                rt,
                id,
                &[&ENTRY_JSON, &RESOURCE_JSON, &NAV_ENTRY_JSON],
            ))
        },
    );
    rt.set_native_method(
        rt.dom_interfaces["PerformancePaintTiming"],
        "toJSON",
        |rt, this, _| {
            let Some((id, kind)) = entry_brand(rt, &this) else {
                return Err(illegal(rt));
            };
            if kind != "PerformancePaintTiming" {
                return Err(illegal(rt));
            }
            Ok(copy_own_fields(rt, id, &[&ENTRY_JSON]))
        },
    );
    getters(rt, rt.dom_interfaces["PerformanceObserverEntryList"]);
    for (name, parent, arity, one) in [
        ("PerformanceEntry", None, 0, ""),
        ("PerformanceResourceTiming", Some("PerformanceEntry"), 0, ""),
        (
            "PerformanceNavigationTiming",
            Some("PerformanceResourceTiming"),
            0,
            "",
        ),
        ("PerformancePaintTiming", Some("PerformanceEntry"), 0, ""),
        ("PerformanceMark", Some("PerformanceEntry"), 1, ""),
        ("PerformanceMeasure", Some("PerformanceEntry"), 0, ""),
        (
            "PerformanceObserverEntryList",
            None,
            0,
            "getEntriesByType getEntriesByName",
        ),
    ] {
        crate::web_apis::idl::finish(rt, name, parent, arity, one, "");
    }

    let (_, perf_proto) = crate::channels::interface(rt, "Performance", illegal_ctor, false);
    let perf = rt.alloc_obj(Some(perf_proto), ObjectKind::Ordinary);
    rt.timeline.performance = Some(perf);
    rt.set_global("performance", JsVal::Object(perf));
    getters(rt, perf_proto);
    getter_enum(rt, perf_proto, "timeOrigin", "get timeOrigin", |rt, this, _| {
        let Some(realm) = performance_realm(rt, &this) else {
            return Err(illegal(rt));
        };
        let origin = rt.timeline_in_realm(realm).map_or(0., |tl| tl.origin);
        Ok(JsVal::Number(origin))
    });
    rt.set_native_method(perf_proto, "now", |rt, _, _| Ok(JsVal::Number(rt.now_ms())));
    rt.set_native_method(perf_proto, "mark", |rt, _, args| user(rt, args, "mark"));
    rt.set_native_method(perf_proto, "measure", |rt, _, args| user(rt, args, "measure"));
    rt.set_native_method(perf_proto, "clearMarks", |rt, _, args| clear(rt, args, "mark"));
    rt.set_native_method(perf_proto, "clearMeasures", |rt, _, args| {
        clear(rt, args, "measure")
    });
    rt.set_native_method(perf_proto, "clearResourceTimings", |rt, _, _| {
        clear(rt, &[], "resource")
    });
    rt.set_native_method(perf_proto, "setResourceTimingBufferSize", |rt, _, args| {
        rt.timeline.resource_limit =
            args.first().map_or(0, JsVal::to_u32).min(LIMIT as u32) as usize;
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(perf_proto, "toJSON", |rt, this, _| {
        let Some(realm) = performance_realm(rt, &this) else {
            return Err(illegal(rt));
        };
        let (origin, timing, old_nav) = match rt.timeline_in_realm(realm) {
            Some(tl) => (tl.origin, tl.timing, tl.old_navigation),
            None => return Err(illegal(rt)),
        };
        let out = rt.alloc_plain_obj();
        rt.set_prop_raw(out, "timeOrigin", JsVal::Number(origin));
        if let Some(timing) = timing {
            rt.set_prop_raw(out, "timing", JsVal::Object(timing));
        }
        if let Some(nav) = old_nav {
            rt.set_prop_raw(out, "navigation", JsVal::Object(nav));
        }
        Ok(JsVal::Object(out))
    });

    if !rt.workers.dedicated() {
        let (_, timing_proto) =
            crate::channels::interface(rt, "PerformanceTiming", illegal_ctor, false);
        let timing_getters: [(&str, &'static str, crate::value::NativeFn); 21] = [
            ("navigationStart", "get navigationStart", timing_getter::<0>),
            ("unloadEventStart", "get unloadEventStart", timing_getter::<1>),
            ("unloadEventEnd", "get unloadEventEnd", timing_getter::<2>),
            ("redirectStart", "get redirectStart", timing_getter::<3>),
            ("redirectEnd", "get redirectEnd", timing_getter::<4>),
            ("fetchStart", "get fetchStart", timing_getter::<5>),
            ("domainLookupStart", "get domainLookupStart", timing_getter::<6>),
            ("domainLookupEnd", "get domainLookupEnd", timing_getter::<7>),
            ("connectStart", "get connectStart", timing_getter::<8>),
            ("secureConnectionStart", "get secureConnectionStart", timing_getter::<9>),
            ("connectEnd", "get connectEnd", timing_getter::<10>),
            ("requestStart", "get requestStart", timing_getter::<11>),
            ("responseStart", "get responseStart", timing_getter::<12>),
            ("responseEnd", "get responseEnd", timing_getter::<13>),
            ("domLoading", "get domLoading", timing_getter::<14>),
            ("domInteractive", "get domInteractive", timing_getter::<15>),
            (
                "domContentLoadedEventStart",
                "get domContentLoadedEventStart",
                timing_getter::<16>,
            ),
            (
                "domContentLoadedEventEnd",
                "get domContentLoadedEventEnd",
                timing_getter::<17>,
            ),
            ("domComplete", "get domComplete", timing_getter::<18>),
            ("loadEventStart", "get loadEventStart", timing_getter::<19>),
            ("loadEventEnd", "get loadEventEnd", timing_getter::<20>),
        ];
        for (prop, gname, func) in timing_getters {
            getter_enum(rt, timing_proto, prop, gname, func);
        }
        rt.set_native_method(timing_proto, "toJSON", |rt, this, _| {
            let Some((_, realm)) = timing_realm(rt, &this) else {
                return Err(illegal(rt));
            };
            let values = rt
                .timeline_in_realm(realm)
                .map_or([0; 21], |tl| tl.timing_values);
            let out = rt.alloc_plain_obj();
            for (i, &key) in TIMING_JSON.iter().enumerate() {
                rt.set_prop_raw(out, key, JsVal::Number(values[i] as f64));
            }
            Ok(JsVal::Object(out))
        });
        crate::web_apis::idl::finish(rt, "PerformanceTiming", None, 0, "", "");

        let (oldnav_ctor, oldnav_proto) =
            crate::channels::interface(rt, "PerformanceNavigation", illegal_ctor, false);
        for (key, value) in [
            ("TYPE_NAVIGATE", 0.),
            ("TYPE_RELOAD", 1.),
            ("TYPE_BACK_FORWARD", 2.),
            ("TYPE_RESERVED", 255.),
        ] {
            for target in [oldnav_ctor, oldnav_proto] {
                rt.set_prop_raw(target, key, JsVal::Number(value));
                if let Some(slot) = rt.heap[target.0].props.get_mut(key) {
                    slot.writable = false;
                    slot.enumerable = true;
                    slot.configurable = false;
                }
            }
        }
        rt.set_native_method(oldnav_proto, "toJSON", |rt, this, _| {
            let Some((id, _)) = old_navigation_realm(rt, &this) else {
                return Err(illegal(rt));
            };
            Ok(copy_own_fields(rt, id, &[&LEGACY_NAV_JSON]))
        });
        crate::web_apis::idl::finish(rt, "PerformanceNavigation", None, 0, "", "");

        let legacy = rt.alloc_obj(Some(timing_proto), ObjectKind::Ordinary);
        let nav_url = rt
            .realms
            .current_doc_url()
            .map(str::to_owned)
            .unwrap_or_else(|| rt.base_url.to_string());
        let nav = entry(rt, "navigation", &nav_url, 0., 0.);
        rt.timeline.timing = Some(legacy);
        rt.timeline.timing_values = [0; 21];
        rt.timeline.navigation = Some(nav.id);
        for key in NAV_TIMES {
            rt.set_prop_raw(nav.id, key, JsVal::Number(0.));
        }
        for key in [
            "workerStart",
            "redirectCount",
            "transferSize",
            "encodedBodySize",
            "decodedBodySize",
            "responseStatus",
        ] {
            rt.set_prop_raw(nav.id, key, JsVal::Number(0.));
        }
        rt.set_prop_raw(nav.id, "type", JsVal::str("navigate"));
        rt.set_prop_raw(nav.id, "initiatorType", JsVal::str("navigation"));
        rt.set_prop_raw(nav.id, "deliveryType", JsVal::str(""));
        rt.set_prop_raw(nav.id, "nextHopProtocol", JsVal::str(""));

        let oldnav = rt.alloc_obj(Some(oldnav_proto), ObjectKind::Ordinary);
        rt.set_prop_raw(oldnav, "type", JsVal::Number(0.));
        rt.set_prop_raw(oldnav, "redirectCount", JsVal::Number(0.));
        rt.timeline.old_navigation = Some(oldnav);

        getter_enum(rt, perf_proto, "timing", "get timing", |rt, this, _| {
            let Some(realm) = performance_realm(rt, &this) else {
                return Err(illegal(rt));
            };
            match rt.timeline_in_realm(realm).and_then(|tl| tl.timing) {
                Some(id) => Ok(JsVal::Object(id)),
                None => Err(illegal(rt)),
            }
        });
        getter_enum(
            rt,
            perf_proto,
            "navigation",
            "get navigation",
            |rt, this, _| {
                let Some(realm) = performance_realm(rt, &this) else {
                    return Err(illegal(rt));
                };
                match rt.timeline_in_realm(realm).and_then(|tl| tl.old_navigation) {
                    Some(id) => Ok(JsVal::Object(id)),
                    None => Err(illegal(rt)),
                }
            },
        );
        let mem = rt.alloc_plain_obj();
        rt.set_prop_raw(mem, "jsHeapSizeLimit", JsVal::Number(4395630592.0));
        rt.set_prop_raw(mem, "totalJSHeapSize", JsVal::Number(84000000.0));
        rt.set_prop_raw(mem, "usedJSHeapSize", JsVal::Number(77000000.0));
        rt.set_native_method(mem, "addEventListener", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(mem, "removeEventListener", |_, _, _| Ok(JsVal::Undefined));
        rt.set_native_method(mem, "dispatchEvent", |_, _, _| Ok(JsVal::Bool(true)));
        rt.set_prop_raw(perf, "memory", JsVal::Object(mem));
        queue(rt, nav);
    }
    crate::web_apis::idl::finish(
        rt,
        "Performance",
        None,
        0,
        "mark measure getEntriesByType getEntriesByName setResourceTimingBufferSize",
        "",
    );
    rt.navigation_clock(rt.start_instant, None);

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
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("PerformanceObserver"));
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
    crate::web_apis::idl::finish(rt, "PerformanceObserver", None, 1, "observe", "");
}
