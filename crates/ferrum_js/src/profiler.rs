//! Cooperative JS Self-Profiling. Sampling happens only at interpreter safe
//! points. No JS allocation, property lookup via getters or event dispatch is
//! allowed there. The regular performance task delivers buffer notifications.
use crate::ast::ScriptOrigin;
use crate::value::{JsFunction, ObjectKind, PromiseState};
use crate::web_apis::throw_dom_exception;
use crate::{JsRuntime, JsVal, ObjId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::{Rc, Weak};
use std::sync::Arc;

type ResultValue = Result<JsVal, JsVal>;
const MAX_SESSIONS: usize = 16;
const MAX_SAMPLES: usize = 16_384;
const MAX_STACKS: usize = 8192;
const MAX_FRAMES: usize = 4096;
const MAX_RESOURCES: usize = 256;

#[derive(Default)]
pub(crate) struct Registry {
    pub allowed: bool,
    // Sampling alone must not keep an abandoned Profiler alive.
    active: Vec<Weak<Session>>,
    pub events: Vec<ObjId>,
}
impl Registry {
    pub fn busy(&self) -> bool {
        !self.active.is_empty() || !self.events.is_empty()
    }
}

pub(crate) struct Source {
    realm: u16,
    line: u32,
    column: u32,
    url: Arc<str>,
}

impl JsRuntime {
    pub fn set_js_profiling_allowed(&mut self, allowed: bool) {
        self.timeline.profilers.allowed = allowed;
    }

    pub(crate) fn bind_profile_source(&self, origin: &ScriptOrigin, line: u32, column: u32) {
        if !self.timeline.profilers.allowed {
            return;
        }
        let Some(url) = origin.url.get().filter(|s| s.len() <= 16_384) else {
            return;
        };
        // Keep the spelling of an absolute script URL (including explicit
        // default ports) only when it still identifies the final resource.
        // This never authorizes a source or changes the network URL.
        let authored = self
            .current_script
            .and_then(|id| self.doc.as_element(id)?.get_attr("src"))
            .map(str::trim)
            .filter(|s| s.len() <= 16_384 && *s != url.as_ref())
            .filter(|s| {
                ferrum_net::Url::parse_web(s, None)
                    .is_ok_and(|u| !u.includes_credentials() && u.to_string() == url.as_ref())
            });
        let _ = origin.profile.set(Source {
            realm: self.realms.current,
            line,
            column,
            url: authored.map_or_else(|| url.clone(), Arc::from),
        });
    }
}

pub struct Session {
    target: ObjId,
    interval: f64,
    next: Cell<f64>,
    capacity: usize,
    trace: RefCell<Option<Trace>>,
}

#[derive(PartialEq, Eq, Hash)]
struct Frame {
    name: String,
    resource: usize,
    line: u32,
    column: u32,
}

#[derive(Default)]
struct Trace {
    resources: HashMap<Arc<str>, usize>,
    frames: HashMap<Frame, usize>,
    stacks: HashMap<(Option<usize>, usize), usize>,
    samples: Vec<(f64, Option<usize>, bool)>,
}

fn intern<T: Eq + Hash>(table: &mut HashMap<T, usize>, item: T, limit: usize) -> Option<usize> {
    let id = table.len();
    if id >= limit {
        return table.get(&item).copied();
    }
    Some(*table.entry(item).or_insert(id))
}

impl Trace {
    fn capture(&mut self, rt: &JsRuntime, now: f64) -> Option<()> {
        let mut parent = None;
        for call in &rt.active_calls {
            let origin = match &call.origin {
                Some(origin) => origin.as_ref(),
                None => {
                    let Some(id) = call.fn_obj else { continue };
                    let ObjectKind::Function(JsFunction::User { ast, .. }) =
                        &rt.heap[id.0].kind
                    else {
                        continue;
                    };
                    let Some(source) = &ast.source else { continue };
                    &source.origin
                }
            };
            let mut root = origin;
            while let Some(outer) = &root.url_parent {
                root = outer;
            }
            let Some(source) = root.profile.get() else {
                continue;
            };
            if source.realm != rt.realms.current {
                continue;
            }
            let (name, pos) = if let Some(id) = call.fn_obj {
                let object = &rt.heap[id.0];
                let ObjectKind::Function(JsFunction::User { ast, .. }) = &object.kind else {
                    continue;
                };
                if object.realm != source.realm {
                    continue;
                }
                let Some(source) = &ast.source else { continue };
                // The own data property holds inferred names, computed keys
                // and get/set prefixes. Never invoke an accessor while sampling.
                let mut name = ast.name.as_deref().unwrap_or("");
                if (ast.is_method || ast.name.is_none())
                    && let Some(slot) = object.props.get("name")
                    && !slot.accessor
                    && let JsVal::Str(s) = &slot.value
                {
                    name = s;
                }
                (name, source.params_start)
            } else {
                ("", 0)
            };
            let (line, column) = origin.line_col(pos);
            let resource = intern(&mut self.resources, source.url.clone(), MAX_RESOURCES)?;
            let frame = Frame {
                name: name.chars().take(1024).collect(),
                resource,
                line: line.saturating_add(source.line - 1),
                column: if line == 1 {
                    column.saturating_add(source.column - 1)
                } else {
                    column
                },
            };
            let frame = intern(&mut self.frames, frame, MAX_FRAMES)?;
            parent = Some(intern(&mut self.stacks, (parent, frame), MAX_STACKS)?);
        }
        let isolated = rt.workers.isolated;
        let scale = if isolated { 200. } else { 10. };
        let timestamp = (now * scale).floor() / scale;
        self.samples
            .push((timestamp, parent, isolated && parent.is_some()));
        Some(())
    }

    fn into_js(self, rt: &mut JsRuntime) -> JsVal {
        fn ordered<T>(map: HashMap<T, usize>) -> impl Iterator<Item = T> {
            let mut pairs: Vec<_> = map.into_iter().collect();
            pairs.sort_unstable_by_key(|(_, id)| *id);
            pairs.into_iter().map(|(value, _)| value)
        }
        let result = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
        let resources = ordered(self.resources)
            .map(|url| JsVal::str(&url))
            .collect();
        let frames = ordered(self.frames)
            .map(|frame| {
                let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
                rt.set_prop_raw(obj, "name", JsVal::str(&frame.name));
                rt.set_prop_raw(obj, "resourceId", JsVal::Number(frame.resource as f64));
                rt.set_prop_raw(obj, "line", JsVal::Number(frame.line as f64));
                rt.set_prop_raw(obj, "column", JsVal::Number(frame.column as f64));
                JsVal::Object(obj)
            })
            .collect();
        let stacks = ordered(self.stacks)
            .map(|(parent, frame)| {
                let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
                if let Some(parent) = parent {
                    rt.set_prop_raw(obj, "parentId", JsVal::Number(parent as f64));
                }
                rt.set_prop_raw(obj, "frameId", JsVal::Number(frame as f64));
                JsVal::Object(obj)
            })
            .collect();
        let samples = self
            .samples
            .into_iter()
            .map(|(time, stack, marker)| {
                let obj = rt.alloc_obj(Some(rt.object_proto), ObjectKind::Ordinary);
                rt.set_prop_raw(obj, "timestamp", JsVal::Number(time));
                if let Some(id) = stack {
                    rt.set_prop_raw(obj, "stackId", JsVal::Number(id as f64));
                }
                if marker {
                    rt.set_prop_raw(obj, "marker", JsVal::str("script"));
                }
                JsVal::Object(obj)
            })
            .collect();
        for (name, items) in [
            ("resources", resources),
            ("frames", frames),
            ("stacks", stacks),
            ("samples", samples),
        ] {
            let array = rt.alloc_array(items);
            rt.set_prop_raw(result, name, JsVal::Object(array));
        }
        JsVal::Object(result)
    }
}

#[inline]
pub(crate) fn sample(rt: &mut JsRuntime) {
    if !rt.timeline.profilers.active.is_empty() {
        sample_active(rt);
    }
}

#[inline(never)]
fn sample_active(rt: &mut JsRuntime) {
    let now = rt.now_ms();
    let mut active = std::mem::take(&mut rt.timeline.profilers.active);
    active.retain(|weak| {
        let Some(session) = weak.upgrade() else {
            return false;
        };
        if now < session.next.get() {
            return true;
        }
        let mut slot = session.trace.borrow_mut();
        let Some(trace) = slot.as_mut() else {
            return false;
        };
        if trace.samples.len() >= session.capacity || trace.capture(rt, now).is_none() {
            // Suspend sampling, but leave the buffered trace available to stop().
            rt.timeline.profilers.events.push(session.target);
            return false;
        }
        session.next.set(now + session.interval);
        true
    });
    rt.timeline.profilers.active = active;
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    sample(rt);
    let mut ran = false;
    let count = rt.timeline.profilers.events.len();
    for _ in 0..count {
        let Some(id) = rt.timeline.profilers.events.pop() else {
            break;
        };
        let event = crate::events::create(rt, "samplebufferfull", true);
        rt.begin_task();
        crate::events::dispatch(rt, id, event);
        rt.drain_microtasks();
        ran = true;
    }
    ran
}

fn construct(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultValue {
    let (JsVal::Object(target), Some(options @ JsVal::Object(_))) = (&this, args.first()) else {
        return Err(rt.throw_str("TypeError: ProfilerInitOptions required"));
    };
    let limit = rt.get_prop(options, "maxBufferSize")?;
    if matches!(limit, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: maxBufferSize required"));
    }
    let limit = rt.number_checked(&limit)?.trunc().rem_euclid(4294967296.) as u32;
    let interval = rt.get_prop(options, "sampleInterval")?;
    let interval = rt.number_checked(&interval)?;
    if !interval.is_finite() {
        return Err(rt.throw_str("TypeError: finite sampleInterval required"));
    }
    if interval < 0. {
        return Err(rt.throw_str("RangeError: negative sampleInterval"));
    }
    let interval = interval.max(1.);
    let now = rt.now_ms();
    let registry = &mut rt.timeline.profilers;
    if !registry.allowed {
        return Err(throw_dom_exception(rt, 0, "NotAllowedError"));
    }
    registry.active.retain(|s| s.strong_count() != 0);
    if registry.active.len() + registry.events.len() >= MAX_SESSIONS {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let session = Rc::new(Session {
        target: *target,
        interval,
        next: Cell::new(now + interval),
        capacity: (limit as usize).min(MAX_SAMPLES),
        trace: RefCell::new(Some(Trace::default())),
    });
    registry.active.push(Rc::downgrade(&session));
    rt.heap[target.0].kind = ObjectKind::Profiler(session);
    Ok(this)
}

fn receiver(rt: &mut JsRuntime, this: JsVal) -> Result<Rc<Session>, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::Profiler(session) = &rt.heap[id.0].kind
    {
        return Ok(session.clone());
    }
    Err(rt.throw_str("TypeError: expected Profiler"))
}

fn stop(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultValue {
    let state = match receiver(rt, this) {
        Err(e) => PromiseState::Rejected(e),
        Ok(session) => match session.trace.take() {
            Some(trace) => {
                rt.timeline
                    .profilers
                    .active
                    .retain(|weak| weak.as_ptr() != Rc::as_ptr(&session));
                PromiseState::Fulfilled(trace.into_js(rt))
            }
            None => PromiseState::Rejected(throw_dom_exception(rt, 11, "InvalidStateError")),
        },
    };
    Ok(JsVal::Object(rt.create_promise(state)))
}

pub(crate) fn install(rt: &mut JsRuntime, parent: ObjId) {
    let proto = rt.alloc_obj(Some(parent), ObjectKind::Ordinary);
    let ctor = rt.alloc_native_fn("Profiler", construct);
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("Profiler"));
    rt.native_getter(
        proto,
        "sampleInterval",
        "get sampleInterval",
        |rt, this, _| Ok(JsVal::Number(receiver(rt, this)?.interval)),
    );
    rt.native_getter(proto, "stopped", "get stopped", |rt, this, _| {
        Ok(JsVal::Bool(receiver(rt, this)?.trace.borrow().is_none()))
    });
    rt.set_native_method(proto, "stop", stop);
    rt.set_global("Profiler", JsVal::Object(ctor));
    rt.dom_interfaces.insert("Profiler", proto);
    crate::web_apis::idl::finish(rt, "Profiler", Some("EventTarget"), 1, "", "");
}
