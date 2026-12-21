//! Gamepad state is driven by the browser. No device APIs are called in the renderer.
use super::{idl, native_getter_enum, navigator_realm, throw_dom_exception};
use crate::{
    events,
    value::{JsVal, ObjId, ObjectKind},
    vm::JsRuntime,
};
use ferrum_platform::{
    gamepad::{Reply, Request, SLOTS, Sample, Samples},
    ipc::Service,
};
use std::collections::HashMap;

const ACTIVE_INTERVAL_MS: f64 = 16.;
const LISTENER_INTERVAL_MS: f64 = 160.;
const INTEREST_MS: f64 = 250.;

struct Pad {
    index: usize,
    sample: Option<Sample>,
    timestamp: f64,
    axes: ObjId,
    buttons: ObjId,
    keys: [ObjId; 16],
}

#[derive(Default)]
pub(crate) struct State {
    document: Option<u64>,
    allowed: bool,
    last_query: Option<f64>,
    last_poll: Option<f64>,
    // Index of the first unpublished slot and the original broker snapshot.
    // Store no JS references until the transition is actually delivered.
    pending: Option<(usize, Samples)>,
    slots: [Option<ObjId>; SLOTS],
    length: usize,
    pads: HashMap<ObjId, Pad>,
    buttons: HashMap<ObjId, f64>,
}

impl State {
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.slots.iter().flatten().copied()
    }
    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.pads.keys().copied()
    }
    pub(crate) fn edges(&self, id: ObjId) -> impl Iterator<Item = ObjId> {
        self.pads
            .get(&id)
            .map(|p| [p.axes, p.buttons])
            .into_iter()
            .flatten()
    }
    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        self.pads.retain(|id, _| marked[id.0]);
        self.buttons.retain(|id, _| marked[id.0]);
    }
    pub(crate) fn is_pad(&self, id: ObjId) -> bool {
        self.pads.contains_key(&id)
    }
    pub(crate) fn owns(&self, id: ObjId) -> bool {
        self.is_pad(id) || self.buttons.contains_key(&id)
    }
}

fn illegal(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}

fn current_document(rt: &mut JsRuntime) -> bool {
    if rt.gamepads.document != rt.http_client.renderer.as_ref().map(|host| host.document) {
        suspend(rt);
        rt.gamepads.document = None;
        rt.gamepads.allowed = false;
    }
    rt.gamepads.document.is_some()
}

fn get_pads(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if navigator_realm(rt, &this) != Some(0) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let list = if !current_document(rt) || !rt.page_focused || !rt.page_visible {
        Vec::new()
    } else if !rt.gamepads.allowed {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    } else {
        // Publish updates at task boundaries, never synchronously re-enter JS
        // from the getter or perform one IPC round trip per JS call.
        rt.gamepads.last_query = Some(rt.now_ms());
        rt.gamepads.slots[..rt.gamepads.length]
            .iter()
            .map(|id| id.map_or(JsVal::Null, JsVal::Object))
            .collect()
    };
    Ok(JsVal::Object(rt.alloc_array(list)))
}

