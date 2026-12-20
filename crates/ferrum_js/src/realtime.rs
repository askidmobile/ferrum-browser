//! WebSocket and EventSource bindings. Network threads exchange owned data
//! only. Construction queues connection setup for the next event-loop turn.
use crate::{
    JsRuntime, JsVal, ObjId, blob, channels, events, value::ObjectKind,
    web_apis::throw_dom_exception,
};
use ferrum_net::{
    Url, is_valid_header_name,
    realtime::{Connection, Event, Kind, Request},
};
use std::collections::HashMap;
type Value = Result<JsVal, JsVal>;

const MAX_CONNECTIONS: usize = 24;
struct Endpoint {
    socket: bool,
    origin: String,
    state: u8,
    pending: Option<Request>,
    connection: Option<Connection>,
    discarded: usize,
    buffer_type: String,
}
impl Endpoint {
    fn live(&self) -> bool {
        self.state < if self.socket { 3 } else { 2 }
    }
    fn buffered(&self) -> usize {
        self.discarded
            .saturating_add(self.connection.as_ref().map_or(0, Connection::buffered))
    }
}

#[derive(Default)]
pub(crate) struct State(HashMap<ObjId, Endpoint>, usize);
impl State {
    pub fn busy(&self) -> bool {
        self.0.values().any(Endpoint::live)
    }
    pub fn trace(&self, rt: &JsRuntime, mut mark: impl FnMut(ObjId)) {
        for (&id, endpoint) in &self.0 {
            if endpoint.live() && (endpoint.buffered() > 0 || rt.events.observes_any(id)) {
                mark(id);
            }
        }
    }
    pub fn sweep(&mut self, marked: &[bool]) {
        self.0.retain(|id, _| marked[id.0]);
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &[crate::value::JsObject]) {
        if realm == 0 {
            return;
        }
        for (&id, ep) in &mut self.0 {
            if heap.get(id.0).is_some_and(|o| o.realm == realm) {
                ep.state = if ep.socket { 3 } else { 2 };
                ep.pending = None;
                ep.connection = None;
            }
        }
    }
    pub fn set(&mut self, o: ObjId, key: &str, val: &JsVal) -> bool {
        if !matches!(
            key,
            "readyState"
                | "url"
                | "withCredentials"
                | "protocol"
                | "extensions"
                | "bufferedAmount"
                | "binaryType"
        ) {
            return false;
        }
        let Some(ep) = self.0.get_mut(&o) else {
            return false;
        };
        match key {
            "readyState" | "url" => true,
            "withCredentials" => !ep.socket,
            "protocol" | "extensions" | "bufferedAmount" => ep.socket,
            "binaryType" if ep.socket => {
                if let JsVal::Str(v) = val
                    && matches!(v.as_ref(), "blob" | "arraybuffer")
                {
                    ep.buffer_type = v.to_string();
                    false
                } else {
                    true
                }
            }
            _ => false,
        }
    }
}

fn syntax(rt: &mut JsRuntime) -> JsVal {
    throw_dom_exception(rt, 12, "SyntaxError")
}