impl JsRuntime {
    /// The embedder calls this only for a top-level page, before its scripts.
    /// The browser verifies the response and policy independently of this flag.
    pub fn connect_gamepads(&mut self, policy_allows: bool) {
        if !self.base_url.is_https()
            || self.realms.current != 0
            || self.workers.dedicated()
            || self.gamepads.document.is_some()
            || self.popup_sandbox.is_some()
        {
            return;
        }
        let Some(host) = self.http_client.renderer.as_ref() else {
            return;
        };
        let response = host
            .peer
            .request(Service::Gamepad, &Request::Probe(host.document));
        let allowed = match response {
            Ok(Reply::Ready) => policy_allows,
            Ok(Reply::Denied) => false,
            _ => return,
        };
        self.gamepads.document = Some(host.document);
        self.gamepads.allowed = allowed;
        let nav = self.dom_interfaces["Navigator"];
        self.set_native_method(nav, "getGamepads", get_pads);
        self.heap[nav.0].props.get_mut("getGamepads").unwrap().enumerable = true;
        let (_, pad) = crate::channels::interface(self, "Gamepad", illegal, false);
        let (_, button) = crate::channels::interface(self, "GamepadButton", illegal, false);
        macro_rules! getter {
            ($proto:ident, $table:ident, $key:literal, $data:ident => $value:expr) => {
                native_getter_enum(self, $proto, $key, concat!("get ", $key), |rt, recv, _| {
                    if let JsVal::Object(id) = recv
                        && let Some($data) = rt.gamepads.$table.get(&id)
                    {
                        // Some games cache the event's object and only read
                        // its live buttons/axes on subsequent frames.
                        if rt.gamepads.length > 0 && rt.page_focused {
                            rt.gamepads.last_query = Some(rt.now_ms());
                        }
                        return Ok($value);
                    }
                    Err(rt.throw_str("TypeError: Illegal invocation"))
                });
            };
        }
        getter!(pad, pads, "id", _p => JsVal::str("Standard Gamepad"));
        getter!(pad, pads, "index", p => JsVal::Number(p.index as f64));
        getter!(pad, pads, "connected", p => JsVal::Bool(p.sample.is_some()));
        getter!(pad, pads, "timestamp", p => JsVal::Number(p.timestamp));
        getter!(pad, pads, "mapping", _p => JsVal::str("standard"));
        getter!(pad, pads, "axes", p => JsVal::Object(p.axes));
        getter!(pad, pads, "buttons", p => JsVal::Object(p.buttons));
        getter!(button, buttons, "pressed", value => JsVal::Bool(*value > 0.5));
        getter!(button, buttons, "touched", value => JsVal::Bool(*value > 0.));
        getter!(button, buttons, "value", value => JsVal::Number(*value));
        idl::finish(self, "Gamepad", None, 0, "", "");
        idl::finish(self, "GamepadButton", None, 0, "", "");
        let (_, event) = crate::channels::interface(self, "GamepadEvent", events::gamepad_event_ctor, false);
        native_getter_enum(self, event, "gamepad", "get gamepad", events::event_gamepad);
        idl::finish(self, "GamepadEvent", Some("Event"), 2, "", "");
        self.set_prop_raw(self.global_obj, "ongamepadconnected", JsVal::Null);
        self.set_prop_raw(self.global_obj, "ongamepaddisconnected", JsVal::Null);
    }
}

fn axes(rt: &mut JsRuntime, sample: Sample) -> ObjId {
    rt.alloc_frozen_array(sample.axes().into_iter().map(JsVal::Number).collect())
}

fn connect(rt: &mut JsRuntime, index: usize, sample: Sample) -> ObjId {
    let id = rt.alloc_obj(Some(rt.dom_interfaces["Gamepad"]), ObjectKind::Ordinary);
    let keys = sample.values().map(|value| {
        let key = rt.alloc_obj(Some(rt.dom_interfaces["GamepadButton"]), ObjectKind::Ordinary);
        rt.gamepads.buttons.insert(key, value);
        key
    });
    let pad = Pad {
        index,
        sample: Some(sample),
        timestamp: rt.now_ms(),
        axes: axes(rt, sample),
        buttons: rt.alloc_frozen_array(keys.iter().copied().map(JsVal::Object).collect()),
        keys,
    };
    rt.gamepads.pads.insert(id, pad);
    rt.gamepads.slots[index] = Some(id);
    rt.gamepads.length = rt.gamepads.length.max(index + 1);
    id
}

fn update(rt: &mut JsRuntime, id: ObjId, sample: Option<Sample>) {
    let old = rt.gamepads.pads[&id].sample;
    if old == sample {
        return;
    }
    let reading = sample.unwrap_or_default();
    let new_axes = (old.map(Sample::axes) != Some(reading.axes())).then(|| axes(rt, reading));
    let now = rt.now_ms();
    let pad = rt.gamepads.pads.get_mut(&id).unwrap();
    pad.sample = sample;
    pad.timestamp = now;
    if let Some(a) = new_axes {
        pad.axes = a;
    }
    for (key, value) in pad.keys.iter().zip(reading.values()) {
        rt.gamepads.buttons.insert(*key, value);
    }
}

pub(crate) fn suspend(rt: &mut JsRuntime) {
    rt.gamepads.pending = None;
    if rt.gamepads.document.is_none() {
        return;
    }
    for id in std::mem::take(&mut rt.gamepads.slots).into_iter().flatten() {
        update(rt, id, None);
    }
    rt.gamepads.length = 0;
    rt.gamepads.last_poll = None;
    rt.gamepads.last_query = None;
}

fn active(rt: &JsRuntime) -> bool {
    rt.gamepads.allowed
        && rt.page_visible
        && rt.page_focused
        && rt.realms.current == 0
        && rt.scripting_enabled
        && rt.pending_navigation.is_none()
        && !rt.pending_reload
}

/// Idle windows, workers and pages without gamepad consumers never poll.
pub(crate) fn next_poll(rt: &JsRuntime) -> Option<f64> {
    if !active(rt) {
        return None;
    }
    let state = &rt.gamepads;
    if state.pending.is_some() {
        return Some(0.);
    }
    let active = state.last_query.is_some_and(|q| rt.now_ms() - q <= INTEREST_MS);
    if !active && !events::observes_gamepads(rt) {
        return None;
    }
    let interval = if active {
        ACTIVE_INTERVAL_MS
    } else {
        LISTENER_INTERVAL_MS
    };
    Some(state.last_poll.map_or(0., |t| t + interval))
}