fn url(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Url, JsVal> {
    let Some(v) = args.first() else {
        return Err(rt.throw_str("TypeError: URL required"));
    };
    let raw = rt.val_to_string(v);
    rt.document_base_url.join(&raw).map_err(|_| syntax(rt))
}

fn websocket(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let mut url = url(rt, args)?;
    if url.fragment.is_some() {
        return Err(syntax(rt));
    }
    url.scheme = match url.scheme.as_str() {
        "ws" | "http" => "ws",
        "wss" | "https" => "wss",
        _ => return Err(syntax(rt)),
    }
    .into();
    let protocols: Vec<String> = match args.get(1) {
        Some(JsVal::Undefined) | None => Vec::new(),
        Some(v @ JsVal::Object(_)) => rt
            .iterable_to_vec(v)?
            .iter()
            .map(|x| rt.val_to_string(x))
            .collect(),
        Some(v) => vec![rt.val_to_string(v)],
    };
    if protocols.len() > 128
        || protocols
            .iter()
            .enumerate()
            .any(|(i, p)| p.len() > 1024 || !is_valid_header_name(p) || protocols[..i].contains(p))
    {
        return Err(syntax(rt));
    }
    init(rt, url, Kind::WebSocket(protocols))
}

fn event_source(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let url = url(rt, args)?;
    let with_credentials = if let Some(v @ JsVal::Object(_)) = args.get(1) {
        rt.get_prop(v, "withCredentials")?.to_bool()
    } else {
        false
    };
    init(rt, url, Kind::EventSource { with_credentials })
}

fn init(rt: &mut JsRuntime, url: Url, kind: Kind) -> Value {
    if rt.frames.opaque {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    if rt.realtime.0.values().filter(|ep| ep.live()).count() >= MAX_CONNECTIONS {
        return Err(throw_dom_exception(rt, 22, "QuotaExceededError"));
    }
    let socket = matches!(kind, Kind::WebSocket(_));
    let proto = rt.dom_interfaces[if socket { "WebSocket" } else { "EventSource" }];
    let o = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.heap[o.0].invalidate_shape();
    rt.set_prop_raw(o, "url", JsVal::str(url.to_string()));
    rt.set_prop_raw(o, "readyState", JsVal::Number(0.));
    if let Kind::EventSource { with_credentials } = kind {
        rt.set_prop_raw(o, "withCredentials", JsVal::Bool(with_credentials));
    } else {
        rt.set_prop_raw(o, "bufferedAmount", JsVal::Number(0.));
        rt.set_prop_raw(o, "protocol", JsVal::str(""));
        rt.set_prop_raw(o, "extensions", JsVal::str(""));
        rt.set_prop_raw(o, "binaryType", JsVal::str("blob"));
    }
    let origin = url.origin();
    let req = Request {
        url,
        origin: rt.base_url.clone(),
        csp: rt.csp.clone(),
        kind,
    };
    rt.realtime.0.insert(
        o,
        Endpoint {
            socket,
            origin,
            state: 0,
            pending: Some(req),
            connection: None,
            discarded: 0,
            buffer_type: "blob".into(),
        },
    );
    Ok(JsVal::Object(o))
}

fn owner(rt: &mut JsRuntime, this: JsVal, socket: bool) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.realtime.0.get(&id).is_some_and(|ep| ep.socket == socket)
    {
        Ok(id)
    } else {
        Err(rt.throw_str("TypeError: Illegal invocation"))
    }
}
fn ready(rt: &mut JsRuntime, id: ObjId, state: u8) {
    if let Some(ep) = rt.realtime.0.get_mut(&id) {
        ep.state = state;
        if !ep.live() {
            ep.discarded = ep.buffered();
            ep.connection = None;
            ep.pending = None;
        }
    }
    rt.set_prop_raw(id, "readyState", JsVal::Number(state as f64));
}
fn update_buffered(rt: &mut JsRuntime, id: ObjId) {
    if let Some(ep) = rt.realtime.0.get(&id)
        && ep.socket
    {
        let n = ep.buffered() as f64;
        rt.set_prop_raw(id, "bufferedAmount", JsVal::Number(n));
    }
}
fn send(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    let id = owner(rt, this, true)?;
    let Some(val) = args.first() else {
        return Err(rt.throw_str("TypeError: send requires data"));
    };
    if rt.realtime.0[&id].state == 0 {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    let (binary, bytes) = if let Some(b) = blob::read(rt, val) {
        (true, b.bytes().to_vec())
    } else if let Some(b) = rt.extract_buffer_source(val) {
        (true, b)
    } else {
        (false, rt.val_to_string(val).into_bytes())
    };
    let size = bytes.len();
    let ep = rt.realtime.0.get_mut(&id).unwrap();
    let old = ep.buffered();
    if ep.state != 1 {
        ep.discarded = ep.discarded.saturating_add(size);
    } else if !ep
        .connection
        .as_ref()
        .is_some_and(|conn| conn.send(binary, bytes))
    {
        ep.connection = None;
        ep.discarded = old.saturating_add(size);
        ready(rt, id, 2);
    }
    // "bufferedAmount" includes everything queued in this JS turn.
    rt.set_prop_raw(
        id,
        "bufferedAmount",
        JsVal::Number(old.saturating_add(size) as f64),
    );
    Ok(JsVal::Undefined)
}
fn close(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    let id = owner(rt, this, true)?;
    let code = args
        .first()
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(|v| v.to_u32() as u16);
    if code.is_some_and(|n| n != 1000 && !(3000..=4999).contains(&n)) {
        return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
    }
    let reason = args
        .get(1)
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(|v| rt.val_to_string(v))
        .unwrap_or_default();
    if reason.len() > 123 {
        return Err(syntax(rt));
    }
    let ep = rt.realtime.0.get_mut(&id).unwrap();
    match ep.state {
        0 => {
            ep.pending = None;
            ep.connection = None;
        }
        1 => {
            if let Some(conn) = &ep.connection {
                conn.close(code, reason);
            }
        }
        _ => return Ok(JsVal::Undefined),
    }
    ready(rt, id, 2);
    Ok(JsVal::Undefined)
}

fn fire(rt: &mut JsRuntime, id: ObjId, ev: ObjId) {
    events::dispatch(rt, id, ev);
    rt.drain_microtasks();
}
fn event(rt: &mut JsRuntime, id: ObjId, ty: &str) {
    let ev = events::create(rt, ty, true);
    fire(rt, id, ev);
}
fn on_close(rt: &mut JsRuntime, id: ObjId, code: u16, reason: &str, clean: bool) {
    let ev = events::create_as(rt, "CloseEvent", "close", true);
    rt.set_prop_raw(ev, "code", JsVal::Number(code as f64));
    rt.set_prop_raw(ev, "reason", JsVal::str(reason));
    rt.set_prop_raw(ev, "wasClean", JsVal::Bool(clean));
    fire(rt, id, ev);
}
fn dispatch(rt: &mut JsRuntime, id: ObjId, item: Event) {
    let ep = &rt.realtime.0[&id];
    let socket = ep.socket;
    match item {
        Event::Open { protocol } if ep.state == 0 => {
            ready(rt, id, 1);
            if socket {
                rt.set_prop_raw(id, "protocol", JsVal::str(protocol));
            }
            event(rt, id, "open");
        }
        Event::Message {
            event,
            data,
            id: seq,
            origin,
        } if ep.state == 1 => {
            let ev = events::create_as(rt, "MessageEvent", &event, true);
            rt.set_prop_raw(ev, "data", JsVal::str(data));
            rt.set_prop_raw(ev, "origin", JsVal::str(origin));
            rt.set_prop_raw(ev, "lastEventId", JsVal::str(seq));
            rt.set_prop_raw(ev, "source", JsVal::Null);
            let ports = rt.alloc_frozen_array(Vec::new());
            rt.set_prop_raw(ev, "ports", JsVal::Object(ports));
            fire(rt, id, ev);
        }
        Event::Binary(bytes) if ep.state == 1 => {
            let origin = ep.origin.clone();
            let data = if ep.buffer_type == "arraybuffer" {
                blob::buffer(rt, bytes)
            } else {
                blob::Blob::new(bytes, "").into_value(rt)
            };
            channels::deliver(rt, id, data, &origin);
        }
        Event::Retrying if !socket => {
            ready(rt, id, 0);
            event(rt, id, "error");
        }
        Event::Closed { code, reason } => {
            ready(rt, id, 3);
            on_close(rt, id, code, &reason, true);
        }
        Event::Failed => {
            ready(rt, id, if socket { 3 } else { 2 });
            event(rt, id, "error");
            if socket {
                on_close(rt, id, 1006, "", false);
            }
        }
        _ => {}
    }
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let start = rt.now_ms();
    tick_inner(rt, start + 12.0, 64, false)
}

/// Bounded realtime drain used during active scroll frames so WebSocket and
/// EventSource connection establishment and live message delivery make steady
/// interleaved round-robin progress without stalling wheel input.
pub(crate) fn tick_budgeted(rt: &mut JsRuntime, deadline: f64, max_events: usize) -> bool {
    tick_inner(rt, deadline, max_events.max(1), true)
}

fn tick_inner(rt: &mut JsRuntime, deadline: f64, max_events: usize, interleaved: bool) -> bool {
    let mut ids = rt
        .realtime
        .0
        .iter()
        .filter(|(_, ep)| ep.live())
        .map(|(&id, _)| id)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return false;
    }
    ids.sort_unstable_by_key(|id| id.0);
    let mut ran = false;
    // Start pending connections and discard inactive child realms for all live
    // endpoints first so a noisy socket can never block a peer from connecting.
    for &id in &ids {
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        if realm != 0 && !rt.realms.is_active(realm) {
            if let Some(ep) = rt.realtime.0.get_mut(&id) {
                ep.state = if ep.socket { 3 } else { 2 };
                ep.pending = None;
                ep.connection = None;
            }
            continue;
        }
        if let Some(ep) = rt.realtime.0.get_mut(&id)
            && let Some(request) = ep.pending.take()
        {
            ep.connection = Connection::start(rt.http_client.clone(), request).ok();
            ran = true;
        }
        update_buffered(rt, id);
    }
    if interleaved {
        let len = ids.len();
        let mut cursor = rt.realtime.1 % len;
        let mut events_dispatched = 0usize;
        let mut idle_streak = 0usize;
        while events_dispatched < max_events && idle_streak < len {
            if rt.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (events_dispatched > 0
                    && (crate::interrupt::yield_requested() || rt.now_ms() >= deadline))
            {
                break;
            }
            let id = ids[cursor];
            cursor = (cursor + 1) % len;
            let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
            if realm != 0 && !rt.realms.is_active(realm) {
                idle_streak += 1;
                continue;
            }
            let item = {
                let Some(ep) = rt.realtime.0.get(&id) else {
                    idle_streak += 1;
                    continue;
                };
                if !ep.live() {
                    idle_streak += 1;
                    continue;
                }
                if let Some(conn) = &ep.connection {
                    let Some(item) = conn.poll() else {
                        idle_streak += 1;
                        continue;
                    };
                    item
                } else {
                    Event::Failed
                }
            };
            idle_streak = 0;
            rt.step_budget = rt.task_budget();
            rt.with_realm(realm, |rt| dispatch(rt, id, item));
            ran = true;
            events_dispatched += 1;
        }
        rt.realtime.1 = cursor;
        return ran;
    }
    for id in ids {
        let realm = rt.heap.get(id.0).map_or(0, |o| o.realm);
        for _ in 0..max_events {
            if rt.agent_checkpoint_pending() || crate::interrupt::requested() {
                return ran;
            }
            if realm != 0 && !rt.realms.is_active(realm) {
                break;
            }
            let Some(ep) = rt.realtime.0.get(&id) else {
                break;
            };
            if !ep.live() {
                break;
            }
            let item = if let Some(conn) = &ep.connection {
                let Some(item) = conn.poll() else {
                    break;
                };
                item
            } else {
                Event::Failed
            };
            rt.step_budget = rt.task_budget();
            rt.with_realm(realm, |rt| dispatch(rt, id, item));
            ran = true;
            if rt.now_ms() >= deadline {
                return true;
            }
        }
    }
    ran
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (ws, p) = channels::interface(rt, "WebSocket", websocket, true);
    let (sse, q) = channels::interface(rt, "EventSource", event_source, true);
    for (obj, ws) in [(ws, true), (p, true), (sse, false), (q, false)] {
        for (key, n) in [
            ("CONNECTING", 0.),
            ("OPEN", 1.),
            ("CLOSED", if ws { 3. } else { 2. }),
        ] {
            rt.set_prop_raw(obj, key, JsVal::Number(n));
        }
        if ws {
            rt.set_prop_raw(obj, "CLOSING", JsVal::Number(2.));
        }
    }
    for proto in [p, q] {
        for key in ["onopen", "onmessage", "onerror"] {
            rt.set_hidden(proto, key, JsVal::Null);
        }
    }
    rt.set_hidden(p, "onclose", JsVal::Null);
    rt.set_native_method(p, "send", send);
    rt.set_native_method(p, "close", close);
    rt.set_native_method(q, "close", |rt, t, _| {
        let id = owner(rt, t, false)?;
        ready(rt, id, 2);
        Ok(JsVal::Undefined)
    });
}