fn poll(rt: &mut JsRuntime) -> Option<Samples> {
    rt.gamepads.last_poll = Some(rt.now_ms());
    let reply = rt
        .http_client
        .renderer
        .as_ref()
        .filter(|host| Some(host.document) == rt.gamepads.document)
        .and_then(|host| {
            host.peer
                .request(Service::Gamepad, &Request::Poll(host.document))
                .ok()
        });
    let Some(Reply::Samples(a, b, c, d)) = reply else {
        suspend(rt);
        rt.gamepads.last_poll = Some(rt.now_ms());
        if reply != Some(Reply::Ready) {
            rt.gamepads.allowed = false;
            if reply != Some(Reply::Denied) {
                rt.gamepads.document = None;
            }
        }
        return None;
    };
    Some([a, b, c, d])
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let Some(due) = next_poll(rt) else {
        rt.gamepads.pending = None;
        return false;
    };
    if due > rt.now_ms() || rt.agent_checkpoint_pending() || crate::interrupt::requested() {
        return false;
    }
    let (start, samples) = match rt.gamepads.pending.take() {
        Some(pending) => pending,
        None => match poll(rt) {
            Some(samples) => (0, samples),
            None => return false,
        },
    };
    let mut fired = false;
    for (i, sample) in samples.into_iter().enumerate().skip(start) {
        if !active(rt) || !current_document(rt) {
            break;
        }
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || (fired && crate::interrupt::yield_requested())
        {
            // Resume this poll before sampling again, even if a handler
            // removed the last listener or the polling interval elapsed.
            rt.gamepads.pending = Some((i, samples));
            break;
        }
        match (rt.gamepads.slots[i], sample) {
            (Some(id), Some(value)) => update(rt, id, Some(value)),
            (Some(id), None) => {
                rt.gamepads.slots[i] = None;
                update(rt, id, None);
                events::fire_gamepad(rt, "gamepaddisconnected", id);
                fired = true;
            }
            (None, Some(value)) => {
                let id = connect(rt, i, value);
                events::fire_gamepad(rt, "gamepadconnected", id);
                fired = true;
            }
            _ => {}
        }
    }
    fired
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_net::{HttpClient, Url};
    use ferrum_platform::ipc::{Peer, Wire};
    use std::sync::{Arc, Mutex};

    fn page(url: &str, probe: Reply, policy: bool) -> (JsRuntime, Arc<Mutex<Vec<Reply>>>) {
        let queue = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::clone(&queue);
        let peer = Peer::new(move |service, bytes| {
            assert_eq!(service, Service::Gamepad);
            match Request::decode(&bytes)? {
                Request::Probe(9) => probe.encode(),
                Request::Poll(9) => {
                    let mut queue: std::sync::MutexGuard<'_, Vec<Reply>> = replies.lock().unwrap();
                    assert!(!queue.is_empty(), "unexpected gamepad poll");
                    queue.remove(0).encode()
                }
                _ => panic!("stale document"),
            }
        });
        let mut http = HttpClient::for_renderer(peer);
        http.set_document_id(9);
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body><iframe id='child'></iframe></body>"),
            Url::parse(url).unwrap(),
            http,
        );
        rt.connect_gamepads(policy);
        rt.connect_initial_blank_iframes();
        (rt, queue)
    }

    fn eval(rt: &mut JsRuntime, script: &str) -> String {
        let value = rt
            .eval_script(script)
            .unwrap_or_else(|e| panic!("{e} in {script}"));
        rt.val_to_string(&value)
    }

    #[test]
    fn gamepad_requires_https_backend_and_permissions() {
        for (url, reply) in [
            ("http://host.test/", Reply::Ready),
            ("https://host.test/", Reply::Unavailable),
        ] {
            let (mut rt, _) = page(url, reply, true);
            assert_eq!(
                eval(
                    &mut rt,
                    "['getGamepads' in navigator, typeof Gamepad, typeof GamepadButton, typeof GamepadEvent].join()"
                ),
                "false,undefined,undefined,undefined"
            );
        }
        for (reply, policy) in [(Reply::Denied, true), (Reply::Ready, false)] {
            let (mut rt, _) = page("https://host.test/", reply, policy);
            assert_eq!(
                eval(
                    &mut rt,
                    r#"
                var failure = '';
                try { navigator.getGamepads() } catch (e) { failure = e.name }
                failure
            "#
                ),
                "SecurityError"
            );
            assert!(next_poll(&rt).is_none());
        }
    }

    #[test]
    fn gamepad_events_buttons_axes_and_gc_follow_broker_samples() {
        let (mut rt, queue) = page("https://host.test/", Reply::Ready, true);
        assert!(next_poll(&rt).is_none());
        let sample = Sample {
            buttons: 0x1000,
            right_trigger: 51,
            left_y: i16::MAX,
            ..Sample::default()
        };
        queue.lock().unwrap().extend([
            Reply::Samples(None, Some(sample), None, None),
            Reply::Samples(None, Some(Sample::default()), None, None),
            Reply::Samples(None, None, None, None),
        ]);
        assert_eq!(
            eval(
                &mut rt,
                r#"
            const child = document.getElementById("child").contentWindow;
            let bad = '';
            try { navigator.getGamepads.call(child.navigator); } catch (e) { bad=e.name; }
            let events = [], pad, key;
            ongamepadconnected = e => {
                pad = e.gamepad;
                key = pad.buttons[0];
                events.push([e.type,e.isTrusted,e instanceof GamepadEvent,e instanceof Event,
                       navigator.getGamepads()[pad.index]===pad].join());
            };
            addEventListener('gamepaddisconnected', e => events.push([e.type,e.gamepad===pad,
                e.gamepad.connected,navigator.getGamepads()[1] === null].join()));
            [bad,'getGamepads' in child.navigator,navigator.getGamepads().length].join()
        "#
            ),
            "TypeError,false,0"
        );
        assert!(tick(&mut rt));
        rt.collect_garbage();
        assert_eq!(
            eval(
                &mut rt,
                r#"
            let first = navigator.getGamepads();
            [events.join(),first.length,first[0]===null,pad instanceof Gamepad,pad.index,pad.connected,
              pad.mapping,pad.timestamp>=0,pad.axes.length,pad.axes[1],Object.isFrozen(pad.axes),
              Object.isFrozen(pad.buttons),key instanceof GamepadButton,key.pressed,key.touched,
              key.value,pad.buttons[7].value,pad.buttons[7].pressed].join()
        "#
            ),
            "gamepadconnected,true,true,true,true,2,true,true,1,true,standard,true,4,-1,true,true,true,true,true,1,0.2,false"
        );
        assert_eq!(
            eval(
                &mut rt,
                r#"
            let badCtor = [], cloneErrors = [];
            for (const value of [pad,key]) {
                try { structuredClone(value); } catch (e) {cloneErrors.push(e.name);}
            }
            for (const create of [()=>new Gamepad(),()=>new GamepadButton(),
                ()=>new GamepadEvent('gamepadconnected',{gamepad:{}}),
                ()=>GamepadEvent.call({},'gamepadconnected',{gamepad:pad})]) {
                try {create();} catch (e) {badCtor.push(e.name);}
            }
            let extra = new GamepadEvent('custom',{gamepad:pad});
            [extra.gamepad===pad,extra.isTrusted,cloneErrors.join(),badCtor.join()].join()
        "#
            ),
            "true,false,DataCloneError,DataCloneError,TypeError,TypeError,TypeError,TypeError"
        );
        rt.gamepads.last_poll = None;
        assert!(!tick(&mut rt));
        assert_eq!(
            eval(
                &mut rt,
                "[navigator.getGamepads()[1]===pad,pad.buttons[0]===key,key.pressed,pad.axes[1]].join()"
            ),
            "true,true,false,0"
        );
        rt.gamepads.last_poll = None;
        assert!(tick(&mut rt));
        rt.collect_garbage();
        assert_eq!(
            eval(
                &mut rt,
                "[events[1],pad.connected,key.pressed,pad.axes.length].join()"
            ),
            "gamepaddisconnected,true,false,true,false,false,4"
        );
        assert!(queue.lock().unwrap().is_empty());
    }

    #[test]
    fn gamepad_events_from_one_poll_wait_for_the_previous_promise_chain() {
        let (mut rt, queue) = page("https://host.test/", Reply::Ready, true);
        eval(
            &mut rt,
            r#"
            const order = [];
            function record(e) {
                const index = e.gamepad.index;
                order.push(e.type + index);
                if (index !== 0) return;
                // More than the two 4096-job checkpoints after a listener and dispatch.
                let remaining = 10000;
                function step() {
                    if (--remaining) Promise.resolve().then(step);
                    else order.push("done");
                }
                Promise.resolve().then(step);
            }
            addEventListener("gamepadconnected", record);
            addEventListener("gamepaddisconnected", record);
        "#,
        );
        for (name, sample) in [
            ("gamepadconnected", Some(Sample::default())),
            ("gamepaddisconnected", None),
        ] {
            eval(&mut rt, "order.length = 0");
            queue
                .lock()
                .unwrap()
                .push(Reply::Samples(sample, sample, None, None));
            rt.gamepads.last_poll = None;
            assert!(rt.tick_timers_and_raf());
            let yielded = rt.agent_checkpoint_pending();
            if yielded {
                assert!(!tick(&mut rt));
            }
            rt.collect_garbage();
            for _ in 0..256 {
                if !rt.agent_checkpoint_pending() {
                    break;
                }
                rt.tick_microtasks_only();
            }
            assert!(!rt.agent_checkpoint_pending());
            assert_eq!(eval(&mut rt, "order.join()"), format!("{name}0,done"));
            assert!(yielded);
            assert_eq!(rt.gamepads.slots[1].is_some(), sample.is_none());
            assert!(rt.tick_timers_and_raf());
            assert_eq!(eval(&mut rt, "order.join()"), format!("{name}0,done,{name}1"));
            assert_eq!(rt.gamepads.slots[1].is_some(), sample.is_some());
            assert!(queue.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn gamepad_poll_resumes_once_after_interrupt_even_without_a_listener() {
        let mut rt = yielded_poll();
        let interrupt = crate::Interrupt::default();
        let old = interrupt.version();
        interrupt.cancel();
        assert!(!interrupt.run(old, || tick(&mut rt)));
        assert!(rt.gamepads.slots[1].is_none());
        assert_eq!(next_poll(&rt), Some(0.));
        // The one-shot listener has gone away and nobody called getGamepads.
        // Finish the already sampled transition, then return to an idle page.
        assert!(rt.tick_timers_and_raf());
        assert!(rt.gamepads.slots[1].is_some());
        assert!(next_poll(&rt).is_none());
        assert!(!tick(&mut rt));
    }

    fn yielded_poll() -> JsRuntime {
        let (mut rt, queue) = page("https://host.test/", Reply::Ready, true);
        eval(
            &mut rt,
            "addEventListener('gamepadconnected', () => {}, {once:true})",
        );
        let pad = Some(Sample::default());
        queue.lock().unwrap().push(Reply::Samples(pad, pad, None, None));
        let interrupt = crate::Interrupt::default();
        interrupt.request_yield();
        assert!(interrupt.run(interrupt.version(), || tick(&mut rt)));
        assert!(rt.gamepads.slots[0].is_some());
        assert!(rt.gamepads.slots[1].is_none());
        assert_eq!(next_poll(&rt), Some(0.));
        rt
    }

    #[test]
    fn gamepad_drops_unpublished_slots_on_blur_navigation_or_document_replacement() {
        let mut blurred = yielded_poll();
        blurred.update_visibility(true, false);
        blurred.update_visibility(true, true);
        assert!(!tick(&mut blurred));
        assert!(blurred.gamepads.roots().next().is_none());

        let mut navigating = yielded_poll();
        navigating.pending_navigation = Some("https://other.test/".into());
        assert!(!tick(&mut navigating));
        navigating.pending_navigation = None;
        assert!(next_poll(&navigating).is_none());
        assert!(navigating.gamepads.slots[1].is_none());

        let mut replaced = yielded_poll();
        replaced.http_client.set_document_id(10);
        assert!(!tick(&mut replaced));
        assert!(replaced.gamepads.roots().next().is_none());
        assert!(next_poll(&replaced).is_none());
    }

    #[test]
    fn gamepad_focus_loss_clears_references_and_stops_polling() {
        let (mut rt, queue) = page("https://host.test/", Reply::Ready, true);
        assert!(!tick(&mut rt));
        eval(
            &mut rt,
            "addEventListener('gamepadconnected', e=>{window.pad=e.gamepad;});",
        );
        let active = Sample {
            buttons: 0x1000,
            left_x: i16::MAX,
            ..Sample::default()
        };
        queue
            .lock()
            .unwrap()
            .push(Reply::Samples(Some(active), None, None, None));
        assert!(tick(&mut rt));
        assert_eq!(
            eval(
                &mut rt,
                "[pad.connected,pad.buttons[0].pressed,pad.axes[0]].join()"
            ),
            "true,true,1"
        );
        rt.update_visibility(true, false);
        assert!(next_poll(&rt).is_none());
        assert_eq!(
            eval(
                &mut rt,
                "[navigator.getGamepads().length,pad.connected,pad.buttons[0].pressed,pad.axes[0]].join()"
            ),
            "0,false,false,0"
        );
        rt.update_visibility(false, false);
        assert!(!tick(&mut rt));
        rt.update_visibility(true, true);
        assert_eq!(eval(&mut rt, "navigator.getGamepads().length"), "0");
        rt.http_client.set_document_id(10);
        assert_eq!(eval(&mut rt, "navigator.getGamepads().length"), "0");
        assert!(!tick(&mut rt));
        assert!(next_poll(&rt).is_none());
    }
}
