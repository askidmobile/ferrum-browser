//! ES6+ JavaScript Virtual Machine, Closure Interpreter, Microtask Promise Queue,
//! and Built-in Standard Library (`Object`, `Array`, `String`, `Math`, `JSON`, `Date`,
//! `Promise`, `Map`, `Set`, `ArrayBuffer`, `DataView`, `TypedArray`s, `TextEncoder`/`Decoder`).

use crate::ast::*;
use crate::parser::parse_script;
use crate::value::*;
use ferrum_html::{Document, NodeId};
use ferrum_image::RgbaImage;
use ferrum_net::{HttpClient, Url};
use ferrum_render::{Canvas2dContext, FontSystem};
use ferrum_webgl::WebGlContext;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

thread_local! {
    pub(crate) static ACTIVE_JS_RUNTIME: Cell<*mut JsRuntime> = const { Cell::new(std::ptr::null_mut()) };
}

pub(crate) struct ActiveRuntimeGuard {
    prev: *mut JsRuntime,
}

impl ActiveRuntimeGuard {
    pub fn enter(rt: &mut JsRuntime) -> Self {
        let ptr: *mut JsRuntime = rt;
        let prev = ACTIVE_JS_RUNTIME.with(|c| c.replace(ptr));
        Self { prev }
    }
}

impl Drop for ActiveRuntimeGuard {
    fn drop(&mut self) {
        ACTIVE_JS_RUNTIME.with(|c| c.set(self.prev));
    }
}

#[derive(Clone)]
pub struct FrameLoadResult {
    pub frame_nid: NodeId,
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

#[derive(Clone)]
pub struct TimerTask {
    pub id: u32,
    pub callback: ObjId,
    pub fire_at_ms: f64,
    pub interval_ms: Option<f64>,
}

#[derive(Clone)]
pub struct Microtask {
    pub handler: Option<ObjId>,
    pub arg: JsVal,
    pub is_reject: bool,
    pub child_promise: ObjId,
}

enum StmtFlow {
    Normal(JsVal),
    Return(JsVal),
    Break(Option<String>),
    Continue(Option<String>),
}

pub struct JsRuntime {
    pub heap: Vec<JsObject>,
    pub envs: Vec<LexEnv>,
    pub global_obj: ObjId,
    pub global_env: EnvId,

    pub object_proto: ObjId,
    pub function_proto: ObjId,
    pub array_proto: ObjId,
    pub string_proto: ObjId,
    pub number_proto: ObjId,
    pub promise_proto: ObjId,
    pub typed_array_proto: ObjId,
    pub dataview_proto: ObjId,
    pub map_proto: ObjId,
    pub set_proto: ObjId,
    pub dom_proto: ObjId,
    pub canvas2d_proto: ObjId,
    pub webgl_proto: ObjId,

    pub doc: Document,
    pub base_url: Url,
    pub http_client: HttpClient,
    pub fonts: FontSystem,
    pub images: HashMap<String, RgbaImage>,
    pub node_bounds: HashMap<NodeId, (f32, f32, f32, f32)>,
    pub viewport_size: (f32, f32),
    pub scroll_pos: (f32, f32),

    pub dom_wrappers: HashMap<NodeId, ObjId>,
    pub iframe_docs: HashMap<NodeId, NodeId>,
    pub frame_tx: std::sync::mpsc::Sender<FrameLoadResult>,
    pub frame_rx: std::sync::mpsc::Receiver<FrameLoadResult>,
    pub loaded_frame_urls: HashMap<NodeId, String>,
    pub pending_frame_count: usize,
    pub current_script: Option<NodeId>,
    pub open_doc_buffers: HashMap<NodeId, String>,
    pub node_iterators: Vec<crate::dom_traversal_range::NodeIteratorState>,
    pub tree_walkers: Vec<crate::dom_traversal_range::TreeWalkerState>,
    pub ranges: Vec<crate::dom_traversal_range::RangeState>,
    pub canvas2d_map: HashMap<NodeId, Canvas2dContext>,
    pub webgl_map: HashMap<NodeId, WebGlContext>,
    pub node_listeners: HashMap<(NodeId, String), Vec<(ObjId, bool)>>,
    pub doc_listeners: HashMap<String, Vec<(ObjId, bool)>>,
    pub win_listeners: HashMap<String, Vec<(ObjId, bool)>>,

    pub microtasks: VecDeque<Microtask>,
    pub timers: Vec<TimerTask>,
    pub raf_queue: Vec<(u32, ObjId)>,
    pub next_timer_id: u32,
    pub start_instant: Instant,

    pub console: Vec<ConsoleEntry>,
    pub local_storage: HashMap<String, String>,
    pub local_storage_dirty: bool,
    pub session_storage: HashMap<String, String>,
    pub pending_navigation: Option<String>,
    pub pending_reload: bool,
    pub pending_scroll: Option<(f32, f32)>,
    pub alerts: Vec<String>,
    pub dom_mutated: bool,
    pub focused_node: Option<NodeId>,
    pub focus_changed: bool,
    pub dark_mode: bool,
    pub csp: Option<ferrum_net::CspPolicy>,

    pub step_budget: usize,
    pub call_depth: usize,
    free_objs: Vec<usize>,
    free_envs: Vec<usize>,
    allocs_since_gc: usize,
    rng_state: u64,
}

impl JsRuntime {
    pub fn new(doc: Document, base_url: Url, http_client: HttpClient) -> Self {
        let (frame_tx, frame_rx) = std::sync::mpsc::channel();
        let mut rt = Self {
            heap: Vec::with_capacity(512),
            envs: Vec::with_capacity(128),
            global_obj: ObjId(0),
            global_env: EnvId(0),
            object_proto: ObjId(0),
            function_proto: ObjId(0),
            array_proto: ObjId(0),
            string_proto: ObjId(0),
            number_proto: ObjId(0),
            promise_proto: ObjId(0),
            typed_array_proto: ObjId(0),
            dataview_proto: ObjId(0),
            map_proto: ObjId(0),
            set_proto: ObjId(0),
            dom_proto: ObjId(0),
            canvas2d_proto: ObjId(0),
            webgl_proto: ObjId(0),
            doc,
            base_url,
            http_client,
            fonts: FontSystem::new(),
            images: HashMap::new(),
            node_bounds: HashMap::new(),
            viewport_size: (1280.0, 720.0),
            scroll_pos: (0.0, 0.0),
            dom_wrappers: HashMap::new(),
            iframe_docs: HashMap::new(),
            frame_tx,
            frame_rx,
            loaded_frame_urls: HashMap::new(),
            pending_frame_count: 0,
            current_script: None,
            open_doc_buffers: HashMap::new(),
            node_iterators: Vec::new(),
            tree_walkers: Vec::new(),
            ranges: Vec::new(),
            canvas2d_map: HashMap::new(),
            webgl_map: HashMap::new(),
            node_listeners: HashMap::new(),
            doc_listeners: HashMap::new(),
            win_listeners: HashMap::new(),
            microtasks: VecDeque::new(),
            timers: Vec::new(),
            raf_queue: Vec::new(),
            next_timer_id: 1,
            start_instant: Instant::now(),
            console: Vec::new(),
            local_storage: HashMap::new(),
            local_storage_dirty: false,
            session_storage: HashMap::new(),
            pending_navigation: None,
            pending_reload: false,
            pending_scroll: None,
            alerts: Vec::new(),
            dom_mutated: false,
            focused_node: None,
            focus_changed: false,
            dark_mode: false,
            csp: None,
            step_budget: 1_500_000,
            call_depth: 0,
            free_objs: Vec::new(),
            free_envs: Vec::new(),
            allocs_since_gc: 0,
            rng_state: 0x9E37_79B9_7F4A_7C15
                ^ (SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(12345)),
        };

        rt.object_proto = rt.alloc_obj(None, ObjectKind::Ordinary);
        let obj_p = rt.object_proto;
        rt.function_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.array_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.string_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.number_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.promise_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.typed_array_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.dataview_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.map_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.set_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.dom_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.canvas2d_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.webgl_proto = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        rt.global_obj = rt.alloc_obj(Some(obj_p), ObjectKind::Ordinary);

        rt.global_env = rt.alloc_env(None, true);

        rt.install_es_stdlib();
        crate::web_apis::install_web_apis(&mut rt);
        rt
    }

    pub fn now_ms(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64() * 1000.0
    }

    pub fn next_random(&mut self) -> f64 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        ((x >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn alloc_obj(&mut self, proto: Option<ObjId>, kind: ObjectKind) -> ObjId {
        self.allocs_since_gc += 1;
        if let Some(slot) = self.free_objs.pop() {
            self.heap[slot] = JsObject::new(proto, kind);
            return ObjId(slot);
        }
        let id = ObjId(self.heap.len());
        self.heap.push(JsObject::new(proto, kind));
        id
    }

    pub fn alloc_plain_obj(&mut self) -> ObjId {
        self.alloc_obj(Some(self.object_proto), ObjectKind::Ordinary)
    }

    pub fn alloc_array(&mut self, items: Vec<JsVal>) -> ObjId {
        self.alloc_obj(Some(self.array_proto), ObjectKind::Array(items))
    }

    pub fn alloc_native_fn(&mut self, name: &'static str, func: NativeFn) -> ObjId {
        self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::Native { name, func }),
        )
    }

    pub fn alloc_env(&mut self, parent: Option<EnvId>, is_function_scope: bool) -> EnvId {
        self.allocs_since_gc += 1;
        if let Some(slot) = self.free_envs.pop() {
            self.envs[slot] = LexEnv {
                parent,
                is_function_scope,
                bindings: HashMap::new(),
            };
            return EnvId(slot);
        }
        let id = EnvId(self.envs.len());
        self.envs.push(LexEnv {
            parent,
            is_function_scope,
            bindings: HashMap::new(),
        });
        id
    }

    /// Returns `(live_objects, live_envs)` currently allocated on the JS VM heap.
    pub fn gc_live_counts(&self) -> (usize, usize) {
        (
            self.heap.len().saturating_sub(self.free_objs.len()),
            self.envs.len().saturating_sub(self.free_envs.len()),
        )
    }

    /// Runs a complete Mark-and-Sweep Garbage Collection cycle when at top-level (`call_depth == 0`),
    /// reclaiming dead closures, temporary arrays, TypedArrays, and frames into reusable slot freelists.
    pub fn collect_garbage(&mut self) {
        if self.call_depth > 0 {
            return;
        }
        let mut obj_marked = vec![false; self.heap.len()];
        let mut env_marked = vec![false; self.envs.len()];
        let mut obj_work: Vec<ObjId> = Vec::with_capacity(256);
        let mut env_work: Vec<EnvId> = Vec::with_capacity(128);

        let mark_obj = |id: ObjId, marked: &mut [bool], work: &mut Vec<ObjId>| {
            if id.0 < marked.len() && !marked[id.0] {
                marked[id.0] = true;
                work.push(id);
            }
        };
        let mark_env = |id: EnvId, marked: &mut [bool], work: &mut Vec<EnvId>| {
            if id.0 < marked.len() && !marked[id.0] {
                marked[id.0] = true;
                work.push(id);
            }
        };

        // 1. Mark all GC roots
        for root_o in [
            self.global_obj,
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.number_proto,
            self.promise_proto,
            self.typed_array_proto,
            self.dataview_proto,
            self.map_proto,
            self.set_proto,
            self.dom_proto,
            self.canvas2d_proto,
            self.webgl_proto,
        ] {
            mark_obj(root_o, &mut obj_marked, &mut obj_work);
        }
        mark_env(self.global_env, &mut env_marked, &mut env_work);

        for &w in self.dom_wrappers.values() {
            mark_obj(w, &mut obj_marked, &mut obj_work);
        }
        for list in self.node_listeners.values() {
            for &(cb, _) in list {
                mark_obj(cb, &mut obj_marked, &mut obj_work);
            }
        }
        for list in self.doc_listeners.values() {
            for &(cb, _) in list {
                mark_obj(cb, &mut obj_marked, &mut obj_work);
            }
        }
        for list in self.win_listeners.values() {
            for &(cb, _) in list {
                mark_obj(cb, &mut obj_marked, &mut obj_work);
            }
        }
        for it in &self.node_iterators {
            if let Some(f) = it.filter {
                mark_obj(f, &mut obj_marked, &mut obj_work);
            }
        }
        for tw in &self.tree_walkers {
            if let Some(f) = tw.filter {
                mark_obj(f, &mut obj_marked, &mut obj_work);
            }
        }
        for t in &self.timers {
            mark_obj(t.callback, &mut obj_marked, &mut obj_work);
        }
        for &(_, cb) in &self.raf_queue {
            mark_obj(cb, &mut obj_marked, &mut obj_work);
        }
        for mt in &self.microtasks {
            if let Some(h) = mt.handler {
                mark_obj(h, &mut obj_marked, &mut obj_work);
            }
            if let JsVal::Object(a) = mt.arg {
                mark_obj(a, &mut obj_marked, &mut obj_work);
            }
            mark_obj(mt.child_promise, &mut obj_marked, &mut obj_work);
        }

        // 2. Transitive closure over object graph & lexical environments
        while !obj_work.is_empty() || !env_work.is_empty() {
            while let Some(oid) = obj_work.pop() {
                let obj = &self.heap[oid.0];
                if let Some(p) = obj.proto {
                    mark_obj(p, &mut obj_marked, &mut obj_work);
                }
                for slot in obj.props.values() {
                    if let JsVal::Object(v) = slot.value {
                        mark_obj(v, &mut obj_marked, &mut obj_work);
                    }
                    if let Some(g) = slot.getter {
                        mark_obj(g, &mut obj_marked, &mut obj_work);
                    }
                    if let Some(s) = slot.setter {
                        mark_obj(s, &mut obj_marked, &mut obj_work);
                    }
                }
                match &obj.kind {
                    ObjectKind::Array(items) | ObjectKind::Set(items) => {
                        for item in items {
                            if let JsVal::Object(v) = *item {
                                mark_obj(v, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    ObjectKind::Map(entries) => {
                        for (k, v) in entries {
                            if let JsVal::Object(ko) = *k {
                                mark_obj(ko, &mut obj_marked, &mut obj_work);
                            }
                            if let JsVal::Object(vo) = *v {
                                mark_obj(vo, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    ObjectKind::Proxy { target, handler } => {
                        mark_obj(*target, &mut obj_marked, &mut obj_work);
                        mark_obj(*handler, &mut obj_marked, &mut obj_work);
                    }
                    ObjectKind::Promise { state, reactions } => {
                        match state {
                            PromiseState::Fulfilled(JsVal::Object(v))
                            | PromiseState::Rejected(JsVal::Object(v)) => {
                                mark_obj(*v, &mut obj_marked, &mut obj_work);
                            }
                            _ => {}
                        }
                        for r in reactions {
                            if let Some(f) = r.on_fulfilled {
                                mark_obj(f, &mut obj_marked, &mut obj_work);
                            }
                            if let Some(f) = r.on_rejected {
                                mark_obj(f, &mut obj_marked, &mut obj_work);
                            }
                            mark_obj(r.child_promise, &mut obj_marked, &mut obj_work);
                        }
                    }
                    ObjectKind::Function(JsFunction::User {
                        closure,
                        lexical_this,
                        super_ctor,
                        ..
                    }) => {
                        mark_env(*closure, &mut env_marked, &mut env_work);
                        if let Some(JsVal::Object(t)) = lexical_this {
                            mark_obj(*t, &mut obj_marked, &mut obj_work);
                        }
                        if let Some(sc) = super_ctor {
                            mark_obj(*sc, &mut obj_marked, &mut obj_work);
                        }
                    }
                    ObjectKind::Function(JsFunction::Bound {
                        target,
                        bound_this,
                        bound_args,
                    }) => {
                        mark_obj(*target, &mut obj_marked, &mut obj_work);
                        if let JsVal::Object(t) = bound_this {
                            mark_obj(*t, &mut obj_marked, &mut obj_work);
                        }
                        for a in bound_args {
                            if let JsVal::Object(ao) = *a {
                                mark_obj(ao, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    _ => {}
                }
            }

            while let Some(eid) = env_work.pop() {
                let env = &self.envs[eid.0];
                if let Some(p) = env.parent {
                    mark_env(p, &mut env_marked, &mut env_work);
                }
                for entry in env.bindings.values() {
                    if let JsVal::Object(v) = entry.val {
                        mark_obj(v, &mut obj_marked, &mut obj_work);
                    }
                }
            }
        }

        // 3. Sweep unmarked slots into reusable freelists & release memory
        self.free_objs.clear();
        for (i, &marked) in obj_marked.iter().enumerate() {
            if !marked {
                self.heap[i] = JsObject::new(None, ObjectKind::Ordinary);
                self.free_objs.push(i);
            }
        }
        self.free_envs.clear();
        for (i, &marked) in env_marked.iter().enumerate() {
            if !marked {
                self.envs[i].parent = None;
                self.envs[i].bindings.clear();
                self.free_envs.push(i);
            }
        }
        self.allocs_since_gc = 0;
    }

    pub fn maybe_collect_garbage(&mut self) {
        if self.call_depth == 0 && self.allocs_since_gc >= 512 {
            self.collect_garbage();
        }
    }

    pub fn set_prop_raw(&mut self, obj: ObjId, key: &str, val: JsVal) {
        self.heap[obj.0]
            .props
            .insert(key.to_owned(), PropSlot::data(val));
    }

    pub fn set_native_method(&mut self, obj: ObjId, name: &'static str, func: NativeFn) {
        let fn_id = self.alloc_native_fn(name, func);
        self.set_prop_raw(obj, name, JsVal::Object(fn_id));
    }

    pub fn set_global(&mut self, name: &str, val: JsVal) {
        let g = self.global_obj;
        self.set_prop_raw(g, name, val.clone());
        self.envs[self.global_env.0].bindings.insert(
            name.to_owned(),
            EnvEntry {
                val,
                is_const: false,
                readonly_silent: false,
            },
        );
    }

    pub fn set_global_fn(&mut self, name: &'static str, func: NativeFn) {
        let id = self.alloc_native_fn(name, func);
        self.set_global(name, JsVal::Object(id));
    }

    pub fn throw_str(&mut self, msg: impl Into<String>) -> JsVal {
        let s = msg.into();
        let err = self.alloc_plain_obj();
        self.set_prop_raw(err, "name", JsVal::str("Error"));
        self.set_prop_raw(err, "message", JsVal::str(&s));
        JsVal::Object(err)
    }

    pub fn val_to_string(&mut self, val: &JsVal) -> String {
        match val {
            JsVal::Undefined => String::from("undefined"),
            JsVal::Null => String::from("null"),
            JsVal::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            JsVal::Number(n) => format_js_number(*n),
            JsVal::Str(s) => s.to_string(),
            JsVal::Symbol(s) => s.to_string(),
            JsVal::Object(id) => match &self.heap[id.0].kind {
                ObjectKind::Array(items) => {
                    let cloned = items.clone();
                    let parts: Vec<String> = cloned
                        .iter()
                        .map(|x| {
                            if x.is_nullish() {
                                String::new()
                            } else {
                                self.val_to_string(x)
                            }
                        })
                        .collect();
                    parts.join(",")
                }
                ObjectKind::Function(_) => String::from("function() { [code] }"),
                _ => {
                    if let Some(slot) = self.heap[id.0].props.get("message") {
                        let msg = slot.value.clone();
                        if let JsVal::Str(s) = msg {
                            return format!("Error: {s}");
                        }
                    }
                    String::from("[object Object]")
                }
            },
        }
    }

    pub fn format_console_val(&mut self, val: &JsVal, depth: usize) -> String {
        if depth > 2 {
            return String::from("[...]");
        }
        match val {
            JsVal::Str(s) if depth > 0 => format!("\"{s}\""),
            JsVal::Str(s) => s.to_string(),
            JsVal::Symbol(s) => format!("Symbol({s})"),
            JsVal::Object(id) => match self.heap[id.0].kind.clone() {
                ObjectKind::Array(items) => {
                    let parts: Vec<String> = items
                        .iter()
                        .take(16)
                        .map(|v| self.format_console_val(v, depth + 1))
                        .collect();
                    format!("[{}]", parts.join(", "))
                }
                ObjectKind::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                } => {
                    let b = buffer.borrow();
                    let sample: Vec<String> = (0..length.min(8))
                        .map(|i| format_js_number(kind.read_elem(&b, byte_offset, i)))
                        .collect();
                    format!("{kind:?}({length}) [{}]", sample.join(", "))
                }
                ObjectKind::DomNode(nid) => {
                    if let Some(el) = self.doc.as_element(nid) {
                        if let Some(eid) = &el.id {
                            format!("<{}#{eid}>", el.tag_name)
                        } else {
                            format!("<{}>", el.tag_name)
                        }
                    } else {
                        String::from("[Node]")
                    }
                }
                ObjectKind::Ordinary => {
                    if let Some(msg) = self.heap[id.0].props.get("message").map(|s| s.value.clone())
                        && let Some(nm) = self.heap[id.0].props.get("name").map(|s| s.value.clone())
                    {
                        return format!("{}: {}", self.val_to_string(&nm), self.val_to_string(&msg));
                    }
                    let keys: Vec<(String, JsVal)> = self.heap[id.0]
                        .props
                        .iter()
                        .take(8)
                        .map(|(k, s)| (k.clone(), s.value.clone()))
                        .collect();
                    let pairs: Vec<String> = keys
                        .into_iter()
                        .map(|(k, v)| format!("{k}: {}", self.format_console_val(&v, depth + 1)))
                        .collect();
                    format!("{{ {} }}", pairs.join(", "))
                }
                _ => self.val_to_string(val),
            },
            _ => self.val_to_string(val),
        }
    }

    // --- Public Execution Entry Points ---

    pub fn eval_script(&mut self, source: &str) -> Result<JsVal, String> {
        let stmts = match parse_script(source) {
            Ok(s) => s,
            Err(e) => {
                self.console.push(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("Uncaught SyntaxError: {e}"),
                });
                return Err(e);
            }
        };
        self.step_budget = 30_000_000;
        let global_env = self.global_env;
        self.hoist_declarations(&stmts, global_env);
        let res = match self.exec_stmt_list(&stmts, global_env, JsVal::Object(self.global_obj)) {
            Ok(StmtFlow::Normal(v) | StmtFlow::Return(v)) => Ok(v),
            Ok(_) => Ok(JsVal::Undefined),
            Err(thrown) => {
                let msg = self.format_console_val(&thrown, 0);
                self.console.push(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("Uncaught {msg}"),
                });
                Err(msg)
            }
        };
        self.drain_microtasks();
        res
    }

    /// Ticks due `setTimeout`/`setInterval` timers and `requestAnimationFrame` callbacks.
    /// Returns `true` if any JS callback ran during this tick.
    pub fn tick_timers_and_raf(&mut self) -> bool {
        let now = self.now_ms();
        let mut ran_any = crate::web_apis::drain_completed_frame_loads(self);

        // 1. Due timers
        let mut due_callbacks = Vec::new();
        for i in 0..self.timers.len() {
            if self.timers[i].fire_at_ms <= now {
                let cb = self.timers[i].callback;
                due_callbacks.push((self.timers[i].id, cb, self.timers[i].interval_ms));
            }
        }

        for (tid, cb, interval) in due_callbacks {
            if let Some(iv) = interval {
                if let Some(t) = self.timers.iter_mut().find(|t| t.id == tid) {
                    t.fire_at_ms = now + iv.max(4.0);
                }
            } else {
                self.timers.retain(|t| t.id != tid);
            }
            self.step_budget = 30_000_000;
            let win = JsVal::Object(self.global_obj);
            if let Err(err) = self.call_function(cb, win, &[]) {
                let msg = self.format_console_val(&err, 0);
                self.console.push(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("Timer Error: {msg}"),
                });
            }
            self.drain_microtasks();
            ran_any = true;
        }

        // 2. `requestAnimationFrame` callbacks (snapshot current frame batch so new rAF calls queue for NEXT frame!)
        if !self.raf_queue.is_empty() {
            let batch = std::mem::take(&mut self.raf_queue);
            let ts = JsVal::Number(now);
            let win = JsVal::Object(self.global_obj);
            for (_, cb) in batch {
                self.step_budget = 30_000_000;
                if let Err(err) = self.call_function(cb, win.clone(), &[ts.clone()]) {
                    let msg = self.format_console_val(&err, 0);
                    self.console.push(ConsoleEntry {
                        level: LogLevel::Error,
                        text: format!("rAF Error: {msg}"),
                    });
                }
                ran_any = true;
            }
        }

        if ran_any {
            self.drain_microtasks();
            self.maybe_collect_garbage();
        }
        ran_any
    }

    pub fn has_active_animations(&self) -> bool {
        !self.raf_queue.is_empty() || !self.timers.is_empty() || self.pending_frame_count > 0
    }

    pub fn drain_microtasks(&mut self) {
        let mut guard = 0usize;
        while let Some(task) = self.microtasks.pop_front() {
            guard += 1;
            if guard > 4096 {
                break;
            }
            self.step_budget = 30_000_000;
            match task.handler {
                Some(fn_id) => match self.call_function(fn_id, JsVal::Undefined, &[task.arg]) {
                    Ok(res) => self.settle_promise(task.child_promise, res, false),
                    Err(err) => self.settle_promise(task.child_promise, err, true),
                },
                None => {
                    self.settle_promise(task.child_promise, task.arg, task.is_reject);
                }
            }
        }
    }

    pub fn create_promise(&mut self, state: PromiseState) -> ObjId {
        self.alloc_obj(
            Some(self.promise_proto),
            ObjectKind::Promise {
                state,
                reactions: Vec::new(),
            },
        )
    }

    pub fn settle_promise(&mut self, promise_id: ObjId, val: JsVal, reject: bool) {
        // Unwrap nested Promise resolution (`Promise.resolve(innerPromise)`)
        if !reject
            && let JsVal::Object(inner_id) = &val
            && inner_id != &promise_id
            && let ObjectKind::Promise { state, reactions } = &mut self.heap[inner_id.0].kind
        {
            match state.clone() {
                PromiseState::Pending => {
                    reactions.push(PromiseReaction {
                        on_fulfilled: None,
                        on_rejected: None,
                        child_promise: promise_id,
                    });
                    return;
                }
                PromiseState::Fulfilled(v) => {
                    self.settle_promise(promise_id, v, false);
                    return;
                }
                PromiseState::Rejected(e) => {
                    self.settle_promise(promise_id, e, true);
                    return;
                }
            }
        }

        let reactions = if let ObjectKind::Promise { state, reactions } =
            &mut self.heap[promise_id.0].kind
        {
            if !matches!(state, PromiseState::Pending) {
                return;
            }
            *state = if reject {
                PromiseState::Rejected(val.clone())
            } else {
                PromiseState::Fulfilled(val.clone())
            };
            std::mem::take(reactions)
        } else {
            return;
        };

        for r in reactions {
            let handler = if reject { r.on_rejected } else { r.on_fulfilled };
            self.microtasks.push_back(Microtask {
                handler,
                arg: val.clone(),
                is_reject: reject,
                child_promise: r.child_promise,
            });
        }
    }

    // --- Lexical Scope Helpers ---

    fn define_var(&mut self, env: EnvId, name: &str, val: JsVal, kind: VarKind) {
        let mut target = env;
        if kind == VarKind::Var {
            while !self.envs[target.0].is_function_scope {
                if let Some(p) = self.envs[target.0].parent {
                    target = p;
                } else {
                    break;
                }
            }
        }
        self.envs[target.0].bindings.insert(
            name.to_owned(),
            EnvEntry {
                val: val.clone(),
                is_const: kind == VarKind::Const,
                readonly_silent: false,
            },
        );
        if target == self.global_env && kind == VarKind::Var {
            let g = self.global_obj;
            self.set_prop_raw(g, name, val);
        }
    }

    fn bind_pattern(
        &mut self,
        env: EnvId,
        pat: &BindingPattern,
        val: JsVal,
        kind: Option<VarKind>,
        this_val: &JsVal,
    ) -> Result<(), JsVal> {
        match pat {
            BindingPattern::Ident(name) => {
                if let Some(vk) = kind {
                    self.define_var(env, name, val, vk);
                } else {
                    self.assign_ident(env, name, val)?;
                }
            }
            BindingPattern::Target(target_expr) => match &**target_expr {
                JsExpr::Member { object, prop, .. } => {
                    let obj = self.eval_expr(object, env, this_val)?;
                    self.set_prop(&obj, prop, val)?;
                }
                JsExpr::Index { object, index, .. } => {
                    let obj = self.eval_expr(object, env, this_val)?;
                    let idx = self.eval_expr(index, env, this_val)?;
                    let k = self.val_to_string(&idx);
                    self.set_prop(&obj, &k, val)?;
                }
                _ => return Err(self.throw_str("SyntaxError: Invalid destructuring target")),
            },
            BindingPattern::Array(elems, rest_opt) => {
                let items = self.iterable_to_vec(&val)?;
                for (i, slot) in elems.iter().enumerate() {
                    if let Some((sub_pat, def_opt)) = slot {
                        let mut item_v = items.get(i).cloned().unwrap_or(JsVal::Undefined);
                        if matches!(item_v, JsVal::Undefined)
                            && let Some(def_e) = def_opt
                        {
                            item_v = self.eval_expr(def_e, env, this_val)?;
                        }
                        self.bind_pattern(env, sub_pat, item_v, kind, this_val)?;
                    }
                }
                if let Some(rest_name) = rest_opt {
                    let tail = if items.len() > elems.len() {
                        items[elems.len()..].to_vec()
                    } else {
                        Vec::new()
                    };
                    let arr_id = self.alloc_array(tail);
                    if let Some(vk) = kind {
                        self.define_var(env, rest_name, JsVal::Object(arr_id), vk);
                    } else {
                        self.assign_ident(env, rest_name, JsVal::Object(arr_id))?;
                    }
                }
            }
            BindingPattern::Object(fields, rest) => {
                let mut used_keys: Vec<String> = Vec::with_capacity(fields.len());
                for (key, sub_pat, def_opt) in fields {
                    let k_str = match key {
                        PropKey::Static(s) => s.clone(),
                        PropKey::Computed(ke) => {
                            let kv = self.eval_expr(ke, env, this_val)?;
                            self.val_to_string(&kv)
                        }
                    };
                    used_keys.push(k_str.clone());
                    let mut fv = self.get_prop(&val, &k_str)?;
                    if matches!(fv, JsVal::Undefined)
                        && let Some(def_e) = def_opt
                    {
                        fv = self.eval_expr(def_e, env, this_val)?;
                    }
                    self.bind_pattern(env, sub_pat, fv, kind, this_val)?;
                }
                if let Some(rest_name) = rest {
                    let rest_obj = self.alloc_plain_obj();
                    if let JsVal::Object(oid) = &val {
                        let entries: Vec<(String, JsVal)> = self.heap[oid.0]
                            .props
                            .iter()
                            .filter(|(k, _)| !used_keys.contains(k))
                            .map(|(k, slot)| (k.clone(), slot.value.clone()))
                            .collect();
                        for (k, v) in entries {
                            self.set_prop_raw(rest_obj, &k, v);
                        }
                    }
                    if let Some(vk) = kind {
                        self.define_var(env, rest_name, JsVal::Object(rest_obj), vk);
                    } else {
                        self.assign_ident(env, rest_name, JsVal::Object(rest_obj))?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn lookup_ident(&mut self, env: EnvId, name: &str) -> Result<JsVal, JsVal> {
        let mut cur = Some(env);
        while let Some(eid) = cur {
            if let Some(entry) = self.envs[eid.0].bindings.get(name) {
                return Ok(entry.val.clone());
            }
            cur = self.envs[eid.0].parent;
        }
        // Fallback to global object properties (`window.*`, DOM element IDs per HTML5 spec!)
        let g = JsVal::Object(self.global_obj);
        if self.has_prop_on_chain(self.global_obj, name) {
            return self.get_prop(&g, name);
        }
        if let Some(nid) = self.doc.get_element_by_id(name) {
            return Ok(crate::web_apis::wrap_dom_node(self, nid));
        }
        Err(self.throw_str(format!("ReferenceError: {name} is not defined")))
    }

    fn assign_ident(&mut self, env: EnvId, name: &str, val: JsVal) -> Result<(), JsVal> {
        let mut cur = Some(env);
        while let Some(eid) = cur {
            if let Some(entry) = self.envs[eid.0].bindings.get_mut(name) {
                if entry.readonly_silent {
                    // Per ECMA-262 §13, assigning to a named FunctionExpression identifier in sloppy mode is a silent no-op.
                    return Ok(());
                }
                if entry.is_const {
                    return Err(self.throw_str(format!("TypeError: Assignment to constant '{name}'")));
                }
                entry.val = val.clone();
                if eid == self.global_env {
                    let g = self.global_obj;
                    self.set_prop_raw(g, name, val);
                }
                return Ok(());
            }
            cur = self.envs[eid.0].parent;
        }
        // Unqualified assignment creates global property in sloppy mode
        self.set_global(name, val);
        Ok(())
    }

    fn hoist_declarations(&mut self, stmts: &[JsStmt], env: EnvId) {
        for st in stmts {
            match st {
                JsStmt::FuncDecl(ast) => {
                    if let Some(name) = &ast.name {
                        let fn_val = self.instantiate_user_fn(Rc::clone(ast), env, None, None);
                        self.define_var(env, name, fn_val, VarKind::Var);
                    }
                }
                JsStmt::VarDecl {
                    kind: VarKind::Var,
                    decls,
                } => {
                    for (pat, _) in decls {
                        self.hoist_var_pattern(pat, env);
                    }
                }
                JsStmt::Block(inner) => self.hoist_declarations(inner, env),
                JsStmt::Labeled(_, inner) => {
                    self.hoist_declarations(std::slice::from_ref(inner), env);
                }
                JsStmt::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    self.hoist_declarations(std::slice::from_ref(then_branch), env);
                    if let Some(eb) = else_branch {
                        self.hoist_declarations(std::slice::from_ref(eb), env);
                    }
                }
                JsStmt::While { body, .. } | JsStmt::DoWhile { body, .. } => {
                    self.hoist_declarations(std::slice::from_ref(body), env);
                }
                JsStmt::For { init, body, .. } => {
                    if let Some(init_s) = init {
                        self.hoist_declarations(std::slice::from_ref(init_s), env);
                    }
                    self.hoist_declarations(std::slice::from_ref(body), env);
                }
                JsStmt::ForInOf {
                    var_kind,
                    pattern,
                    body,
                    ..
                } => {
                    if *var_kind == Some(VarKind::Var) {
                        self.hoist_var_pattern(pattern, env);
                    }
                    self.hoist_declarations(std::slice::from_ref(body), env);
                }
                JsStmt::Switch { cases, .. } => {
                    for (_, stmts) in cases {
                        self.hoist_declarations(stmts, env);
                    }
                }
                JsStmt::Try {
                    try_block,
                    catch_block,
                    finally_block,
                    ..
                } => {
                    self.hoist_declarations(try_block, env);
                    if let Some(cb) = catch_block {
                        self.hoist_declarations(cb, env);
                    }
                    if let Some(fb) = finally_block {
                        self.hoist_declarations(fb, env);
                    }
                }
                _ => {}
            }
        }
    }

    fn hoist_var_pattern(&mut self, pat: &BindingPattern, env: EnvId) {
        match pat {
            BindingPattern::Ident(name) => {
                if !self.envs[env.0].bindings.contains_key(name) {
                    self.define_var(env, name, JsVal::Undefined, VarKind::Var);
                }
            }
            BindingPattern::Target(_) => {}
            BindingPattern::Array(elems, rest) => {
                for slot in elems.iter().flatten() {
                    self.hoist_var_pattern(&slot.0, env);
                }
                if let Some(r) = rest
                    && !self.envs[env.0].bindings.contains_key(r)
                {
                    self.define_var(env, r, JsVal::Undefined, VarKind::Var);
                }
            }
            BindingPattern::Object(fields, rest) => {
                for (_, sub, _) in fields {
                    self.hoist_var_pattern(sub, env);
                }
                if let Some(r) = rest
                    && !self.envs[env.0].bindings.contains_key(r)
                {
                    self.define_var(env, r, JsVal::Undefined, VarKind::Var);
                }
            }
        }
    }

    pub fn instantiate_user_fn(
        &mut self,
        ast: Rc<FunctionAst>,
        closure: EnvId,
        lexical_this: Option<JsVal>,
        super_ctor: Option<ObjId>,
    ) -> JsVal {
        let is_arrow = ast.is_arrow;
        let fn_id = self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::User {
                ast,
                closure,
                lexical_this,
                super_ctor,
            }),
        );
        if !is_arrow {
            let proto_obj = self.alloc_plain_obj();
            self.set_prop_raw(proto_obj, "constructor", JsVal::Object(fn_id));
            self.set_prop_raw(fn_id, "prototype", JsVal::Object(proto_obj));
        }
        JsVal::Object(fn_id)
    }

    // --- Property Get / Set / Call ---

    fn has_prop_on_chain(&self, mut obj: ObjId, key: &str) -> bool {
        let mut depth = 0;
        loop {
            if self.heap[obj.0].props.contains_key(key) {
                return true;
            }
            depth += 1;
            if depth > 16 {
                return false;
            }
            let Some(p) = self.heap[obj.0].proto else {
                return false;
            };
            obj = p;
        }
    }

    pub fn get_prop(&mut self, target: &JsVal, key: &str) -> Result<JsVal, JsVal> {
        match target {
            JsVal::Undefined | JsVal::Null => {
                return Err(self.throw_str(format!(
                    "TypeError: Cannot read properties of {} (reading '{key}')",
                    if matches!(target, JsVal::Null) { "null" } else { "undefined" }
                )));
            }
            JsVal::Str(s) => {
                if key == "length" {
                    return Ok(JsVal::Number(s.chars().count() as f64));
                }
                if let Ok(idx) = key.parse::<usize>() {
                    return Ok(s
                        .chars()
                        .nth(idx)
                        .map(|c| JsVal::str(c.to_string()))
                        .unwrap_or(JsVal::Undefined));
                }
                return self.lookup_proto_prop(self.string_proto, target.clone(), key);
            }
            JsVal::Symbol(s) => {
                if key == "description" {
                    let desc = s
                        .strip_prefix("@@global:")
                        .or_else(|| {
                            s.strip_prefix("@@sym:")
                                .and_then(|rest| rest.split_once(':').map(|(_, d)| d))
                        })
                        .or_else(|| s.strip_prefix("@@"))
                        .unwrap_or(s);
                    return Ok(JsVal::str(desc));
                }
                if key == "toString" {
                    let f = self.alloc_native_fn("toString", |_, this, _| {
                        if let JsVal::Symbol(sym) = this {
                            Ok(JsVal::str(format!("Symbol({sym})")))
                        } else {
                            Ok(JsVal::str(""))
                        }
                    });
                    return Ok(JsVal::Object(f));
                }
                return self.lookup_proto_prop(self.object_proto, target.clone(), key);
            }
            JsVal::Number(_) => {
                return self.lookup_proto_prop(self.number_proto, target.clone(), key);
            }
            JsVal::Bool(_) => return Ok(JsVal::Undefined),
            JsVal::Object(oid) => {
                let obj_id = *oid;
                // Exotic object fast paths
                if let ObjectKind::Proxy { target: pt, handler: ph } = self.heap[obj_id.0].kind {
                    if let Ok(JsVal::Object(get_fn)) = self.get_prop(&JsVal::Object(ph), "get")
                        && matches!(self.heap[get_fn.0].kind, ObjectKind::Function(_))
                    {
                        return self.call_function(
                            get_fn,
                            JsVal::Object(ph),
                            &[JsVal::Object(pt), JsVal::str(key), JsVal::Object(obj_id)],
                        );
                    }
                    return self.get_prop(&JsVal::Object(pt), key);
                }
                match &self.heap[obj_id.0].kind {
                    ObjectKind::Array(items) => {
                        if key == "length" {
                            return Ok(JsVal::Number(items.len() as f64));
                        }
                        if let Ok(idx) = key.parse::<usize>() {
                            return Ok(items.get(idx).cloned().unwrap_or(JsVal::Undefined));
                        }
                    }
                    ObjectKind::ArrayBuffer(buf) => {
                        if key == "byteLength" {
                            return Ok(JsVal::Number(buf.borrow().len() as f64));
                        }
                    }
                    ObjectKind::TypedArray {
                        kind,
                        buffer,
                        byte_offset,
                        length,
                    } => {
                        let k = *kind;
                        let off = *byte_offset;
                        let len = *length;
                        match key {
                            "length" => return Ok(JsVal::Number(len as f64)),
                            "byteOffset" => return Ok(JsVal::Number(off as f64)),
                            "byteLength" => {
                                return Ok(JsVal::Number((len * k.bytes_per_element()) as f64));
                            }
                            "BYTES_PER_ELEMENT" => {
                                return Ok(JsVal::Number(k.bytes_per_element() as f64));
                            }
                            "buffer" => {
                                let shared = Rc::clone(buffer);
                                let ab = self.alloc_obj(
                                    Some(self.object_proto),
                                    ObjectKind::ArrayBuffer(shared),
                                );
                                return Ok(JsVal::Object(ab));
                            }
                            _ => {
                                if let Ok(idx) = key.parse::<usize>() {
                                    if idx < len {
                                        let val = k.read_elem(&buffer.borrow(), off, idx);
                                        return Ok(JsVal::Number(val));
                                    }
                                    return Ok(JsVal::Undefined);
                                }
                            }
                        }
                    }
                    ObjectKind::DataView {
                        buffer,
                        byte_offset,
                        byte_length,
                    } => match key {
                        "byteOffset" => return Ok(JsVal::Number(*byte_offset as f64)),
                        "byteLength" => return Ok(JsVal::Number(*byte_length as f64)),
                        "buffer" => {
                            let shared = Rc::clone(buffer);
                            let ab = self.alloc_obj(
                                Some(self.object_proto),
                                ObjectKind::ArrayBuffer(shared),
                            );
                            return Ok(JsVal::Object(ab));
                        }
                        _ => {}
                    },
                    ObjectKind::Map(entries) if key == "size" => {
                        return Ok(JsVal::Number(entries.len() as f64));
                    }
                    ObjectKind::Set(items) if key == "size" => {
                        return Ok(JsVal::Number(items.len() as f64));
                    }
                    ObjectKind::DomNode(nid) => {
                        let node_id = *nid;
                        if let Some(getter) = self.heap[obj_id.0]
                            .props
                            .get(key)
                            .and_then(|s| s.getter)
                        {
                            return self.call_function(getter, target.clone(), &[]);
                        }
                        if let Some(res) = crate::web_apis::get_dom_node_prop(self, node_id, key) {
                            return res;
                        }
                    }
                    ObjectKind::DomStyle(nid) => {
                        let node_id = *nid;
                        return Ok(crate::web_apis::get_dom_style_prop(self, node_id, key));
                    }
                    ObjectKind::TreeWalker(idx) => {
                        let tw_idx = *idx;
                        if let Some(res) =
                            crate::dom_traversal_range::get_tree_walker_prop(self, tw_idx, key)
                        {
                            return res;
                        }
                    }
                    ObjectKind::DomRange(idx) => {
                        let r_idx = *idx;
                        if let Some(res) =
                            crate::dom_traversal_range::get_range_prop(self, r_idx, key)
                        {
                            return res;
                        }
                    }
                    ObjectKind::CssRuleList(snid) => {
                        let style_nid = *snid;
                        return Ok(crate::web_apis::get_css_rule_list_prop(self, style_nid, key));
                    }
                    ObjectKind::Canvas2D(nid) => {
                        let node_id = *nid;
                        if let Some(v) = crate::web_apis::get_canvas2d_prop(self, node_id, key) {
                            return Ok(v);
                        }
                    }
                    ObjectKind::WebGL(nid) => {
                        let node_id = *nid;
                        if let Some(v) = crate::web_apis::get_webgl_prop(self, node_id, key) {
                            return Ok(v);
                        }
                    }
                    ObjectKind::WasmMemory(mem) if key == "buffer" => {
                        let shared = Rc::clone(&mem.data);
                        let ab = self.alloc_obj(
                            Some(self.object_proto),
                            ObjectKind::ArrayBuffer(shared),
                        );
                        return Ok(JsVal::Object(ab));
                    }
                    ObjectKind::WasmGlobal(g) if key == "value" => {
                        return Ok(JsVal::Number(g.value.borrow().to_f64_lossy()));
                    }
                    ObjectKind::Function(f) if key == "length" || key == "name" => {
                        if !self.heap[obj_id.0].props.contains_key(key) {
                            let f_cloned = f.clone();
                            if key == "length" {
                                let arity = match f_cloned {
                                    JsFunction::User { ast, .. } => ast
                                        .params
                                        .iter()
                                        .take_while(|p| !p.is_rest && p.default.is_none())
                                        .count(),
                                    JsFunction::Bound {
                                        target,
                                        bound_args,
                                        ..
                                    } => {
                                        let target_len = self
                                            .get_prop(&JsVal::Object(target), "length")
                                            .map(|v| v.to_u32() as usize)
                                            .unwrap_or(0);
                                        target_len.saturating_sub(bound_args.len())
                                    }
                                    JsFunction::Native { .. } | JsFunction::WasmExport { .. } => 0,
                                };
                                return Ok(JsVal::Number(arity as f64));
                            } else {
                                let fname = match f_cloned {
                                    JsFunction::User { ast, .. } => {
                                        ast.name.clone().unwrap_or_default()
                                    }
                                    JsFunction::Native { name, .. } => name.to_owned(),
                                    JsFunction::Bound { target, .. } => {
                                        let tn = self
                                            .get_prop(&JsVal::Object(target), "name")
                                            .map(|v| self.val_to_string(&v))
                                            .unwrap_or_default();
                                        format!("bound {tn}")
                                    }
                                    JsFunction::WasmExport { export_name, .. } => export_name,
                                };
                                return Ok(JsVal::str(fname));
                            }
                        }
                    }
                    ObjectKind::WasmTable(t) if key == "length" => {
                        return Ok(JsVal::Number(t.elements.borrow().len() as f64));
                    }
                    _ => {}
                }

                if obj_id == self.global_obj {
                    match key {
                        "innerWidth" => return Ok(JsVal::Number(self.viewport_size.0 as f64)),
                        "innerHeight" => return Ok(JsVal::Number(self.viewport_size.1 as f64)),
                        "scrollX" | "pageXOffset" => {
                            return Ok(JsVal::Number(self.scroll_pos.0 as f64));
                        }
                        "scrollY" | "pageYOffset" => {
                            return Ok(JsVal::Number(self.scroll_pos.1 as f64));
                        }
                        _ => {}
                    }
                }

                self.lookup_proto_prop(obj_id, target.clone(), key)
            }
        }
    }

    fn lookup_proto_prop(
        &mut self,
        start_obj: ObjId,
        receiver: JsVal,
        key: &str,
    ) -> Result<JsVal, JsVal> {
        if key == "__proto__" {
            return Ok(self.heap[start_obj.0]
                .proto
                .map(JsVal::Object)
                .unwrap_or(JsVal::Null));
        }
        let mut cur = Some(start_obj);
        let mut depth = 0;
        while let Some(oid) = cur {
            if let Some(slot) = self.heap[oid.0].props.get(key).cloned() {
                if let Some(getter) = slot.getter {
                    return self.call_function(getter, receiver, &[]);
                }
                return Ok(slot.value);
            }
            depth += 1;
            if depth > 20 {
                break;
            }
            cur = self.heap[oid.0].proto;
        }
        Ok(JsVal::Undefined)
    }

    pub fn set_prop(&mut self, target: &JsVal, key: &str, val: JsVal) -> Result<(), JsVal> {
        let JsVal::Object(obj_id) = *target else {
            return Ok(());
        };

        if key == "__proto__" {
            if let JsVal::Object(p) = val {
                self.heap[obj_id.0].proto = Some(p);
            } else if matches!(val, JsVal::Null) {
                self.heap[obj_id.0].proto = None;
            }
            return Ok(());
        }

        // Exotic object property intercepted writes
        if let ObjectKind::Proxy { target: pt, handler: ph } = self.heap[obj_id.0].kind {
            if let Ok(JsVal::Object(set_fn)) = self.get_prop(&JsVal::Object(ph), "set")
                && matches!(self.heap[set_fn.0].kind, ObjectKind::Function(_))
            {
                let _ = self.call_function(
                    set_fn,
                    JsVal::Object(ph),
                    &[JsVal::Object(pt), JsVal::str(key), val, JsVal::Object(obj_id)],
                )?;
                return Ok(());
            }
            return self.set_prop(&JsVal::Object(pt), key, val);
        }
        match self.heap[obj_id.0].kind.clone() {
            ObjectKind::Array(mut items) => {
                if key == "length" {
                    let new_len = (val.to_u32() as usize).min(1_000_000);
                    items.resize(new_len, JsVal::Undefined);
                    self.heap[obj_id.0].array_holes.retain(|&h| h < new_len);
                    self.heap[obj_id.0].kind = ObjectKind::Array(items);
                    return Ok(());
                }
                if let Ok(idx) = key.parse::<usize>() {
                    if idx < 2_000_000 {
                        if idx >= items.len() {
                            let old_len = items.len();
                            items.resize(idx + 1, JsVal::Undefined);
                            for h in old_len..idx {
                                self.heap[obj_id.0].array_holes.push(h);
                            }
                        } else {
                            self.heap[obj_id.0].array_holes.retain(|&h| h != idx);
                        }
                        items[idx] = val;
                        self.heap[obj_id.0].kind = ObjectKind::Array(items);
                        return Ok(());
                    }
                }
            }
            ObjectKind::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } => {
                if let Ok(idx) = key.parse::<usize>() {
                    if idx < length {
                        let num = val.to_number();
                        kind.write_elem(&mut buffer.borrow_mut(), byte_offset, idx, num);
                    }
                    return Ok(());
                }
            }
            ObjectKind::DomNode(nid) => {
                if let Some(setter) = self.heap[obj_id.0]
                    .props
                    .get(key)
                    .and_then(|s| s.setter)
                {
                    let _ = self.call_function(setter, target.clone(), &[val])?;
                    return Ok(());
                }
                if crate::web_apis::set_dom_node_prop(self, nid, key, val.clone())? {
                    return Ok(());
                }
            }
            ObjectKind::DomStyle(nid) => {
                crate::web_apis::set_dom_style_prop(self, nid, key, &val);
                return Ok(());
            }
            ObjectKind::TreeWalker(idx) => {
                if crate::dom_traversal_range::set_tree_walker_prop(self, idx, key, val.clone())? {
                    return Ok(());
                }
            }
            ObjectKind::Canvas2D(nid) => {
                if crate::web_apis::set_canvas2d_prop(self, nid, key, &val) {
                    return Ok(());
                }
            }
            ObjectKind::WasmGlobal(g) if key == "value" => {
                if g.ty.mutable {
                    let n = val.to_number();
                    let wv = match g.ty.val_type {
                        ferrum_wasm::ValType::I32 => ferrum_wasm::WasmVal::I32(n as i32),
                        ferrum_wasm::ValType::I64 => ferrum_wasm::WasmVal::I64(n as i64),
                        ferrum_wasm::ValType::F32 => ferrum_wasm::WasmVal::F32(n as f32),
                        _ => ferrum_wasm::WasmVal::F64(n),
                    };
                    *g.value.borrow_mut() = wv;
                }
                return Ok(());
            }
            _ => {}
        }

        // Check setter on object or prototype chain
        let mut cur = Some(obj_id);
        let mut depth = 0;
        while let Some(oid) = cur {
            if let Some(setter) = self.heap[oid.0].props.get(key).and_then(|s| s.setter) {
                let _ = self.call_function(setter, target.clone(), &[val])?;
                return Ok(());
            }
            depth += 1;
            if depth > 16 {
                break;
            }
            cur = self.heap[oid.0].proto;
        }

        self.set_prop_raw(obj_id, key, val.clone());
        if obj_id == self.global_obj {
            self.envs[self.global_env.0].bindings.insert(
                key.to_owned(),
                EnvEntry {
                    val,
                    is_const: false,
                    readonly_silent: false,
                },
            );
        }
        Ok(())
    }

    pub fn call_function(
        &mut self,
        fn_obj: ObjId,
        this_val: JsVal,
        args: &[JsVal],
    ) -> Result<JsVal, JsVal> {
        if self.call_depth >= 768 {
            return Err(self.throw_str("RangeError: Maximum call stack size exceeded"));
        }
        self.call_depth += 1;
        let result = self.call_function_inner(fn_obj, this_val, args);
        self.call_depth -= 1;
        result
    }

    fn call_function_inner(
        &mut self,
        fn_obj: ObjId,
        this_val: JsVal,
        args: &[JsVal],
    ) -> Result<JsVal, JsVal> {
        if let ObjectKind::Proxy { target: pt, handler: ph } = self.heap[fn_obj.0].kind {
            if let Ok(JsVal::Object(apply_fn)) = self.get_prop(&JsVal::Object(ph), "apply")
                && matches!(self.heap[apply_fn.0].kind, ObjectKind::Function(_))
            {
                let args_arr = self.alloc_array(args.to_vec());
                return self.call_function(
                    apply_fn,
                    JsVal::Object(ph),
                    &[JsVal::Object(pt), this_val, JsVal::Object(args_arr)],
                );
            }
            return self.call_function(pt, this_val, args);
        }
        let ObjectKind::Function(js_fn) = self.heap[fn_obj.0].kind.clone() else {
            return Err(self.throw_str("TypeError: Value is not a function"));
        };

        match js_fn {
            JsFunction::Native { func, .. } => func(self, this_val, args),
            JsFunction::Bound {
                target,
                bound_this,
                mut bound_args,
            } => {
                bound_args.extend_from_slice(args);
                self.call_function(target, bound_this, &bound_args)
            }
            JsFunction::WasmExport {
                instance,
                export_name,
            } => {
                let sig_params = {
                    let inst = instance.borrow();
                    if let Some(&ferrum_wasm::ExportValue::Func(fidx)) =
                        inst.exports.get(&export_name)
                    {
                        inst.func_type(fidx)
                            .map(|ft| ft.params.clone())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                };

                let mut wasm_args = Vec::with_capacity(sig_params.len());
                for (i, pty) in sig_params.iter().enumerate() {
                    let jv = args.get(i).unwrap_or(&JsVal::Undefined);
                    let wv = match pty {
                        ferrum_wasm::ValType::I32 => ferrum_wasm::WasmVal::I32(jv.to_i32()),
                        ferrum_wasm::ValType::I64 => {
                            ferrum_wasm::WasmVal::I64(jv.to_number() as i64)
                        }
                        ferrum_wasm::ValType::F32 => {
                            ferrum_wasm::WasmVal::F32(jv.to_number() as f32)
                        }
                        ferrum_wasm::ValType::F64 => ferrum_wasm::WasmVal::F64(jv.to_number()),
                        _ => ferrum_wasm::WasmVal::Ref(None),
                    };
                    wasm_args.push(wv);
                }

                let res = {
                    let _guard = ActiveRuntimeGuard::enter(self);
                    let mut inst = instance.borrow_mut();
                    inst.call_export(&export_name, &wasm_args, 50_000_000)
                };

                match res {
                    Ok(vals) => {
                        if vals.is_empty() {
                            Ok(JsVal::Undefined)
                        } else if vals.len() == 1 {
                            Ok(JsVal::Number(vals[0].to_f64_lossy()))
                        } else {
                            let arr = vals
                                .into_iter()
                                .map(|v| JsVal::Number(v.to_f64_lossy()))
                                .collect();
                            Ok(JsVal::Object(self.alloc_array(arr)))
                        }
                    }
                    Err(trap) => Err(self.throw_str(format!("RuntimeError: {trap}"))),
                }
            }
            JsFunction::User {
                ast,
                closure,
                lexical_this,
                super_ctor,
            } => {
                let is_strict = matches!(
                    ast.body.first(),
                    Some(JsStmt::Expr(JsExpr::Str(s))) if s == "use strict"
                );
                let effective_this = if let Some(lt) = lexical_this {
                    lt
                } else if !is_strict && this_val.is_nullish() {
                    JsVal::Object(self.global_obj)
                } else {
                    this_val
                };
                let call_env = self.alloc_env(Some(closure), true);

                if !ast.is_arrow {
                    let args_arr = self.alloc_array(args.to_vec());
                    self.define_var(call_env, "arguments", JsVal::Object(args_arr), VarKind::Var);
                }
                if let Some(sc) = super_ctor {
                    self.define_var(call_env, "__super__", JsVal::Object(sc), VarKind::Const);
                }

                for (i, param) in ast.params.iter().enumerate() {
                    if param.is_rest {
                        let rest_slice = if i < args.len() {
                            args[i..].to_vec()
                        } else {
                            Vec::new()
                        };
                        let rest_arr = self.alloc_array(rest_slice);
                        self.bind_pattern(
                            call_env,
                            &param.pattern,
                            JsVal::Object(rest_arr),
                            Some(VarKind::Var),
                            &effective_this,
                        )?;
                        break;
                    }
                    let mut arg_val = args.get(i).cloned().unwrap_or(JsVal::Undefined);
                    if matches!(arg_val, JsVal::Undefined)
                        && let Some(def_expr) = &param.default
                    {
                        arg_val = self.eval_expr(def_expr, call_env, &effective_this)?;
                    }
                    self.bind_pattern(
                        call_env,
                        &param.pattern,
                        arg_val,
                        Some(VarKind::Var),
                        &effective_this,
                    )?;
                }

                if !ast.class_fields.is_empty() {
                    for cf in &ast.class_fields {
                        let k_str = match &cf.key {
                            PropKey::Static(s) => s.clone(),
                            PropKey::Computed(ke) => {
                                let kv = self.eval_expr(ke, call_env, &effective_this)?;
                                self.val_to_string(&kv)
                            }
                        };
                        let v = if let Some(init_e) = &cf.init {
                            self.eval_expr(init_e, call_env, &effective_this)?
                        } else {
                            JsVal::Undefined
                        };
                        let _ = self.set_prop(&effective_this, &k_str, v);
                    }
                }

                self.hoist_declarations(&ast.body, call_env);
                let exec_res = self.exec_stmt_list(&ast.body, call_env, effective_this);

                if ast.is_async {
                    match exec_res {
                        Ok(StmtFlow::Return(v)) => {
                            let p = self.create_promise(PromiseState::Pending);
                            self.settle_promise(p, v, false);
                            Ok(JsVal::Object(p))
                        }
                        Ok(_) => {
                            let p = self.create_promise(PromiseState::Fulfilled(JsVal::Undefined));
                            Ok(JsVal::Object(p))
                        }
                        Err(e) => {
                            let p = self.create_promise(PromiseState::Rejected(e));
                            Ok(JsVal::Object(p))
                        }
                    }
                } else {
                    match exec_res {
                        Ok(StmtFlow::Return(v)) => Ok(v),
                        Ok(_) => Ok(JsVal::Undefined),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }

    // --- Statement & Expression Interpreter ---

    fn exec_stmt_list(
        &mut self,
        stmts: &[JsStmt],
        env: EnvId,
        this_val: JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let mut last = JsVal::Undefined;
        for st in stmts {
            match self.exec_stmt(st, env, &this_val)? {
                StmtFlow::Normal(v) => last = v,
                other => return Ok(other),
            }
        }
        Ok(StmtFlow::Normal(last))
    }

    fn check_budget(&mut self) -> Result<(), JsVal> {
        if self.step_budget == 0 {
            return Err(self.throw_str("RangeError: Script execution budget exceeded"));
        }
        self.step_budget -= 1;
        Ok(())
    }

    fn exec_stmt(
        &mut self,
        stmt: &JsStmt,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        self.check_budget()?;
        match stmt {
            JsStmt::Empty => Ok(StmtFlow::Normal(JsVal::Undefined)),
            JsStmt::Block(list) => {
                let block_env = self.alloc_env(Some(env), false);
                self.exec_stmt_list(list, block_env, this_val.clone())
            }
            JsStmt::Labeled(lbl, inner) => match self.exec_stmt(inner, env, this_val)? {
                StmtFlow::Break(Some(ref l)) if l == lbl => Ok(StmtFlow::Normal(JsVal::Undefined)),
                other => Ok(other),
            },
            JsStmt::VarDecl { kind, decls } => {
                for (pat, init_opt) in decls {
                    if *kind == VarKind::Var && init_opt.is_none() {
                        let mut target = env;
                        while !self.envs[target.0].is_function_scope {
                            if let Some(p) = self.envs[target.0].parent {
                                target = p;
                            } else {
                                break;
                            }
                        }
                        self.hoist_var_pattern(pat, target);
                        continue;
                    }
                    let val = match init_opt {
                        Some(e) => self.eval_expr(e, env, this_val)?,
                        None => JsVal::Undefined,
                    };
                    self.bind_pattern(env, pat, val, Some(*kind), this_val)?;
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::FuncDecl(_) => Ok(StmtFlow::Normal(JsVal::Undefined)),
            JsStmt::ClassDecl { name, expr } => {
                let cls_val = self.eval_expr(expr, env, this_val)?;
                self.define_var(env, name, cls_val, VarKind::Let);
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::Expr(e) => {
                let v = self.eval_expr(e, env, this_val)?;
                Ok(StmtFlow::Normal(v))
            }
            JsStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if self.eval_expr(cond, env, this_val)?.to_bool() {
                    self.exec_stmt(then_branch, env, this_val)
                } else if let Some(eb) = else_branch {
                    self.exec_stmt(eb, env, this_val)
                } else {
                    Ok(StmtFlow::Normal(JsVal::Undefined))
                }
            }
            JsStmt::While { label, cond, body } => {
                while self.eval_expr(cond, env, this_val)?.to_bool() {
                    match self.exec_stmt(body, env, this_val)? {
                        StmtFlow::Normal(_) => {}
                        StmtFlow::Continue(None) => continue,
                        StmtFlow::Continue(Some(ref l)) if Some(l) == label.as_ref() => continue,
                        StmtFlow::Break(None) => break,
                        StmtFlow::Break(Some(ref l)) if Some(l) == label.as_ref() => break,
                        other => return Ok(other),
                    }
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::DoWhile { label, body, cond } => {
                loop {
                    match self.exec_stmt(body, env, this_val)? {
                        StmtFlow::Normal(_) => {}
                        StmtFlow::Continue(None) => {}
                        StmtFlow::Continue(Some(ref l)) if Some(l) == label.as_ref() => {}
                        StmtFlow::Break(None) => break,
                        StmtFlow::Break(Some(ref l)) if Some(l) == label.as_ref() => break,
                        other => return Ok(other),
                    }
                    if !self.eval_expr(cond, env, this_val)?.to_bool() {
                        break;
                    }
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::For {
                label,
                init,
                cond,
                step,
                body,
            } => {
                let loop_env = self.alloc_env(Some(env), false);
                let is_let_init = matches!(
                    init.as_deref(),
                    Some(JsStmt::VarDecl {
                        kind: VarKind::Let,
                        ..
                    })
                );
                if let Some(init_st) = init {
                    let _ = self.exec_stmt(init_st, loop_env, this_val)?;
                }
                loop {
                    if let Some(c) = cond
                        && !self.eval_expr(c, loop_env, this_val)?.to_bool()
                    {
                        break;
                    }
                    let body_env = if is_let_init {
                        let ie = self.alloc_env(Some(env), false);
                        let cloned = self.envs[loop_env.0].bindings.clone();
                        self.envs[ie.0].bindings = cloned;
                        ie
                    } else {
                        loop_env
                    };
                    let flow = self.exec_stmt(body, body_env, this_val)?;
                    if is_let_init {
                        let updated = self.envs[body_env.0].bindings.clone();
                        self.envs[loop_env.0].bindings = updated;
                    }
                    match flow {
                        StmtFlow::Normal(_) => {}
                        StmtFlow::Continue(None) => {}
                        StmtFlow::Continue(Some(ref l)) if Some(l) == label.as_ref() => {}
                        StmtFlow::Break(None) => break,
                        StmtFlow::Break(Some(ref l)) if Some(l) == label.as_ref() => break,
                        other => return Ok(other),
                    }
                    if let Some(st_e) = step {
                        let _ = self.eval_expr(st_e, loop_env, this_val)?;
                    }
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::ForInOf {
                label,
                is_of,
                var_kind,
                pattern,
                iterable,
                body,
            } => {
                let target = self.eval_expr(iterable, env, this_val)?;
                let items = if *is_of {
                    self.iterable_to_vec(&target)?
                } else {
                    self.enumerable_keys(&target)
                        .into_iter()
                        .map(JsVal::str)
                        .collect()
                };

                for item in items {
                    let iter_env = self.alloc_env(Some(env), false);
                    self.bind_pattern(iter_env, pattern, item, *var_kind, this_val)?;
                    match self.exec_stmt(body, iter_env, this_val)? {
                        StmtFlow::Normal(_) => {}
                        StmtFlow::Continue(None) => continue,
                        StmtFlow::Continue(Some(ref l)) if Some(l) == label.as_ref() => continue,
                        StmtFlow::Break(None) => break,
                        StmtFlow::Break(Some(ref l)) if Some(l) == label.as_ref() => break,
                        other => return Ok(other),
                    }
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::Switch {
                discriminant,
                cases,
            } => {
                let disc = self.eval_expr(discriminant, env, this_val)?;
                let sw_env = self.alloc_env(Some(env), false);
                let mut matched_idx = None;
                let mut default_idx = None;

                for (idx, (test_opt, _)) in cases.iter().enumerate() {
                    if let Some(te) = test_opt {
                        let tv = self.eval_expr(te, sw_env, this_val)?;
                        if disc.strict_eq(&tv) {
                            matched_idx = Some(idx);
                            break;
                        }
                    } else {
                        default_idx = Some(idx);
                    }
                }

                if let Some(start_idx) = matched_idx.or(default_idx) {
                    for (_, stmts) in &cases[start_idx..] {
                        match self.exec_stmt_list(stmts, sw_env, this_val.clone())? {
                            StmtFlow::Normal(_) => {}
                            StmtFlow::Break(None) => break,
                            other => return Ok(other),
                        }
                    }
                }
                Ok(StmtFlow::Normal(JsVal::Undefined))
            }
            JsStmt::Return(opt_e) => {
                let v = match opt_e {
                    Some(e) => self.eval_expr(e, env, this_val)?,
                    None => JsVal::Undefined,
                };
                Ok(StmtFlow::Return(v))
            }
            JsStmt::Break(l) => Ok(StmtFlow::Break(l.clone())),
            JsStmt::Continue(l) => Ok(StmtFlow::Continue(l.clone())),
            JsStmt::Throw(e) => {
                let err = self.eval_expr(e, env, this_val)?;
                Err(err)
            }
            JsStmt::Try {
                try_block,
                catch_param,
                catch_block,
                finally_block,
            } => {
                let try_env = self.alloc_env(Some(env), false);
                let mut outcome = self.exec_stmt_list(try_block, try_env, this_val.clone());

                if let Err(err_val) = outcome {
                    if let Some(cb) = catch_block {
                        let catch_env = self.alloc_env(Some(env), false);
                        if let Some(pat) = catch_param {
                            let _ = self.bind_pattern(
                                catch_env,
                                pat,
                                err_val,
                                Some(VarKind::Let),
                                this_val,
                            );
                        }
                        outcome = self.exec_stmt_list(cb, catch_env, this_val.clone());
                    } else {
                        outcome = Err(err_val);
                    }
                }

                if let Some(fb) = finally_block {
                    let fin_env = self.alloc_env(Some(env), false);
                    match self.exec_stmt_list(fb, fin_env, this_val.clone()) {
                        Ok(StmtFlow::Normal(_)) => {}
                        override_flow => return override_flow,
                    }
                }
                outcome
            }
        }
    }

    pub fn eval_expr(
        &mut self,
        expr: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        self.check_budget()?;
        match expr {
            JsExpr::Undefined => Ok(JsVal::Undefined),
            JsExpr::Null => Ok(JsVal::Null),
            JsExpr::Bool(b) => Ok(JsVal::Bool(*b)),
            JsExpr::Number(n) => Ok(JsVal::Number(*n)),
            JsExpr::Str(s) => Ok(JsVal::str(s)),
            JsExpr::Regex { pattern, flags } => Ok(self.create_regex_obj(pattern, flags)),
            JsExpr::This => Ok(this_val.clone()),
            JsExpr::Super => self.lookup_ident(env, "__super__"),
            JsExpr::Ident(name) => self.lookup_ident(env, name),
            JsExpr::Template { parts, exprs } => {
                let mut out = String::new();
                for (i, part) in parts.iter().enumerate() {
                    out.push_str(part);
                    if let Some(e) = exprs.get(i) {
                        let v = self.eval_expr(e, env, this_val)?;
                        out.push_str(&self.val_to_string(&v));
                    }
                }
                Ok(JsVal::str(out))
            }
            JsExpr::TaggedTemplate {
                tag,
                parts,
                raw_parts,
                exprs,
            } => {
                let (fn_val, call_this) = match &**tag {
                    JsExpr::Member {
                        object,
                        prop,
                        optional,
                    } => {
                        let recv = self.eval_expr(object, env, this_val)?;
                        if *optional && recv.is_nullish() {
                            return Ok(JsVal::Undefined);
                        }
                        let f = self.get_prop(&recv, prop)?;
                        (f, recv)
                    }
                    JsExpr::Index {
                        object,
                        index,
                        optional,
                    } => {
                        let recv = self.eval_expr(object, env, this_val)?;
                        if *optional && recv.is_nullish() {
                            return Ok(JsVal::Undefined);
                        }
                        let k_val = self.eval_expr(index, env, this_val)?;
                        let k = self.val_to_string(&k_val);
                        let f = self.get_prop(&recv, &k)?;
                        (f, recv)
                    }
                    other => (self.eval_expr(other, env, this_val)?, JsVal::Undefined),
                };
                let cooked: Vec<JsVal> = parts.iter().map(|s| JsVal::str(s.clone())).collect();
                let raw: Vec<JsVal> = raw_parts.iter().map(|s| JsVal::str(s.clone())).collect();
                let raw_arr = self.alloc_array(raw);
                let strings_arr = self.alloc_array(cooked);
                self.set_prop_raw(strings_arr, "raw", JsVal::Object(raw_arr));
                let mut call_args = Vec::with_capacity(exprs.len() + 1);
                call_args.push(JsVal::Object(strings_arr));
                for e in exprs {
                    call_args.push(self.eval_expr(e, env, this_val)?);
                }
                let JsVal::Object(fn_id) = fn_val else {
                    return Err(self.throw_str("TypeError: Tagged template tag is not a function"));
                };
                self.call_function(fn_id, call_this, &call_args)
            }
            JsExpr::Array(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                let mut holes = Vec::new();
                for el in elems {
                    match el {
                        ArrayElem::Hole => {
                            holes.push(out.len());
                            out.push(JsVal::Undefined);
                        }
                        ArrayElem::Single(e) => out.push(self.eval_expr(e, env, this_val)?),
                        ArrayElem::Spread(e) => {
                            let v = self.eval_expr(e, env, this_val)?;
                            out.extend(self.iterable_to_vec(&v)?);
                        }
                    }
                }
                let arr_id = self.alloc_array(out);
                self.heap[arr_id.0].array_holes = holes;
                Ok(JsVal::Object(arr_id))
            }
            JsExpr::Object(props) => {
                let obj = self.alloc_plain_obj();
                for p in props {
                    match p {
                        PropDef::Spread(se) => {
                            let sv = self.eval_expr(se, env, this_val)?;
                            if let JsVal::Object(sid) = sv {
                                let entries: Vec<(String, PropSlot)> = self.heap[sid.0]
                                    .props
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .collect();
                                for (k, slot) in entries {
                                    self.heap[obj.0].props.insert(k, slot);
                                }
                            }
                        }
                        PropDef::KeyVal { key, val, kind } => {
                            let kstr = match key {
                                PropKey::Static(k) => k.clone(),
                                PropKey::Computed(ke) => {
                                    let kv = self.eval_expr(ke, env, this_val)?;
                                    self.val_to_string(&kv)
                                }
                            };
                            let v = self.eval_expr(val, env, this_val)?;
                            match kind {
                                MethodKind::Method => {
                                    self.set_prop_raw(obj, &kstr, v);
                                }
                                MethodKind::Getter => {
                                    if let JsVal::Object(fn_id) = v {
                                        let slot = self.heap[obj.0]
                                            .props
                                            .entry(kstr)
                                            .or_insert_with(|| PropSlot::data(JsVal::Undefined));
                                        slot.getter = Some(fn_id);
                                    }
                                }
                                MethodKind::Setter => {
                                    if let JsVal::Object(fn_id) = v {
                                        let slot = self.heap[obj.0]
                                            .props
                                            .entry(kstr)
                                            .or_insert_with(|| PropSlot::data(JsVal::Undefined));
                                        slot.setter = Some(fn_id);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(JsVal::Object(obj))
            }
            JsExpr::Function(ast) => {
                let lex_this = if ast.is_arrow {
                    Some(this_val.clone())
                } else {
                    None
                };
                if !ast.is_arrow
                    && let Some(fname) = &ast.name
                {
                    let name_env = self.alloc_env(Some(env), false);
                    let fn_val = self.instantiate_user_fn(Rc::clone(ast), name_env, lex_this, None);
                    self.envs[name_env.0].bindings.insert(
                        fname.clone(),
                        EnvEntry {
                            val: fn_val.clone(),
                            is_const: true,
                            readonly_silent: true,
                        },
                    );
                    Ok(fn_val)
                } else {
                    Ok(self.instantiate_user_fn(Rc::clone(ast), env, lex_this, None))
                }
            }
            JsExpr::Class {
                name,
                super_class,
                constructor,
                methods,
                fields,
                static_blocks,
            } => self.eval_class_expr(
                name.as_deref(),
                super_class.as_deref(),
                constructor.clone(),
                methods,
                fields,
                static_blocks,
                env,
                this_val,
            ),
            JsExpr::Member {
                object,
                prop,
                optional,
            } => {
                if matches!(&**object, JsExpr::Super) {
                    let sup = self.lookup_ident(env, "__super__")?;
                    let sup_proto = self.get_prop(&sup, "prototype").unwrap_or(JsVal::Undefined);
                    if matches!(sup_proto, JsVal::Object(_)) {
                        let v = self.get_prop(&sup_proto, prop)?;
                        if !matches!(v, JsVal::Undefined) {
                            return Ok(v);
                        }
                    }
                    return self.get_prop(&sup, prop);
                }
                let obj = self.eval_expr(object, env, this_val)?;
                if *optional && obj.is_nullish() {
                    return Ok(JsVal::Undefined);
                }
                self.get_prop(&obj, prop)
            }
            JsExpr::Index {
                object,
                index,
                optional,
            } => {
                let obj = self.eval_expr(object, env, this_val)?;
                if *optional && obj.is_nullish() {
                    return Ok(JsVal::Undefined);
                }
                let idx = self.eval_expr(index, env, this_val)?;
                let key = self.val_to_string(&idx);
                self.get_prop(&obj, &key)
            }
            JsExpr::Call {
                callee,
                args,
                optional,
            } => {
                // Preserve receiver `this` for `obj.method(...)`, `super.method(...)`, & `super(...)`!
                let is_super_call = matches!(&**callee, JsExpr::Super);
                let (fn_val, call_this) = match &**callee {
                    JsExpr::Member {
                        object,
                        prop,
                        optional: mem_opt,
                    } => {
                        if matches!(&**object, JsExpr::Super) {
                            let sup = self.lookup_ident(env, "__super__")?;
                            let sup_proto =
                                self.get_prop(&sup, "prototype").unwrap_or(JsVal::Undefined);
                            let f = if matches!(sup_proto, JsVal::Object(_)) {
                                let pv = self.get_prop(&sup_proto, prop)?;
                                if matches!(pv, JsVal::Undefined) {
                                    self.get_prop(&sup, prop)?
                                } else {
                                    pv
                                }
                            } else {
                                self.get_prop(&sup, prop)?
                            };
                            (f, this_val.clone())
                        } else {
                            let recv = self.eval_expr(object, env, this_val)?;
                            if *mem_opt && recv.is_nullish() {
                                return Ok(JsVal::Undefined);
                            }
                            let f = self.get_prop(&recv, prop)?;
                            (f, recv)
                        }
                    }
                    JsExpr::Index {
                        object,
                        index,
                        optional: idx_opt,
                    } => {
                        let recv = self.eval_expr(object, env, this_val)?;
                        if *idx_opt && recv.is_nullish() {
                            return Ok(JsVal::Undefined);
                        }
                        let k_val = self.eval_expr(index, env, this_val)?;
                        let k = self.val_to_string(&k_val);
                        let f = self.get_prop(&recv, &k)?;
                        (f, recv)
                    }
                    JsExpr::Super => {
                        let sup = self.lookup_ident(env, "__super__")?;
                        (sup, this_val.clone())
                    }
                    other => (self.eval_expr(other, env, this_val)?, JsVal::Undefined),
                };

                if *optional && fn_val.is_nullish() {
                    return Ok(JsVal::Undefined);
                }
                let arg_vals = self.eval_arg_list(args, env, this_val)?;
                let JsVal::Object(fn_id) = fn_val else {
                    let hint = match &**callee {
                        JsExpr::Ident(n) => n.clone(),
                        JsExpr::Member { prop, .. } => format!(".{prop}"),
                        _ => String::from("<expr>"),
                    };
                    return Err(self.throw_str(format!("TypeError: {hint} is not a function")));
                };
                if !matches!(
                    self.heap[fn_id.0].kind,
                    ObjectKind::Function(_) | ObjectKind::Proxy { .. }
                ) {
                    let hint = match &**callee {
                        JsExpr::Ident(n) => n.clone(),
                        JsExpr::Member { prop, .. } => format!(".{prop}"),
                        _ => String::from("<expr>"),
                    };
                    return Err(self.throw_str(format!("TypeError: {hint} is not a function")));
                }
                let ret = self.call_function(fn_id, call_this, &arg_vals)?;
                if is_super_call
                    && let (JsVal::Object(this_oid), JsVal::Object(ret_oid)) = (this_val, &ret)
                    && *this_oid != *ret_oid
                {
                    let ret_kind = self.heap[ret_oid.0].kind.clone();
                    if !matches!(ret_kind, ObjectKind::Ordinary) {
                        self.heap[this_oid.0].kind = ret_kind;
                    }
                    let ret_props: Vec<(String, PropSlot)> = self.heap[ret_oid.0]
                        .props
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    for (k, v) in ret_props {
                        self.heap[this_oid.0].props.entry(k).or_insert(v);
                    }
                }
                Ok(ret)
            }
            JsExpr::New { callee, args } => {
                let ctor_val = self.eval_expr(callee, env, this_val)?;
                let arg_vals = self.eval_arg_list(args, env, this_val)?;
                let hint_fn = |expr: &JsExpr| -> String {
                    let e = match expr {
                        JsExpr::Sequence(list) => list.last().unwrap_or(expr),
                        other => other,
                    };
                    match e {
                        JsExpr::Ident(n) => n.clone(),
                        JsExpr::Member { prop, .. } => format!(".{prop}"),
                        JsExpr::Index { .. } => String::from("[index]"),
                        _ => format!("{e:?}").chars().take(60).collect(),
                    }
                };
                let JsVal::Object(ctor_id) = ctor_val else {
                    return Err(self.throw_str(format!(
                        "TypeError: {} is not a constructor",
                        hint_fn(callee)
                    )));
                };
                if !matches!(
                    self.heap[ctor_id.0].kind,
                    ObjectKind::Function(_) | ObjectKind::Proxy { .. }
                ) {
                    return Err(self.throw_str(format!(
                        "TypeError: {} is not a constructor",
                        hint_fn(callee)
                    )));
                }
                self.construct_object(ctor_id, &arg_vals)
            }
            JsExpr::Unary(op, inner) => {
                if *op == JsUnaryOp::Typeof
                    && let JsExpr::Ident(name) = &**inner
                {
                    return match self.lookup_ident(env, name) {
                        Ok(v) => Ok(JsVal::str(v.typeof_str(&self.heap))),
                        Err(_) => Ok(JsVal::str("undefined")),
                    };
                }
                let v = self.eval_expr(inner, env, this_val)?;
                Ok(match op {
                    JsUnaryOp::Plus => JsVal::Number(v.to_number()),
                    JsUnaryOp::Minus => JsVal::Number(-v.to_number()),
                    JsUnaryOp::Not => JsVal::Bool(!v.to_bool()),
                    JsUnaryOp::BitNot => JsVal::Number((!v.to_i32()) as f64),
                    JsUnaryOp::Typeof => JsVal::str(v.typeof_str(&self.heap)),
                    JsUnaryOp::Void => JsVal::Undefined,
                })
            }
            JsExpr::Delete(target) => {
                match &**target {
                    JsExpr::Member { object, prop, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        if let JsVal::Object(oid) = obj {
                            self.heap[oid.0].props.remove(prop);
                        }
                    }
                    JsExpr::Index { object, index, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let idx = self.eval_expr(index, env, this_val)?;
                        let k = self.val_to_string(&idx);
                        if let JsVal::Object(oid) = obj {
                            self.heap[oid.0].props.remove(&k);
                        }
                    }
                    _ => {}
                }
                Ok(JsVal::Bool(true))
            }
            JsExpr::Await(inner) => {
                self.drain_microtasks();
                let v = self.eval_expr(inner, env, this_val)?;
                self.drain_microtasks();
                if let JsVal::Object(pid) = &v
                    && let ObjectKind::Promise { state, .. } = &self.heap[pid.0].kind
                {
                    return match state.clone() {
                        PromiseState::Fulfilled(res) => Ok(res),
                        PromiseState::Rejected(err) => Err(err),
                        PromiseState::Pending => Ok(JsVal::Undefined),
                    };
                }
                Ok(v)
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let (old_v, new_v) = match &**target {
                    JsExpr::Ident(name) => {
                        let old = self.lookup_ident(env, name)?.to_number();
                        let next = old + *delta;
                        self.assign_ident(env, name, JsVal::Number(next))?;
                        (old, next)
                    }
                    JsExpr::Member { object, prop, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let old = self.get_prop(&obj, prop)?.to_number();
                        let next = old + *delta;
                        self.set_prop(&obj, prop, JsVal::Number(next))?;
                        (old, next)
                    }
                    JsExpr::Index { object, index, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let idx = self.eval_expr(index, env, this_val)?;
                        let k = self.val_to_string(&idx);
                        let old = self.get_prop(&obj, &k)?.to_number();
                        let next = old + *delta;
                        self.set_prop(&obj, &k, JsVal::Number(next))?;
                        (old, next)
                    }
                    _ => return Err(self.throw_str("SyntaxError: Invalid update target")),
                };
                Ok(JsVal::Number(if *prefix { new_v } else { old_v }))
            }
            JsExpr::Binary(op, l, r) => match op {
                JsBinOp::And => {
                    let lv = self.eval_expr(l, env, this_val)?;
                    if !lv.to_bool() {
                        Ok(lv)
                    } else {
                        self.eval_expr(r, env, this_val)
                    }
                }
                JsBinOp::Or => {
                    let lv = self.eval_expr(l, env, this_val)?;
                    if lv.to_bool() {
                        Ok(lv)
                    } else {
                        self.eval_expr(r, env, this_val)
                    }
                }
                JsBinOp::Nullish => {
                    let lv = self.eval_expr(l, env, this_val)?;
                    if !lv.is_nullish() {
                        Ok(lv)
                    } else {
                        self.eval_expr(r, env, this_val)
                    }
                }
                _ => {
                    let lv = self.eval_expr(l, env, this_val)?;
                    let rv = self.eval_expr(r, env, this_val)?;
                    self.eval_bin_op(*op, lv, rv)
                }
            },
            JsExpr::Ternary(c, t, f) => {
                if self.eval_expr(c, env, this_val)?.to_bool() {
                    self.eval_expr(t, env, this_val)
                } else {
                    self.eval_expr(f, env, this_val)
                }
            }
            JsExpr::DestructureAssign { pattern, value } => {
                let rhs = self.eval_expr(value, env, this_val)?;
                self.bind_pattern(env, pattern, rhs.clone(), None, this_val)?;
                Ok(rhs)
            }
            JsExpr::Assign { op, target, value } => {
                match &**target {
                    JsExpr::Ident(name) => {
                        let final_v = if *op == JsAssignOp::Assign {
                            self.eval_expr(value, env, this_val)?
                        } else {
                            let cur = self.lookup_ident(env, name)?;
                            self.compute_compound_assign(*op, cur, value, env, this_val)?
                        };
                        self.assign_ident(env, name, final_v.clone())?;
                        Ok(final_v)
                    }
                    JsExpr::Member { object, prop, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let final_v = if *op == JsAssignOp::Assign {
                            self.eval_expr(value, env, this_val)?
                        } else {
                            let cur = self.get_prop(&obj, prop)?;
                            self.compute_compound_assign(*op, cur, value, env, this_val)?
                        };
                        self.set_prop(&obj, prop, final_v.clone())?;
                        Ok(final_v)
                    }
                    JsExpr::Index { object, index, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let idx = self.eval_expr(index, env, this_val)?;
                        let k = self.val_to_string(&idx);
                        let final_v = if *op == JsAssignOp::Assign {
                            self.eval_expr(value, env, this_val)?
                        } else {
                            let cur = self.get_prop(&obj, &k)?;
                            self.compute_compound_assign(*op, cur, value, env, this_val)?
                        };
                        self.set_prop(&obj, &k, final_v.clone())?;
                        Ok(final_v)
                    }
                    _ => Err(self.throw_str("SyntaxError: Invalid assignment target")),
                }
            }
            JsExpr::Sequence(list) => {
                let mut last = JsVal::Undefined;
                for e in list {
                    last = self.eval_expr(e, env, this_val)?;
                }
                Ok(last)
            }
        }
    }

    fn compute_compound_assign(
        &mut self,
        op: JsAssignOp,
        cur: JsVal,
        rhs_expr: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        match op {
            JsAssignOp::And => {
                if !cur.to_bool() {
                    return Ok(cur);
                }
                self.eval_expr(rhs_expr, env, this_val)
            }
            JsAssignOp::Or => {
                if cur.to_bool() {
                    return Ok(cur);
                }
                self.eval_expr(rhs_expr, env, this_val)
            }
            JsAssignOp::Nullish => {
                if !cur.is_nullish() {
                    return Ok(cur);
                }
                self.eval_expr(rhs_expr, env, this_val)
            }
            _ => {
                let rv = self.eval_expr(rhs_expr, env, this_val)?;
                let bop = match op {
                    JsAssignOp::Add => JsBinOp::Add,
                    JsAssignOp::Sub => JsBinOp::Sub,
                    JsAssignOp::Mul => JsBinOp::Mul,
                    JsAssignOp::Div => JsBinOp::Div,
                    JsAssignOp::Rem => JsBinOp::Rem,
                    JsAssignOp::Pow => JsBinOp::Pow,
                    JsAssignOp::BitAnd => JsBinOp::BitAnd,
                    JsAssignOp::BitOr => JsBinOp::BitOr,
                    JsAssignOp::BitXor => JsBinOp::BitXor,
                    JsAssignOp::Shl => JsBinOp::Shl,
                    JsAssignOp::Shr => JsBinOp::Shr,
                    JsAssignOp::UShr => JsBinOp::UShr,
                    _ => JsBinOp::Add,
                };
                self.eval_bin_op(bop, cur, rv)
            }
        }
    }

    fn to_numeric(&mut self, v: &JsVal) -> f64 {
        if let JsVal::Object(oid) = v {
            if let Some(ms) = self.heap[oid.0].props.get("_ms").cloned() {
                return ms.value.to_number();
            }
            if let Ok(JsVal::Object(vo)) = self.get_prop(v, "valueOf")
                && matches!(self.heap[vo.0].kind, ObjectKind::Function(_))
                && let Ok(res) = self.call_function(vo, v.clone(), &[])
                && !matches!(res, JsVal::Object(_))
            {
                return res.to_number();
            }
        }
        v.to_number()
    }

    fn eval_bin_op(&mut self, op: JsBinOp, l: JsVal, r: JsVal) -> Result<JsVal, JsVal> {
        Ok(match op {
            JsBinOp::Add => {
                if matches!(l, JsVal::Str(_) | JsVal::Object(_))
                    || matches!(r, JsVal::Str(_) | JsVal::Object(_))
                {
                    if matches!(l, JsVal::Number(_) | JsVal::Bool(_))
                        && matches!(r, JsVal::Number(_) | JsVal::Bool(_))
                    {
                        JsVal::Number(l.to_number() + r.to_number())
                    } else {
                        let ls = self.val_to_string(&l);
                        let rs = self.val_to_string(&r);
                        JsVal::str(format!("{ls}{rs}"))
                    }
                } else {
                    JsVal::Number(l.to_number() + r.to_number())
                }
            }
            JsBinOp::Sub => JsVal::Number(self.to_numeric(&l) - self.to_numeric(&r)),
            JsBinOp::Mul => JsVal::Number(self.to_numeric(&l) * self.to_numeric(&r)),
            JsBinOp::Div => JsVal::Number(self.to_numeric(&l) / self.to_numeric(&r)),
            JsBinOp::Rem => JsVal::Number(self.to_numeric(&l) % self.to_numeric(&r)),
            JsBinOp::Pow => JsVal::Number(self.to_numeric(&l).powf(self.to_numeric(&r))),
            JsBinOp::BitAnd => JsVal::Number((l.to_i32() & r.to_i32()) as f64),
            JsBinOp::BitOr => JsVal::Number((l.to_i32() | r.to_i32()) as f64),
            JsBinOp::BitXor => JsVal::Number((l.to_i32() ^ r.to_i32()) as f64),
            JsBinOp::Shl => JsVal::Number(l.to_i32().wrapping_shl(r.to_u32() & 31) as f64),
            JsBinOp::Shr => JsVal::Number(l.to_i32().wrapping_shr(r.to_u32() & 31) as f64),
            JsBinOp::UShr => JsVal::Number(l.to_u32().wrapping_shr(r.to_u32() & 31) as f64),
            JsBinOp::Eq => JsVal::Bool(l.loose_eq(&r)),
            JsBinOp::Ne => JsVal::Bool(!l.loose_eq(&r)),
            JsBinOp::StrictEq => JsVal::Bool(l.strict_eq(&r)),
            JsBinOp::StrictNe => JsVal::Bool(!l.strict_eq(&r)),
            JsBinOp::Lt => match (&l, &r) {
                (JsVal::Str(a), JsVal::Str(b)) => JsVal::Bool(a < b),
                _ => JsVal::Bool(self.to_numeric(&l) < self.to_numeric(&r)),
            },
            JsBinOp::Le => match (&l, &r) {
                (JsVal::Str(a), JsVal::Str(b)) => JsVal::Bool(a <= b),
                _ => JsVal::Bool(self.to_numeric(&l) <= self.to_numeric(&r)),
            },
            JsBinOp::Gt => match (&l, &r) {
                (JsVal::Str(a), JsVal::Str(b)) => JsVal::Bool(a > b),
                _ => JsVal::Bool(self.to_numeric(&l) > self.to_numeric(&r)),
            },
            JsBinOp::Ge => match (&l, &r) {
                (JsVal::Str(a), JsVal::Str(b)) => JsVal::Bool(a >= b),
                _ => JsVal::Bool(self.to_numeric(&l) >= self.to_numeric(&r)),
            },
            JsBinOp::In => {
                let key = self.val_to_string(&l);
                let JsVal::Object(oid) = r else {
                    return Err(self.throw_str("TypeError: Cannot use 'in' operator on non-object"));
                };
                let exists = match &self.heap[oid.0].kind {
                    ObjectKind::Array(items) => {
                        key == "length"
                            || key
                                .parse::<usize>()
                                .map(|i| i < items.len() && !self.heap[oid.0].array_holes.contains(&i))
                                .unwrap_or(false)
                            || self.has_prop_on_chain(oid, &key)
                    }
                    ObjectKind::DomStyle(_) => {
                        key == "cssText"
                            || crate::web_apis::is_supported_css_prop(&key)
                            || self.has_prop_on_chain(oid, &key)
                    }
                    _ => self.has_prop_on_chain(oid, &key),
                };
                JsVal::Bool(exists)
            }
            JsBinOp::Instanceof => {
                let (JsVal::Object(mut cur), JsVal::Object(ctor_id)) = (l, r) else {
                    return Ok(JsVal::Bool(false));
                };
                let JsVal::Object(target_proto) = self.get_prop(&JsVal::Object(ctor_id), "prototype")? else {
                    return Ok(JsVal::Bool(false));
                };
                let mut hit = false;
                for _ in 0..20 {
                    if let Some(p) = self.heap[cur.0].proto {
                        if p == target_proto {
                            hit = true;
                            break;
                        }
                        cur = p;
                    } else {
                        break;
                    }
                }
                JsVal::Bool(hit)
            }
            _ => JsVal::Undefined,
        })
    }

    fn eval_arg_list(
        &mut self,
        args: &[ArrayElem],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<Vec<JsVal>, JsVal> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            match a {
                ArrayElem::Single(e) => out.push(self.eval_expr(e, env, this_val)?),
                ArrayElem::Spread(e) => {
                    let v = self.eval_expr(e, env, this_val)?;
                    out.extend(self.iterable_to_vec(&v)?);
                }
                ArrayElem::Hole => out.push(JsVal::Undefined),
            }
        }
        Ok(out)
    }

    pub fn construct_object(&mut self, ctor_id: ObjId, args: &[JsVal]) -> Result<JsVal, JsVal> {
        // Native constructors handle `this == Undefined` or return custom exotic objects directly
        if let ObjectKind::Function(JsFunction::Native { func, .. }) =
            self.heap[ctor_id.0].kind.clone()
        {
            let proto = match self.get_prop(&JsVal::Object(ctor_id), "prototype")? {
                JsVal::Object(p) => p,
                _ => self.object_proto,
            };
            let inst = self.alloc_obj(Some(proto), ObjectKind::Ordinary);
            let ret = func(self, JsVal::Object(inst), args)?;
            return Ok(if matches!(ret, JsVal::Object(_)) {
                ret
            } else {
                JsVal::Object(inst)
            });
        }

        let proto = match self.get_prop(&JsVal::Object(ctor_id), "prototype")? {
            JsVal::Object(p) => p,
            _ => self.object_proto,
        };
        let inst = self.alloc_obj(Some(proto), ObjectKind::Ordinary);
        let ret = self.call_function(ctor_id, JsVal::Object(inst), args)?;
        if matches!(ret, JsVal::Object(_)) {
            Ok(ret)
        } else {
            Ok(JsVal::Object(inst))
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn eval_class_expr(
        &mut self,
        name: Option<&str>,
        super_expr: Option<&JsExpr>,
        ctor_ast: Option<Rc<FunctionAst>>,
        methods: &[ClassMethod],
        fields: &[ClassField],
        static_blocks: &[Vec<JsStmt>],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let (super_ctor, super_proto) = if let Some(se) = super_expr {
            let sv = self.eval_expr(se, env, this_val)?;
            if let JsVal::Object(sc_id) = sv {
                let sp = match self.get_prop(&JsVal::Object(sc_id), "prototype")? {
                    JsVal::Object(pid) => Some(pid),
                    _ => Some(self.object_proto),
                };
                (Some(sc_id), sp)
            } else {
                (None, Some(self.object_proto))
            }
        } else {
            (None, Some(self.object_proto))
        };

        // ECMA-262 §15.7.14: Named class definitions bind their class name in an inner
        // lexical scope visible to the constructor, methods, static fields, and static blocks.
        let class_env = if name.is_some() {
            self.alloc_env(Some(env), false)
        } else {
            env
        };

        let inst_fields: Vec<ClassField> = fields
            .iter()
            .filter(|f| !f.is_static)
            .cloned()
            .collect();

        let effective_ctor = if let Some(c) = ctor_ast {
            if inst_fields.is_empty() {
                c
            } else {
                let mut cloned = (*c).clone();
                cloned.class_fields = inst_fields;
                Rc::new(cloned)
            }
        } else if super_ctor.is_some() {
            // ECMA-262 §15.7.14: default derived class constructor forwards `super(...args)`!
            Rc::new(FunctionAst {
                name: name.map(str::to_owned),
                params: vec![ParamSpec {
                    pattern: BindingPattern::Ident(String::from("__super_args__")),
                    default: None,
                    is_rest: true,
                }],
                body: vec![JsStmt::Expr(JsExpr::Call {
                    callee: Box::new(JsExpr::Super),
                    args: vec![ArrayElem::Spread(JsExpr::Ident(String::from(
                        "__super_args__",
                    )))],
                    optional: false,
                })],
                is_arrow: false,
                is_async: false,
                class_fields: inst_fields,
            })
        } else {
            Rc::new(FunctionAst {
                name: name.map(str::to_owned),
                params: Vec::new(),
                body: Vec::new(),
                is_arrow: false,
                is_async: false,
                class_fields: inst_fields,
            })
        };

        let JsVal::Object(ctor_id) =
            self.instantiate_user_fn(effective_ctor, class_env, None, super_ctor)
        else {
            unreachable!()
        };
        if let Some(cname) = name {
            self.envs[class_env.0].bindings.insert(
                cname.to_owned(),
                EnvEntry {
                    val: JsVal::Object(ctor_id),
                    is_const: true,
                    readonly_silent: false,
                },
            );
        }
        if let Some(sc) = super_ctor {
            // ECMA-262 §15.7.14: Derived constructor inherits static properties from superclass
            self.heap[ctor_id.0].proto = Some(sc);
        }

        let proto_id = match self.get_prop(&JsVal::Object(ctor_id), "prototype")? {
            JsVal::Object(pid) => pid,
            _ => self.alloc_plain_obj(),
        };
        self.heap[proto_id.0].proto = super_proto;

        for m in methods {
            let m_key = match &m.key {
                PropKey::Static(s) => s.clone(),
                PropKey::Computed(ke) => {
                    let kv = self.eval_expr(ke, class_env, this_val)?;
                    self.val_to_string(&kv)
                }
            };
            let JsVal::Object(m_fn) =
                self.instantiate_user_fn(Rc::clone(&m.func), class_env, None, super_ctor)
            else {
                continue;
            };
            let target_obj = if m.is_static { ctor_id } else { proto_id };
            match m.kind {
                MethodKind::Method => self.set_prop_raw(target_obj, &m_key, JsVal::Object(m_fn)),
                MethodKind::Getter => {
                    let slot = self.heap[target_obj.0]
                        .props
                        .entry(m_key)
                        .or_insert_with(|| PropSlot::data(JsVal::Undefined));
                    slot.getter = Some(m_fn);
                }
                MethodKind::Setter => {
                    let slot = self.heap[target_obj.0]
                        .props
                        .entry(m_key)
                        .or_insert_with(|| PropSlot::data(JsVal::Undefined));
                    slot.setter = Some(m_fn);
                }
            }
        }

        // ES2022 static class fields & static initialization blocks
        let ctor_val = JsVal::Object(ctor_id);
        for f in fields.iter().filter(|f| f.is_static) {
            let k_str = match &f.key {
                PropKey::Static(s) => s.clone(),
                PropKey::Computed(ke) => {
                    let kv = self.eval_expr(ke, class_env, &ctor_val)?;
                    self.val_to_string(&kv)
                }
            };
            let v = if let Some(init_e) = &f.init {
                self.eval_expr(init_e, class_env, &ctor_val)?
            } else {
                JsVal::Undefined
            };
            self.set_prop_raw(ctor_id, &k_str, v);
        }
        for block in static_blocks {
            let block_env = self.alloc_env(Some(class_env), true);
            self.hoist_declarations(block, block_env);
            let _ = self.exec_stmt_list(block, block_env, ctor_val.clone())?;
        }

        Ok(JsVal::Object(ctor_id))
    }

    pub fn iterable_to_vec(&mut self, val: &JsVal) -> Result<Vec<JsVal>, JsVal> {
        match val {
            JsVal::Str(s) => Ok(s.chars().map(|c| JsVal::str(c.to_string())).collect()),
            JsVal::Object(oid) => match self.heap[oid.0].kind.clone() {
                ObjectKind::Array(items) => Ok(items),
                ObjectKind::Set(items) => Ok(items),
                ObjectKind::Map(entries) => Ok(entries
                    .into_iter()
                    .map(|(k, v)| JsVal::Object(self.alloc_array(vec![k, v])))
                    .collect()),
                ObjectKind::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                } => {
                    let b = buffer.borrow();
                    Ok((0..length)
                        .map(|i| JsVal::Number(kind.read_elem(&b, byte_offset, i)))
                        .collect())
                }
                _ => {
                    // Check ES6 `[Symbol.iterator]()` protocol first!
                    if let Ok(JsVal::Object(iter_fn)) = self.get_prop(val, "@@iterator")
                        && matches!(self.heap[iter_fn.0].kind, ObjectKind::Function(_))
                    {
                        let iter_obj = self.call_function(iter_fn, val.clone(), &[])?;
                        let mut out = Vec::new();
                        for _ in 0..65536 {
                            let next_fn = self.get_prop(&iter_obj, "next")?;
                            let JsVal::Object(nf_id) = next_fn else {
                                break;
                            };
                            let step = self.call_function(nf_id, iter_obj.clone(), &[])?;
                            if self.get_prop(&step, "done")?.to_bool() {
                                break;
                            }
                            out.push(self.get_prop(&step, "value")?);
                        }
                        return Ok(out);
                    }
                    let len = self.get_prop(val, "length")?.to_u32() as usize;
                    let mut out = Vec::with_capacity(len.min(65536));
                    for i in 0..len.min(65536) {
                        out.push(self.get_prop(val, &i.to_string())?);
                    }
                    Ok(out)
                }
            },
            _ => Err(self.throw_str("TypeError: Value is not iterable")),
        }
    }

    pub fn alloc_iterator(&mut self, items: Vec<JsVal>) -> ObjId {
        let items_arr = self.alloc_array(items);
        let it = self.alloc_plain_obj();
        self.set_prop_raw(it, "__items__", JsVal::Object(items_arr));
        self.set_prop_raw(it, "__idx__", JsVal::Number(0.0));
        self.set_native_method(it, "next", |rt, this, _| {
            let idx = rt.get_prop(&this, "__idx__")?.to_u32() as usize;
            let items_v = rt.get_prop(&this, "__items__")?;
            let res = rt.alloc_plain_obj();
            if let JsVal::Object(arr_id) = items_v
                && let ObjectKind::Array(vec) = &rt.heap[arr_id.0].kind
                && idx < vec.len()
            {
                let v = vec[idx].clone();
                let _ = rt.set_prop(&this, "__idx__", JsVal::Number((idx + 1) as f64));
                rt.set_prop_raw(res, "value", v);
                rt.set_prop_raw(res, "done", JsVal::Bool(false));
            } else {
                rt.set_prop_raw(res, "value", JsVal::Undefined);
                rt.set_prop_raw(res, "done", JsVal::Bool(true));
            }
            Ok(JsVal::Object(res))
        });
        self.set_native_method(it, "@@iterator", |_, this, _| Ok(this));
        it
    }

    pub fn enumerable_keys(&self, val: &JsVal) -> Vec<String> {
        let JsVal::Object(oid) = *val else {
            return Vec::new();
        };
        match &self.heap[oid.0].kind {
            ObjectKind::Array(items) => (0..items.len()).map(|i| i.to_string()).collect(),
            ObjectKind::Function(_) => self.heap[oid.0]
                .props
                .keys()
                .filter(|k| k.as_str() != "prototype" && !k.starts_with("@@"))
                .cloned()
                .collect(),
            _ => self.heap[oid.0]
                .props
                .keys()
                .filter(|k| !k.starts_with("@@"))
                .cloned()
                .collect(),
        }
    }

    pub fn define_own_property_from_desc(
        &mut self,
        target_id: ObjId,
        key: &str,
        desc_id: ObjId,
    ) -> Result<(), JsVal> {
        let desc_val = JsVal::Object(desc_id);
        let has_get = self.has_prop_on_chain(desc_id, "get");
        let has_set = self.has_prop_on_chain(desc_id, "set");
        let has_val = self.has_prop_on_chain(desc_id, "value");
        if has_get || has_set {
            let getter = if has_get {
                match self.get_prop(&desc_val, "get")? {
                    JsVal::Object(g) if matches!(self.heap[g.0].kind, ObjectKind::Function(_)) => {
                        Some(g)
                    }
                    _ => None,
                }
            } else {
                self.heap[target_id.0]
                    .props
                    .get(key)
                    .and_then(|s| s.getter)
            };
            let setter = if has_set {
                match self.get_prop(&desc_val, "set")? {
                    JsVal::Object(s) if matches!(self.heap[s.0].kind, ObjectKind::Function(_)) => {
                        Some(s)
                    }
                    _ => None,
                }
            } else {
                self.heap[target_id.0]
                    .props
                    .get(key)
                    .and_then(|s| s.setter)
            };
            self.heap[target_id.0].props.insert(
                key.to_owned(),
                PropSlot {
                    value: JsVal::Undefined,
                    getter,
                    setter,
                },
            );
        } else if has_val {
            let v = self.get_prop(&desc_val, "value")?;
            self.heap[target_id.0]
                .props
                .insert(key.to_owned(), PropSlot::data(v));
        } else {
            self.heap[target_id.0]
                .props
                .entry(key.to_owned())
                .or_insert_with(|| PropSlot::data(JsVal::Undefined));
        }
        Ok(())
    }

    pub fn create_regex_obj(&mut self, pattern: &str, flags: &str) -> JsVal {
        let obj = self.alloc_obj(
            Some(self.object_proto),
            ObjectKind::Regex {
                pattern: pattern.to_owned(),
                flags: flags.to_owned(),
            },
        );
        self.set_prop_raw(obj, "source", JsVal::str(pattern));
        self.set_prop_raw(obj, "flags", JsVal::str(flags));
        self.set_prop_raw(obj, "global", JsVal::Bool(flags.contains('g')));
        self.set_prop_raw(obj, "ignoreCase", JsVal::Bool(flags.contains('i')));
        self.set_prop_raw(obj, "multiline", JsVal::Bool(flags.contains('m')));
        self.set_prop_raw(obj, "lastIndex", JsVal::Number(0.0));
        self.set_native_method(obj, "test", |rt, this, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            if let JsVal::Object(oid) = this
                && let ObjectKind::Regex { pattern, flags } = rt.heap[oid.0].kind.clone()
            {
                let matched = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                    .ok()
                    .and_then(|re| re.exec(&s, 0))
                    .is_some();
                return Ok(JsVal::Bool(matched));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(obj, "exec", |rt, this, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            if let JsVal::Object(oid) = this
                && let ObjectKind::Regex { pattern, flags } = rt.heap[oid.0].kind.clone()
            {
                let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                    .map_err(|e| rt.throw_str(e))?;
                let start_off = if flags.contains('g') {
                    let li = rt.get_prop(&this, "lastIndex")?.to_u32() as usize;
                    s.char_indices().nth(li).map(|(b, _)| b).unwrap_or(s.len() + 1)
                } else {
                    0
                };
                if start_off <= s.len()
                    && let Some(m) = re.exec(&s, start_off)
                {
                    if flags.contains('g') {
                        let end_chars = s[..m.end_byte].chars().count();
                        rt.set_prop_raw(oid, "lastIndex", JsVal::Number(end_chars as f64));
                    }
                    let elems: Vec<JsVal> = m
                        .captures
                        .into_iter()
                        .map(|c| c.map(JsVal::str).unwrap_or(JsVal::Undefined))
                        .collect();
                    let arr = rt.alloc_array(elems);
                    let idx_chars = s[..m.start_byte].chars().count();
                    rt.set_prop_raw(arr, "index", JsVal::Number(idx_chars as f64));
                    rt.set_prop_raw(arr, "input", JsVal::str(&s));
                    return Ok(JsVal::Object(arr));
                }
                if flags.contains('g') {
                    rt.set_prop_raw(oid, "lastIndex", JsVal::Number(0.0));
                }
            }
            Ok(JsVal::Null)
        });
        JsVal::Object(obj)
    }

    /// Extracts raw bytes from an `ArrayBuffer`, `TypedArray`, or `DataView` (BufferSource).
    pub fn extract_buffer_source(&self, val: &JsVal) -> Option<Vec<u8>> {
        let JsVal::Object(oid) = *val else {
            return None;
        };
        match &self.heap[oid.0].kind {
            ObjectKind::ArrayBuffer(buf) => Some(buf.borrow().clone()),
            ObjectKind::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } => {
                let b = buffer.borrow();
                let byte_len = length * kind.bytes_per_element();
                let end = (*byte_offset + byte_len).min(b.len());
                Some(b[*byte_offset..end].to_vec())
            }
            ObjectKind::DataView {
                buffer,
                byte_offset,
                byte_length,
            } => {
                let b = buffer.borrow();
                let end = (*byte_offset + *byte_length).min(b.len());
                Some(b[*byte_offset..end].to_vec())
            }
            _ => None,
        }
    }

    // ========================================================================
    // Built-in ES6+ Standard Library Installation
    // ========================================================================

    fn install_es_stdlib(&mut self) {
        self.set_global("NaN", JsVal::Number(f64::NAN));
        self.set_global("Infinity", JsVal::Number(f64::INFINITY));
        let g = JsVal::Object(self.global_obj);
        self.set_global("globalThis", g.clone());
        self.set_global("window", g.clone());
        self.set_global("self", g);

        // Global functions
        self.set_global_fn("isNaN", |rt, _, args| {
            let n = args
                .first()
                .map(|v| rt.to_numeric(v))
                .unwrap_or(f64::NAN);
            Ok(JsVal::Bool(n.is_nan()))
        });
        self.set_global_fn("isFinite", |rt, _, args| {
            let n = args
                .first()
                .map(|v| rt.to_numeric(v))
                .unwrap_or(f64::NAN);
            Ok(JsVal::Bool(n.is_finite()))
        });
        let regexp_ctor = self.alloc_native_fn("RegExp", |rt, _, args| {
            let pat = match args.first() {
                None | Some(JsVal::Undefined) => String::new(),
                Some(JsVal::Object(oid)) => match &rt.heap[oid.0].kind {
                    ObjectKind::Regex { pattern, .. } => pattern.clone(),
                    _ => rt.val_to_string(&JsVal::Object(*oid)),
                },
                Some(v) => rt.val_to_string(v),
            };
            let flags = match args.get(1) {
                None | Some(JsVal::Undefined) => String::new(),
                Some(v) => rt.val_to_string(v),
            };
            crate::regexp::CompiledRegex::compile(&pat, &flags).map_err(|e| rt.throw_str(e))?;
            Ok(rt.create_regex_obj(&pat, &flags))
        });
        let regexp_proto = self.alloc_plain_obj();
        self.set_prop_raw(regexp_ctor, "prototype", JsVal::Object(regexp_proto));
        self.set_global("RegExp", JsVal::Object(regexp_ctor));
        let bool_proto = self.alloc_plain_obj();
        let bool_ctor = self.alloc_native_fn("Boolean", |_, _, args| {
            Ok(JsVal::Bool(args.first().map(|v| v.to_bool()).unwrap_or(false)))
        });
        self.set_prop_raw(bool_ctor, "prototype", JsVal::Object(bool_proto));
        self.set_global("Boolean", JsVal::Object(bool_ctor));
        self.set_global_fn("parseFloat", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            Ok(JsVal::Number(parse_js_float_prefix(&s)))
        });
        self.set_global_fn("parseInt", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let radix = args.get(1).map(JsVal::to_i32).unwrap_or(0);
            Ok(JsVal::Number(parse_js_int(&s, radix)))
        });
        self.set_global_fn("Boolean", |_, _, args| {
            Ok(JsVal::Bool(args.first().map(JsVal::to_bool).unwrap_or(false)))
        });
        self.set_global_fn("encodeURI", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let mut out = String::with_capacity(s.len());
            for &b in s.as_bytes() {
                let keep = b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$'
                            | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' | b'#'
                    );
                if keep {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            Ok(JsVal::str(out))
        });
        self.set_global_fn("decodeURI", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let bytes = ferrum_net::url::percent_decode(&s);
            Ok(JsVal::str(String::from_utf8_lossy(&bytes)))
        });
        self.set_global_fn("encodeURIComponent", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            Ok(JsVal::str(
                ferrum_net::url::percent_encode_query(&s).replace('+', "%20"),
            ))
        });
        self.set_global_fn("decodeURIComponent", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let bytes = ferrum_net::url::percent_decode(&s);
            Ok(JsVal::str(String::from_utf8_lossy(&bytes)))
        });
        self.set_global_fn("btoa", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let latin1: Vec<u8> = s.chars().map(|c| c as u8).collect();
            Ok(JsVal::str(ferrum_net::base64::encode(&latin1)))
        });
        self.set_global_fn("atob", |rt, _, args| {
            let s = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            match ferrum_net::base64::decode(&s) {
                Ok(bytes) => {
                    let out: String = bytes.into_iter().map(|b| b as char).collect();
                    Ok(JsVal::str(out))
                }
                Err(e) => Err(rt.throw_str(format!("InvalidCharacterError: {e}"))),
            }
        });
        self.set_global_fn("eval", |rt, _, args| {
            if let Some(csp) = &rt.csp
                && !csp.allows_eval()
            {
                return Err(rt.throw_str(
                    "EvalError: Refused to evaluate a string as JavaScript because 'unsafe-eval' is not allowed by Content-Security-Policy",
                ));
            }
            let code = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let stmts = parse_script(&code).map_err(|e| rt.throw_str(e))?;
            let genv = rt.global_env;
            rt.hoist_declarations(&stmts, genv);
            match rt.exec_stmt_list(&stmts, genv, JsVal::Object(rt.global_obj))? {
                StmtFlow::Normal(v) | StmtFlow::Return(v) => Ok(v),
                _ => Ok(JsVal::Undefined),
            }
        });

        // `Function.prototype.call / apply / bind`
        let fp = self.function_proto;
        self.set_native_method(fp, "call", |rt, this, args| {
            let JsVal::Object(fn_id) = this else {
                return Err(rt.throw_str("TypeError: call on non-function"));
            };
            let recv = args.first().cloned().unwrap_or(JsVal::Undefined);
            let rest = if args.len() > 1 { &args[1..] } else { &[] };
            rt.call_function(fn_id, recv, rest)
        });
        self.set_native_method(fp, "apply", |rt, this, args| {
            let JsVal::Object(fn_id) = this else {
                return Err(rt.throw_str("TypeError: apply on non-function"));
            };
            let recv = args.first().cloned().unwrap_or(JsVal::Undefined);
            let call_args = match args.get(1) {
                Some(v) if !v.is_nullish() => rt.iterable_to_vec(v)?,
                _ => Vec::new(),
            };
            rt.call_function(fn_id, recv, &call_args)
        });
        self.set_native_method(fp, "bind", |rt, this, args| {
            let JsVal::Object(fn_id) = this else {
                return Err(rt.throw_str("TypeError: bind on non-function"));
            };
            let bound_this = args.first().cloned().unwrap_or(JsVal::Undefined);
            let bound_args = if args.len() > 1 {
                args[1..].to_vec()
            } else {
                Vec::new()
            };
            let bid = rt.alloc_obj(
                Some(rt.function_proto),
                ObjectKind::Function(JsFunction::Bound {
                    target: fn_id,
                    bound_this,
                    bound_args,
                }),
            );
            Ok(JsVal::Object(bid))
        });

        // `Object` & `Object.prototype`
        let op = self.object_proto;
        self.set_native_method(op, "toString", |rt, this, _| {
            let tag = match &this {
                JsVal::Undefined => "Undefined",
                JsVal::Null => "Null",
                JsVal::Bool(_) => "Boolean",
                JsVal::Number(_) => "Number",
                JsVal::Str(_) => "String",
                JsVal::Symbol(_) => "Symbol",
                JsVal::Object(oid) => match &rt.heap[oid.0].kind {
                    ObjectKind::Array(_) => "Array",
                    ObjectKind::Function(_) => "Function",
                    ObjectKind::Map(_) => "Map",
                    ObjectKind::Set(_) => "Set",
                    ObjectKind::Promise { .. } => "Promise",
                    ObjectKind::ArrayBuffer(_) => "ArrayBuffer",
                    ObjectKind::DomStyle(_) => "CSSStyleDeclaration",
                    ObjectKind::DomNode(_) => "HTMLElement",
                    _ => {
                        if rt.heap[oid.0].props.contains_key("__regex_source") {
                            "RegExp"
                        } else {
                            "Object"
                        }
                    }
                },
            };
            Ok(JsVal::str(format!("[object {tag}]")))
        });
        self.set_native_method(op, "hasOwnProperty", |rt, this, args| {
            let k = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            if let JsVal::Object(oid) = this {
                if rt.heap[oid.0].props.contains_key(&k) {
                    return Ok(JsVal::Bool(true));
                }
                if let ObjectKind::Array(ref items) = rt.heap[oid.0].kind {
                    if k == "length" {
                        return Ok(JsVal::Bool(true));
                    }
                    if let Ok(idx) = k.parse::<usize>()
                        && idx < items.len()
                        && !rt.heap[oid.0].array_holes.contains(&idx)
                    {
                        return Ok(JsVal::Bool(true));
                    }
                }
                Ok(JsVal::Bool(false))
            } else {
                Ok(JsVal::Bool(false))
            }
        });
        self.set_native_method(op, "propertyIsEnumerable", |rt, this, args| {
            let k = args
                .first()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            if let JsVal::Object(oid) = this {
                if matches!(rt.heap[oid.0].kind, ObjectKind::Function(_)) && k == "prototype" {
                    return Ok(JsVal::Bool(false));
                }
                if rt.heap[oid.0].props.contains_key(&k) {
                    return Ok(JsVal::Bool(true));
                }
                if let ObjectKind::Array(ref items) = rt.heap[oid.0].kind
                    && let Ok(idx) = k.parse::<usize>()
                    && idx < items.len()
                    && !rt.heap[oid.0].array_holes.contains(&idx)
                {
                    return Ok(JsVal::Bool(true));
                }
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(op, "isPrototypeOf", |rt, this, args| {
            let (JsVal::Object(self_id), Some(&JsVal::Object(mut cur_id))) = (this, args.first()) else {
                return Ok(JsVal::Bool(false));
            };
            let mut depth = 0;
            while let Some(p) = rt.heap[cur_id.0].proto {
                if p == self_id {
                    return Ok(JsVal::Bool(true));
                }
                cur_id = p;
                depth += 1;
                if depth > 64 {
                    break;
                }
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(op, "valueOf", |_, this, _| Ok(this));
        self.set_native_method(op, "toLocaleString", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this)))
        });

        let obj_ctor = self.alloc_native_fn("Object", |rt, _, args| {
            if let Some(v @ JsVal::Object(_)) = args.first() {
                Ok(v.clone())
            } else {
                Ok(JsVal::Object(rt.alloc_plain_obj()))
            }
        });
        self.set_prop_raw(obj_ctor, "prototype", JsVal::Object(op));
        self.set_native_method(obj_ctor, "hasOwn", |rt, _, args| {
            let k = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first() {
                if rt.heap[oid.0].props.contains_key(&k) {
                    return Ok(JsVal::Bool(true));
                }
                if let ObjectKind::Array(ref items) = rt.heap[oid.0].kind
                    && (k == "length"
                        || k.parse::<usize>().is_ok_and(|idx| {
                            idx < items.len() && !rt.heap[oid.0].array_holes.contains(&idx)
                        }))
                {
                    return Ok(JsVal::Bool(true));
                }
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(obj_ctor, "getOwnPropertyDescriptors", |rt, _, args| {
            let out = rt.alloc_plain_obj();
            if let Some(JsVal::Object(oid)) = args.first() {
                let entries: Vec<(String, PropSlot)> = rt.heap[oid.0]
                    .props
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                for (k, slot) in entries {
                    let d = rt.alloc_plain_obj();
                    if slot.getter.is_some() || slot.setter.is_some() {
                        rt.set_prop_raw(
                            d,
                            "get",
                            slot.getter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                        );
                        rt.set_prop_raw(
                            d,
                            "set",
                            slot.setter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                        );
                    } else {
                        rt.set_prop_raw(d, "value", slot.value);
                        rt.set_prop_raw(d, "writable", JsVal::Bool(true));
                    }
                    rt.set_prop_raw(d, "enumerable", JsVal::Bool(true));
                    rt.set_prop_raw(d, "configurable", JsVal::Bool(true));
                    rt.set_prop_raw(out, &k, JsVal::Object(d));
                }
            }
            Ok(JsVal::Object(out))
        });
        self.set_native_method(obj_ctor, "keys", |rt, _, args| {
            let keys = args
                .first()
                .map(|v| rt.enumerable_keys(v))
                .unwrap_or_default();
            let arr = keys.into_iter().map(JsVal::str).collect();
            Ok(JsVal::Object(rt.alloc_array(arr)))
        });
        self.set_native_method(obj_ctor, "values", |rt, _, args| {
            let Some(target) = args.first().cloned() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let keys = rt.enumerable_keys(&target);
            let mut vals = Vec::with_capacity(keys.len());
            for k in keys {
                vals.push(rt.get_prop(&target, &k)?);
            }
            Ok(JsVal::Object(rt.alloc_array(vals)))
        });
        self.set_native_method(obj_ctor, "entries", |rt, _, args| {
            let Some(target) = args.first().cloned() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let keys = rt.enumerable_keys(&target);
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                let v = rt.get_prop(&target, &k)?;
                let pair = rt.alloc_array(vec![JsVal::str(k), v]);
                out.push(JsVal::Object(pair));
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(obj_ctor, "assign", |rt, _, args| {
            let dst = args
                .first()
                .cloned()
                .unwrap_or_else(|| JsVal::Object(rt.alloc_plain_obj()));
            for src in args.iter().skip(1) {
                for k in rt.enumerable_keys(src) {
                    let v = rt.get_prop(src, &k)?;
                    rt.set_prop(&dst, &k, v)?;
                }
            }
            Ok(dst)
        });
        self.set_native_method(obj_ctor, "create", |rt, _, args| {
            let proto = match args.first() {
                Some(JsVal::Object(p)) => Some(*p),
                Some(JsVal::Null) => None,
                _ => Some(rt.object_proto),
            };
            let created = rt.alloc_obj(proto, ObjectKind::Ordinary);
            if let Some(JsVal::Object(props_id)) = args.get(1) {
                let keys = rt.enumerable_keys(&JsVal::Object(*props_id));
                for k in keys {
                    if let Ok(JsVal::Object(desc_id)) = rt.get_prop(&JsVal::Object(*props_id), &k) {
                        let _ = rt.define_own_property_from_desc(created, &k, desc_id);
                    }
                }
            }
            Ok(JsVal::Object(created))
        });
        self.set_native_method(obj_ctor, "defineProperty", |rt, _, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let (JsVal::Object(tid), Some(JsVal::Object(desc_id))) = (&target, args.get(2)) {
                rt.define_own_property_from_desc(*tid, &key, *desc_id)?;
            }
            Ok(target)
        });
        self.set_native_method(obj_ctor, "defineProperties", |rt, _, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let (JsVal::Object(tid), Some(JsVal::Object(props_id))) = (&target, args.get(1)) {
                let keys = rt.enumerable_keys(&JsVal::Object(*props_id));
                for k in keys {
                    if let Ok(JsVal::Object(desc_id)) = rt.get_prop(&JsVal::Object(*props_id), &k) {
                        rt.define_own_property_from_desc(*tid, &k, desc_id)?;
                    }
                }
            }
            Ok(target)
        });
        self.set_native_method(obj_ctor, "getOwnPropertyNames", |rt, _, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            let mut out: Vec<JsVal> = Vec::new();
            if let JsVal::Object(oid) = target {
                if let ObjectKind::Array(ref elems) = rt.heap[oid.0].kind {
                    for i in 0..elems.len() {
                        out.push(JsVal::str(i.to_string()));
                    }
                    out.push(JsVal::str("length"));
                }
                let keys: Vec<String> = rt.heap[oid.0].props.keys().cloned().collect();
                for k in keys {
                    out.push(JsVal::str(k));
                }
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(obj_ctor, "getOwnPropertyDescriptor", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first()
                && let Some(slot) = rt.heap[oid.0].props.get(&key).cloned()
            {
                let d = rt.alloc_plain_obj();
                if slot.getter.is_some() || slot.setter.is_some() {
                    rt.set_prop_raw(
                        d,
                        "get",
                        slot.getter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                    );
                    rt.set_prop_raw(
                        d,
                        "set",
                        slot.setter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                    );
                } else {
                    rt.set_prop_raw(d, "value", slot.value);
                    rt.set_prop_raw(d, "writable", JsVal::Bool(true));
                }
                rt.set_prop_raw(d, "enumerable", JsVal::Bool(true));
                rt.set_prop_raw(d, "configurable", JsVal::Bool(true));
                return Ok(JsVal::Object(d));
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(obj_ctor, "getOwnPropertySymbols", |rt, _, args| {
            let mut out = Vec::new();
            if let Some(JsVal::Object(oid)) = args.first() {
                let syms: Vec<String> = rt.heap[oid.0]
                    .props
                    .keys()
                    .filter(|k| k.starts_with("@@"))
                    .cloned()
                    .collect();
                for k in syms {
                    out.push(JsVal::symbol(k));
                }
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(obj_ctor, "freeze", |_, _, args| {
            Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
        });
        self.set_native_method(obj_ctor, "seal", |_, _, args| {
            Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
        });
        self.set_native_method(obj_ctor, "preventExtensions", |_, _, args| {
            Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
        });
        self.set_native_method(obj_ctor, "isFrozen", |_, _, _| Ok(JsVal::Bool(false)));
        self.set_native_method(obj_ctor, "isSealed", |_, _, _| Ok(JsVal::Bool(false)));
        self.set_native_method(obj_ctor, "isExtensible", |_, _, _| Ok(JsVal::Bool(true)));
        self.set_native_method(obj_ctor, "getPrototypeOf", |rt, _, args| {
            if let Some(JsVal::Object(oid)) = args.first() {
                return Ok(rt.heap[oid.0]
                    .proto
                    .map(JsVal::Object)
                    .unwrap_or(JsVal::Null));
            }
            Ok(JsVal::Null)
        });
        self.set_native_method(obj_ctor, "setPrototypeOf", |rt, _, args| {
            if let Some(JsVal::Object(oid)) = args.first() {
                let p = match args.get(1) {
                    Some(JsVal::Object(pid)) => Some(*pid),
                    _ => None,
                };
                rt.heap[oid.0].proto = p;
                return Ok(JsVal::Object(*oid));
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(obj_ctor, "hasOwn", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first() {
                return Ok(JsVal::Bool(rt.heap[oid.0].props.contains_key(&key)));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(obj_ctor, "is", |_, _, args| {
            let a = args.first().cloned().unwrap_or(JsVal::Undefined);
            let b = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let same = match (&a, &b) {
                (JsVal::Number(x), JsVal::Number(y)) => {
                    if x.is_nan() && y.is_nan() {
                        true
                    } else if *x == 0.0 && *y == 0.0 {
                        x.is_sign_positive() == y.is_sign_positive()
                    } else {
                        x == y
                    }
                }
                _ => a.strict_eq(&b),
            };
            Ok(JsVal::Bool(same))
        });
        self.set_native_method(obj_ctor, "fromEntries", |rt, _, args| {
            let out = rt.alloc_plain_obj();
            if let Some(JsVal::Object(oid)) = args.first() {
                let elems = match &rt.heap[oid.0].kind {
                    ObjectKind::Array(v) => v.clone(),
                    _ => Vec::new(),
                };
                for pair in elems {
                    if let JsVal::Object(pid) = pair {
                        let k = rt
                            .get_prop(&JsVal::Object(pid), "0")
                            .map(|v| rt.val_to_string(&v))
                            .unwrap_or_default();
                        let v = rt
                            .get_prop(&JsVal::Object(pid), "1")
                            .unwrap_or(JsVal::Undefined);
                        let _ = rt.set_prop(&JsVal::Object(out), &k, v);
                    }
                }
            }
            Ok(JsVal::Object(out))
        });
        let op = self.object_proto;
        self.set_prop_raw(op, "constructor", JsVal::Object(obj_ctor));
        self.set_global("Object", JsVal::Object(obj_ctor));

        // `Function` constructor
        let fn_ctor = self.alloc_native_fn("Function", |rt, _, args| {
            let body = args
                .last()
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let params: Vec<String> = if args.len() > 1 {
                args[..args.len() - 1]
                    .iter()
                    .map(|v| rt.val_to_string(v))
                    .collect()
            } else {
                Vec::new()
            };
            let src = format!("(function({}) {{ {} }})", params.join(", "), body);
            rt.eval_script(&src).map_err(|e| rt.throw_str(&e))
        });
        let fp = self.function_proto;
        self.set_prop_raw(fn_ctor, "prototype", JsVal::Object(fp));
        self.set_prop_raw(fp, "constructor", JsVal::Object(fn_ctor));
        self.set_global("Function", JsVal::Object(fn_ctor));

        // `Number` & `Number.prototype`
        let np = self.number_proto;
        self.set_native_method(np, "toFixed", |_, this, args| {
            let mut n = this.to_number();
            if n == 0.0 {
                // Per ES spec, (-0.0).toFixed(k) must format as "0.00...", never "-0.00..."
                n = 0.0;
            }
            let digits = args.first().map(JsVal::to_i32).unwrap_or(0).clamp(0, 20) as usize;
            Ok(JsVal::str(format!("{n:.digits$}")))
        });
        self.set_native_method(np, "toExponential", |_, this, args| {
            let mut n = this.to_number();
            if !n.is_finite() {
                return Ok(JsVal::str(format_js_number(n)));
            }
            if n == 0.0 {
                n = 0.0;
            }
            let raw = match args.first() {
                None | Some(JsVal::Undefined) => format!("{n:e}"),
                Some(v) => {
                    let digits = v.to_i32().clamp(0, 20) as usize;
                    format!("{n:.digits$e}")
                }
            };
            let formatted = if let Some((mant, exp)) = raw.split_once('e') {
                if exp.starts_with('-') || exp.starts_with('+') {
                    format!("{mant}e{exp}")
                } else {
                    format!("{mant}e+{exp}")
                }
            } else {
                raw
            };
            Ok(JsVal::str(formatted))
        });
        self.set_native_method(np, "toPrecision", |_, this, args| {
            let n = this.to_number();
            if !n.is_finite() {
                return Ok(JsVal::str(format_js_number(n)));
            }
            match args.first() {
                None | Some(JsVal::Undefined) => Ok(JsVal::str(format_js_number(n))),
                Some(v) => {
                    let p = v.to_i32().clamp(1, 21) as usize;
                    let mut x = n;
                    if x == 0.0 {
                        x = 0.0;
                    }
                    let frac = p.saturating_sub(1);
                    let raw = format!("{x:.frac$e}");
                    if let Some((mant, exp_str)) = raw.split_once('e')
                        && let Ok(e) = exp_str.parse::<i32>()
                    {
                        if e < -6 || e >= p as i32 {
                            let sign = if e >= 0 { "+" } else { "" };
                            return Ok(JsVal::str(format!("{mant}e{sign}{e}")));
                        }
                        let dec = ((p as i32) - 1 - e).max(0) as usize;
                        return Ok(JsVal::str(format!("{x:.dec$}")));
                    }
                    Ok(JsVal::str(format_js_number(x)))
                }
            }
        });
        self.set_native_method(np, "toString", |_, this, args| {
            let n = this.to_number();
            let radix = args.first().map(JsVal::to_i32).unwrap_or(10);
            if radix == 16 && n.is_finite() {
                Ok(JsVal::str(format!("{:x}", n as i64)))
            } else {
                Ok(JsVal::str(format_js_number(n)))
            }
        });
        let num_ctor = self.alloc_native_fn("Number", |_, _, args| {
            Ok(JsVal::Number(args.first().map(JsVal::to_number).unwrap_or(0.0)))
        });
        self.set_prop_raw(num_ctor, "prototype", JsVal::Object(np));
        self.set_prop_raw(np, "constructor", JsVal::Object(num_ctor));
        self.set_prop_raw(num_ctor, "MAX_SAFE_INTEGER", JsVal::Number(9007199254740991.0));
        self.set_prop_raw(num_ctor, "MIN_SAFE_INTEGER", JsVal::Number(-9007199254740991.0));
        self.set_prop_raw(num_ctor, "EPSILON", JsVal::Number(f64::EPSILON));
        self.set_prop_raw(num_ctor, "MAX_VALUE", JsVal::Number(f64::MAX));
        self.set_prop_raw(num_ctor, "MIN_VALUE", JsVal::Number(5e-324));
        self.set_prop_raw(num_ctor, "POSITIVE_INFINITY", JsVal::Number(f64::INFINITY));
        self.set_prop_raw(num_ctor, "NEGATIVE_INFINITY", JsVal::Number(f64::NEG_INFINITY));
        self.set_prop_raw(num_ctor, "NaN", JsVal::Number(f64::NAN));
        self.set_native_method(num_ctor, "isNaN", |_, _, args| {
            Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Number(n)) if n.is_nan())))
        });
        self.set_native_method(num_ctor, "isFinite", |_, _, args| {
            Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Number(n)) if n.is_finite())))
        });
        self.set_native_method(num_ctor, "isInteger", |_, _, args| {
            Ok(JsVal::Bool(matches!(args.first(), Some(JsVal::Number(n)) if n.is_finite() && n.fract() == 0.0)))
        });
        self.set_native_method(num_ctor, "isSafeInteger", |_, _, args| {
            Ok(JsVal::Bool(matches!(
                args.first(),
                Some(JsVal::Number(n)) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0
            )))
        });
        self.set_native_method(num_ctor, "parseInt", |rt, _, args| {
            let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let radix = args.get(1).map(|v| v.to_i32()).unwrap_or(0);
            Ok(JsVal::Number(parse_js_int(&s, radix)))
        });
        self.set_native_method(num_ctor, "parseFloat", |rt, _, args| {
            let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Number(s.trim().parse::<f64>().unwrap_or(f64::NAN)))
        });
        self.set_global("Number", JsVal::Object(num_ctor));

        // ES2020 `BigInt`
        let bigint_ctor = self.alloc_native_fn("BigInt", |rt, _, args| {
            let n = match args.first() {
                Some(JsVal::Number(v)) => v.trunc(),
                Some(JsVal::Bool(b)) => if *b { 1.0 } else { 0.0 },
                Some(v) => {
                    let s = rt.val_to_string(v);
                    let st = s.trim();
                    if let Some(hex) = st.strip_prefix("0x").or_else(|| st.strip_prefix("0X")) {
                        u64::from_str_radix(hex, 16).map(|u| u as f64).unwrap_or(0.0)
                    } else {
                        st.parse::<f64>().unwrap_or(0.0).trunc()
                    }
                }
                None => 0.0,
            };
            Ok(JsVal::Number(n))
        });
        self.set_native_method(bigint_ctor, "asIntN", |_, _, args| {
            let bits = args.first().map(|v| v.to_u32().clamp(0, 64)).unwrap_or(64);
            let n = args.get(1).map(|v| v.to_number() as i64).unwrap_or(0);
            if bits == 0 || bits >= 64 {
                return Ok(JsVal::Number(n as f64));
            }
            let shift = 64 - bits;
            Ok(JsVal::Number(((n << shift) >> shift) as f64))
        });
        self.set_native_method(bigint_ctor, "asUintN", |_, _, args| {
            let bits = args.first().map(|v| v.to_u32().clamp(0, 64)).unwrap_or(64);
            let n = args.get(1).map(|v| v.to_number() as u64).unwrap_or(0);
            let mask = if bits >= 64 { u64::MAX } else { (1u64 << bits).wrapping_sub(1) };
            Ok(JsVal::Number((n & mask) as f64))
        });
        let bigint_proto = self.alloc_plain_obj();
        self.set_prop_raw(bigint_ctor, "prototype", JsVal::Object(bigint_proto));
        self.set_global("BigInt", JsVal::Object(bigint_ctor));

        // `Array` & `Array.prototype`
        self.install_array_builtins();
        // `String` & `String.prototype`
        self.install_string_builtins();
        // `Math`, `JSON`, `Date`, `Error`
        self.install_math_json_date_errors();
        // `Promise`, `Map`, `Set`
        self.install_promise_map_set();
        // `ArrayBuffer`, `DataView`, `TypedArray`s, `TextEncoder`, `TextDecoder`
        self.install_binary_and_typed_arrays();
    }

    fn install_array_builtins(&mut self) {
        let ap = self.array_proto;
        self.set_native_method(ap, "push", |rt, this, args| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
            {
                items.extend_from_slice(args);
                return Ok(JsVal::Number(items.len() as f64));
            }
            Ok(JsVal::Number(0.0))
        });
        self.set_native_method(ap, "pop", |rt, this, _| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
            {
                return Ok(items.pop().unwrap_or(JsVal::Undefined));
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(ap, "shift", |rt, this, _| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
                && !items.is_empty()
            {
                return Ok(items.remove(0));
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(ap, "unshift", |rt, this, args| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
            {
                let mut next = args.to_vec();
                next.append(items);
                *items = next;
                return Ok(JsVal::Number(items.len() as f64));
            }
            Ok(JsVal::Number(0.0))
        });
        self.set_native_method(ap, "join", |rt, this, args| {
            let sep = match args.first() {
                Some(JsVal::Undefined) | None => String::from(","),
                Some(v) => rt.val_to_string(v),
            };
            let items = rt.iterable_to_vec(&this)?;
            let parts: Vec<String> = items
                .iter()
                .map(|x| if x.is_nullish() { String::new() } else { rt.val_to_string(x) })
                .collect();
            Ok(JsVal::str(parts.join(&sep)))
        });
        self.set_native_method(ap, "slice", |rt, this, args| {
            let items = rt.iterable_to_vec(&this)?;
            let len = items.len() as i32;
            let start = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let end = resolve_rel_idx(
                args.get(1)
                    .filter(|v| !matches!(v, JsVal::Undefined))
                    .map(JsVal::to_i32)
                    .unwrap_or(len),
                len,
            );
            let slice = if end > start {
                items[start..end].to_vec()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_array(slice)))
        });
        self.set_native_method(ap, "splice", |rt, this, args| {
            let JsVal::Object(oid) = this else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let ObjectKind::Array(mut items) = rt.heap[oid.0].kind.clone() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let len = items.len() as i32;
            let start = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let del_count = args
                .get(1)
                .map(|v| v.to_i32().max(0) as usize)
                .unwrap_or(items.len().saturating_sub(start))
                .min(items.len().saturating_sub(start));
            let insert = if args.len() > 2 { &args[2..] } else { &[] };
            let removed: Vec<JsVal> = items
                .splice(start..start + del_count, insert.iter().cloned())
                .collect();
            rt.heap[oid.0].kind = ObjectKind::Array(items);
            Ok(JsVal::Object(rt.alloc_array(removed)))
        });
        self.set_native_method(ap, "concat", |rt, this, args| {
            let mut out = rt.iterable_to_vec(&this)?;
            for a in args {
                if let JsVal::Object(oid) = a
                    && matches!(rt.heap[oid.0].kind, ObjectKind::Array(_))
                {
                    out.extend(rt.iterable_to_vec(a)?);
                } else {
                    out.push(a.clone());
                }
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(ap, "reverse", |rt, this, _| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
            {
                items.reverse();
            }
            Ok(this)
        });
        self.set_native_method(ap, "includes", |rt, this, args| {
            let needle = args.first().cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&this)?;
            Ok(JsVal::Bool(items.iter().any(|x| x.strict_eq(&needle))))
        });
        self.set_native_method(ap, "indexOf", |rt, this, args| {
            let needle = args.first().cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&this)?;
            let len = items.len() as i32;
            let mut from = args.get(1).map(JsVal::to_i32).unwrap_or(0);
            if from < 0 {
                from = (len + from).max(0);
            }
            let pos = if (from as usize) < items.len() {
                items[from as usize..]
                    .iter()
                    .position(|x| x.strict_eq(&needle))
                    .map(|i| (from as usize + i) as f64)
                    .unwrap_or(-1.0)
            } else {
                -1.0
            };
            Ok(JsVal::Number(pos))
        });
        self.set_native_method(ap, "lastIndexOf", |rt, this, args| {
            let needle = args.first().cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&this)?;
            if items.is_empty() {
                return Ok(JsVal::Number(-1.0));
            }
            let len = items.len() as i32;
            let mut from = match args.get(1) {
                Some(v) if !matches!(v, JsVal::Undefined) => v.to_i32(),
                _ => len - 1,
            };
            if from < 0 {
                from += len;
            }
            if from < 0 {
                return Ok(JsVal::Number(-1.0));
            }
            let end = (from as usize).min(items.len() - 1);
            for i in (0..=end).rev() {
                if items[i].strict_eq(&needle) {
                    return Ok(JsVal::Number(i as f64));
                }
            }
            Ok(JsVal::Number(-1.0))
        });
        self.set_native_method(ap, "forEach", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Undefined);
            };
            let items = rt.iterable_to_vec(&this)?;
            for (i, item) in items.into_iter().enumerate() {
                rt.call_function(cb, JsVal::Undefined, &[item, JsVal::Number(i as f64), this.clone()])?;
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(ap, "map", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&this)?;
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.into_iter().enumerate() {
                out.push(rt.call_function(
                    cb,
                    this_arg.clone(),
                    &[item, JsVal::Number(i as f64), this.clone()],
                )?);
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(ap, "flat", |rt, this, args| {
            fn flatten_into(rt: &JsRuntime, val: JsVal, depth: usize, out: &mut Vec<JsVal>) {
                if depth > 0
                    && let JsVal::Object(oid) = val
                    && let ObjectKind::Array(ref items) = rt.heap[oid.0].kind
                {
                    let cloned = items.clone();
                    for item in cloned {
                        flatten_into(rt, item, depth - 1, out);
                    }
                    return;
                }
                out.push(val);
            }
            let depth = match args.first() {
                None | Some(JsVal::Undefined) => 1usize,
                Some(v) => {
                    let n = v.to_number();
                    if n.is_infinite() && n > 0.0 {
                        64
                    } else if n > 0.0 {
                        (n as usize).min(64)
                    } else {
                        0
                    }
                }
            };
            let items = rt.iterable_to_vec(&this)?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                flatten_into(rt, item, depth, &mut out);
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(ap, "flatMap", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let items = rt.iterable_to_vec(&this)?;
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.into_iter().enumerate() {
                let mapped = rt.call_function(
                    cb,
                    this_arg.clone(),
                    &[item, JsVal::Number(i as f64), this.clone()],
                )?;
                if let JsVal::Object(oid) = mapped
                    && let ObjectKind::Array(ref inner) = rt.heap[oid.0].kind
                {
                    out.extend(inner.iter().cloned());
                } else {
                    out.push(mapped);
                }
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(ap, "filter", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let items = rt.iterable_to_vec(&this)?;
            let mut out = Vec::new();
            for (i, item) in items.into_iter().enumerate() {
                if rt
                    .call_function(
                        cb,
                        JsVal::Undefined,
                        &[item.clone(), JsVal::Number(i as f64), this.clone()],
                    )?
                    .to_bool()
                {
                    out.push(item);
                }
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(ap, "find", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Undefined);
            };
            let items = rt.iterable_to_vec(&this)?;
            for (i, item) in items.into_iter().enumerate() {
                if rt
                    .call_function(
                        cb,
                        JsVal::Undefined,
                        &[item.clone(), JsVal::Number(i as f64), this.clone()],
                    )?
                    .to_bool()
                {
                    return Ok(item);
                }
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(ap, "some", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Bool(false));
            };
            let items = rt.iterable_to_vec(&this)?;
            for (i, item) in items.into_iter().enumerate() {
                if rt
                    .call_function(cb, JsVal::Undefined, &[item, JsVal::Number(i as f64)])?
                    .to_bool()
                {
                    return Ok(JsVal::Bool(true));
                }
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(ap, "every", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Bool(true));
            };
            let items = rt.iterable_to_vec(&this)?;
            for (i, item) in items.into_iter().enumerate() {
                if !rt
                    .call_function(cb, JsVal::Undefined, &[item, JsVal::Number(i as f64)])?
                    .to_bool()
                {
                    return Ok(JsVal::Bool(false));
                }
            }
            Ok(JsVal::Bool(true))
        });
        self.set_native_method(ap, "reduce", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Undefined);
            };
            let items = rt.iterable_to_vec(&this)?;
            let mut iter = items.into_iter().enumerate();
            let mut acc = if let Some(init) = args.get(1) {
                init.clone()
            } else if let Some((_, first)) = iter.next() {
                first
            } else {
                return Ok(JsVal::Undefined);
            };
            for (i, item) in iter {
                acc = rt.call_function(
                    cb,
                    JsVal::Undefined,
                    &[acc, item, JsVal::Number(i as f64), this.clone()],
                )?;
            }
            Ok(acc)
        });
        self.set_native_method(ap, "fill", |rt, this, args| {
            let val = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Array(items) = &mut rt.heap[oid.0].kind
            {
                items.fill(val);
            }
            Ok(this)
        });
        self.set_native_method(ap, "sort", |rt, this, args| {
            let JsVal::Object(oid) = this else {
                return Ok(this);
            };
            let ObjectKind::Array(mut items) = rt.heap[oid.0].kind.clone() else {
                return Ok(this);
            };
            if let Some(&JsVal::Object(cmp_fn)) = args.first() {
                // Insertion sort supporting fallible JS comparator
                for i in 1..items.len() {
                    let mut j = i;
                    while j > 0 {
                        let ord = rt
                            .call_function(
                                cmp_fn,
                                JsVal::Undefined,
                                &[items[j - 1].clone(), items[j].clone()],
                            )?
                            .to_number();
                        if ord > 0.0 {
                            items.swap(j - 1, j);
                            j -= 1;
                        } else {
                            break;
                        }
                    }
                }
            } else {
                let mut pairs: Vec<(String, JsVal)> = items
                    .into_iter()
                    .map(|v| (rt.val_to_string(&v), v))
                    .collect();
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                items = pairs.into_iter().map(|(_, v)| v).collect();
            }
            rt.heap[oid.0].kind = ObjectKind::Array(items);
            Ok(this)
        });

        let arr_ctor = self.alloc_native_fn("Array", |rt, _, args| {
            let items = if args.len() == 1
                && let JsVal::Number(n) = args[0]
            {
                vec![JsVal::Undefined; (n.max(0.0) as usize).min(1_000_000)]
            } else {
                args.to_vec()
            };
            Ok(JsVal::Object(rt.alloc_array(items)))
        });
        self.set_prop_raw(arr_ctor, "prototype", JsVal::Object(ap));
        self.set_native_method(arr_ctor, "isArray", |rt, _, args| {
            let is_arr = matches!(
                args.first(),
                Some(JsVal::Object(oid)) if matches!(rt.heap[oid.0].kind, ObjectKind::Array(_))
            );
            Ok(JsVal::Bool(is_arr))
        });
        self.set_native_method(arr_ctor, "from", |rt, _, args| {
            let Some(src) = args.first() else {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            };
            let mut items = rt.iterable_to_vec(src)?;
            if let Some(&JsVal::Object(map_fn)) = args.get(1) {
                let mut mapped = Vec::with_capacity(items.len());
                for (i, v) in items.into_iter().enumerate() {
                    mapped.push(rt.call_function(
                        map_fn,
                        JsVal::Undefined,
                        &[v, JsVal::Number(i as f64)],
                    )?);
                }
                items = mapped;
            }
            Ok(JsVal::Object(rt.alloc_array(items)))
        });
        self.set_native_method(self.array_proto, "at", |rt, this, args| {
            let items = rt.iterable_to_vec(&this).unwrap_or_default();
            let mut idx = args.first().map(JsVal::to_i32).unwrap_or(0);
            if idx < 0 {
                idx += items.len() as i32;
            }
            Ok(if idx >= 0 && (idx as usize) < items.len() {
                items[idx as usize].clone()
            } else {
                JsVal::Undefined
            })
        });
        self.set_native_method(self.array_proto, "toReversed", |rt, this, _| {
            let mut items = rt.iterable_to_vec(&this).unwrap_or_default();
            items.reverse();
            Ok(JsVal::Object(rt.alloc_array(items)))
        });
        self.set_native_method(self.array_proto, "entries", |rt, this, _| {
            let items = rt.iterable_to_vec(&this).unwrap_or_default();
            let pairs: Vec<JsVal> = items
                .into_iter()
                .enumerate()
                .map(|(i, v)| JsVal::Object(rt.alloc_array(vec![JsVal::Number(i as f64), v])))
                .collect();
            Ok(JsVal::Object(rt.alloc_iterator(pairs)))
        });
        self.set_native_method(self.array_proto, "keys", |rt, this, _| {
            let len = rt.get_prop(&this, "length").map(|v| v.to_u32()).unwrap_or(0);
            let keys: Vec<JsVal> = (0..len).map(|i| JsVal::Number(i as f64)).collect();
            Ok(JsVal::Object(rt.alloc_iterator(keys)))
        });
        self.set_native_method(self.array_proto, "values", |rt, this, _| {
            let items = rt.iterable_to_vec(&this).unwrap_or_default();
            Ok(JsVal::Object(rt.alloc_iterator(items)))
        });
        self.set_native_method(self.array_proto, "@@iterator", |rt, this, _| {
            let items = rt.iterable_to_vec(&this).unwrap_or_default();
            Ok(JsVal::Object(rt.alloc_iterator(items)))
        });
        self.set_prop_raw(self.array_proto, "constructor", JsVal::Object(arr_ctor));
        self.set_global("Array", JsVal::Object(arr_ctor));
    }

    fn install_string_builtins(&mut self) {
        let sp = self.string_proto;
        self.set_native_method(sp, "toLowerCase", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this).to_lowercase()))
        });
        self.set_native_method(sp, "toUpperCase", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this).to_uppercase()))
        });
        self.set_native_method(sp, "trim", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this).trim()))
        });
        self.set_native_method(sp, "concat", |rt, this, args| {
            let mut s = rt.val_to_string(&this);
            for a in args {
                s.push_str(&rt.val_to_string(a));
            }
            Ok(JsVal::str(s))
        });
        self.set_native_method(sp, "includes", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let sub = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Bool(s.contains(&sub)))
        });
        self.set_native_method(sp, "startsWith", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let sub = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Bool(s.starts_with(&sub)))
        });
        self.set_native_method(sp, "endsWith", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let sub = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Bool(s.ends_with(&sub)))
        });
        self.set_native_method(sp, "indexOf", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let sub = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let char_len = s.chars().count();
            let from = args.get(1).map(JsVal::to_i32).unwrap_or(0).max(0) as usize;
            if from > char_len {
                return Ok(JsVal::Number(-1.0));
            }
            let start_byte = s
                .char_indices()
                .nth(from)
                .map(|(b, _)| b)
                .unwrap_or(s.len());
            let pos = s[start_byte..]
                .find(&sub)
                .map(|b| (from + s[start_byte..start_byte + b].chars().count()) as f64)
                .unwrap_or(-1.0);
            Ok(JsVal::Number(pos))
        });
        self.set_native_method(sp, "lastIndexOf", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let sub = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            let char_len = s.chars().count();
            let from = match args.get(1) {
                Some(v) if !matches!(v, JsVal::Undefined) => {
                    let n = v.to_number();
                    if n.is_nan() {
                        char_len
                    } else if n < 0.0 {
                        0
                    } else {
                        (n as usize).min(char_len)
                    }
                }
                _ => char_len,
            };
            let sub_chars = sub.chars().count();
            if sub_chars == 0 {
                return Ok(JsVal::Number(from as f64));
            }
            let end_char = (from + sub_chars).min(char_len);
            let end_byte = s
                .char_indices()
                .nth(end_char)
                .map(|(b, _)| b)
                .unwrap_or(s.len());
            let pos = s[..end_byte]
                .rfind(&sub)
                .map(|b| s[..b].chars().count() as f64)
                .unwrap_or(-1.0);
            Ok(JsVal::Number(pos))
        });
        self.set_native_method(sp, "charAt", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let idx = args.first().map(JsVal::to_i32).unwrap_or(0);
            if idx < 0 {
                return Ok(JsVal::str(""));
            }
            Ok(JsVal::str(
                s.chars()
                    .nth(idx as usize)
                    .map(|c| c.to_string())
                    .unwrap_or_default(),
            ))
        });
        self.set_native_method(sp, "charCodeAt", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let idx = args.first().map(JsVal::to_i32).unwrap_or(0);
            if idx < 0 {
                return Ok(JsVal::Number(f64::NAN));
            }
            Ok(JsVal::Number(
                s.chars()
                    .nth(idx as usize)
                    .map(|c| (c as u32) as f64)
                    .unwrap_or(f64::NAN),
            ))
        });
        self.set_native_method(sp, "codePointAt", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let idx = args.first().map(JsVal::to_i32).unwrap_or(0);
            if idx < 0 {
                return Ok(JsVal::Undefined);
            }
            Ok(s.chars()
                .nth(idx as usize)
                .map(|c| JsVal::Number((c as u32) as f64))
                .unwrap_or(JsVal::Undefined))
        });
        self.set_native_method(sp, "at", |rt, this, args| {
            let chars: Vec<char> = rt.val_to_string(&this).chars().collect();
            let mut idx = args.first().map(JsVal::to_i32).unwrap_or(0);
            if idx < 0 {
                idx += chars.len() as i32;
            }
            Ok(if idx >= 0 && (idx as usize) < chars.len() {
                JsVal::str(chars[idx as usize].to_string())
            } else {
                JsVal::Undefined
            })
        });
        self.set_native_method(sp, "normalize", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this)))
        });
        self.set_native_method(sp, "trimStart", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this).trim_start().to_owned()))
        });
        self.set_native_method(sp, "trimEnd", |rt, this, _| {
            Ok(JsVal::str(rt.val_to_string(&this).trim_end().to_owned()))
        });
        self.set_native_method(sp, "localeCompare", |rt, this, args| {
            let a = rt.val_to_string(&this);
            let b = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::Number(a.cmp(&b) as i32 as f64))
        });
        self.set_native_method(sp, "padEnd", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let target_len = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
            let fill = args
                .get(1)
                .filter(|v| !matches!(v, JsVal::Undefined))
                .map(|v| rt.val_to_string(v))
                .unwrap_or_else(|| String::from(" "));
            let cur_len = s.chars().count();
            if cur_len >= target_len || fill.is_empty() {
                return Ok(JsVal::str(s));
            }
            let needed = target_len - cur_len;
            let suffix: String = fill.chars().cycle().take(needed).collect();
            Ok(JsVal::str(format!("{s}{suffix}")))
        });
        self.set_native_method(sp, "slice", |rt, this, args| {
            let chars: Vec<char> = rt.val_to_string(&this).chars().collect();
            let len = chars.len() as i32;
            let start = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let end = resolve_rel_idx(
                args.get(1)
                    .filter(|v| !matches!(v, JsVal::Undefined))
                    .map(JsVal::to_i32)
                    .unwrap_or(len),
                len,
            );
            let sub: String = if end > start {
                chars[start..end].iter().collect()
            } else {
                String::new()
            };
            Ok(JsVal::str(sub))
        });
        self.set_native_method(sp, "substring", |rt, this, args| {
            let chars: Vec<char> = rt.val_to_string(&this).chars().collect();
            let len = chars.len();
            let a = (args.first().map(JsVal::to_i32).unwrap_or(0).max(0) as usize).min(len);
            let b = args
                .get(1)
                .filter(|v| !matches!(v, JsVal::Undefined))
                .map(|v| (v.to_i32().max(0) as usize).min(len))
                .unwrap_or(len);
            let (s, e) = if a <= b { (a, b) } else { (b, a) };
            let out: String = chars[s..e].iter().collect();
            Ok(JsVal::str(out))
        });
        self.set_native_method(sp, "split", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let limit = match args.get(1) {
                Some(JsVal::Undefined) | None => usize::MAX,
                Some(v) => v.to_u32() as usize,
            };
            if limit == 0 {
                return Ok(JsVal::Object(rt.alloc_array(Vec::new())));
            }
            let mut parts: Vec<JsVal> = match args.first() {
                None | Some(JsVal::Undefined) => vec![JsVal::str(s)],
                Some(JsVal::Object(oid))
                    if matches!(rt.heap[oid.0].kind, ObjectKind::Regex { .. }) =>
                {
                    let ObjectKind::Regex { pattern, flags } = rt.heap[oid.0].kind.clone() else {
                        unreachable!()
                    };
                    let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                        .map_err(|e| rt.throw_str(e))?;
                    let mut out: Vec<JsVal> = Vec::new();
                    let mut last_end = 0usize;
                    let mut search_pos = 0usize;
                    while out.len() < limit {
                        let Some(m) = re.exec(&s, search_pos) else {
                            break;
                        };
                        if m.start_byte == m.end_byte && m.end_byte == last_end {
                            if search_pos >= s.len() {
                                break;
                            }
                            let next_ch = s[search_pos..].chars().next().unwrap().len_utf8();
                            search_pos += next_ch;
                            continue;
                        }
                        out.push(JsVal::str(&s[last_end..m.start_byte]));
                        if out.len() >= limit {
                            break;
                        }
                        for cap in m.captures.into_iter().skip(1) {
                            if out.len() >= limit {
                                break;
                            }
                            out.push(match cap {
                                Some(c) => JsVal::str(c),
                                None => JsVal::Undefined,
                            });
                        }
                        last_end = m.end_byte;
                        search_pos = m.end_byte;
                        if m.start_byte == m.end_byte {
                            if search_pos >= s.len() {
                                break;
                            }
                            search_pos += s[search_pos..].chars().next().unwrap().len_utf8();
                        }
                    }
                    if out.len() < limit {
                        out.push(JsVal::str(&s[last_end..]));
                    }
                    out
                }
                Some(sep_val) => {
                    let sep = rt.val_to_string(sep_val);
                    if sep.is_empty() {
                        s.chars().take(limit).map(|c| JsVal::str(c.to_string())).collect()
                    } else {
                        s.split(&sep).take(limit).map(JsVal::str).collect()
                    }
                }
            };
            parts.truncate(limit);
            Ok(JsVal::Object(rt.alloc_array(parts)))
        });
        self.set_native_method(sp, "substr", |rt, this, args| {
            let chars: Vec<char> = rt.val_to_string(&this).chars().collect();
            let total = chars.len() as i32;
            let raw_start = args.first().map(JsVal::to_i32).unwrap_or(0);
            let start = if raw_start < 0 {
                (total + raw_start).max(0) as usize
            } else {
                raw_start.min(total) as usize
            };
            let take = match args.get(1) {
                Some(v) if !matches!(v, JsVal::Undefined) => v.to_i32().max(0) as usize,
                _ => chars.len().saturating_sub(start),
            };
            let end = (start + take).min(chars.len());
            Ok(JsVal::str(chars[start..end].iter().collect::<String>()))
        });
        self.set_native_method(sp, "match", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let (pattern, flags) = match args.first() {
                Some(JsVal::Object(oid)) => match &rt.heap[oid.0].kind {
                    ObjectKind::Regex { pattern, flags } => (pattern.clone(), flags.clone()),
                    _ => (rt.val_to_string(&JsVal::Object(*oid)), String::new()),
                },
                Some(v) if !matches!(v, JsVal::Undefined) => (rt.val_to_string(v), String::new()),
                _ => (String::new(), String::new()),
            };
            let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                .map_err(|e| rt.throw_str(e))?;
            if flags.contains('g') {
                let all = re.find_all(&s);
                if all.is_empty() {
                    Ok(JsVal::Null)
                } else {
                    let vals = all
                        .into_iter()
                        .map(|m| JsVal::str(&s[m.start_byte..m.end_byte]))
                        .collect();
                    Ok(JsVal::Object(rt.alloc_array(vals)))
                }
            } else if let Some(m) = re.exec(&s, 0) {
                let elems: Vec<JsVal> = m
                    .captures
                    .into_iter()
                    .map(|c| c.map(JsVal::str).unwrap_or(JsVal::Undefined))
                    .collect();
                let arr = rt.alloc_array(elems);
                let idx_chars = s[..m.start_byte].chars().count();
                rt.set_prop_raw(arr, "index", JsVal::Number(idx_chars as f64));
                rt.set_prop_raw(arr, "input", JsVal::str(&s));
                Ok(JsVal::Object(arr))
            } else {
                Ok(JsVal::Null)
            }
        });
        self.set_native_method(sp, "matchAll", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let (pattern, flags) = match args.first() {
                Some(JsVal::Object(oid)) => match &rt.heap[oid.0].kind {
                    ObjectKind::Regex { pattern, flags } => {
                        if !flags.contains('g') {
                            return Err(rt.throw_str(
                                "TypeError: String.prototype.matchAll called with a non-global RegExp argument",
                            ));
                        }
                        (pattern.clone(), flags.clone())
                    }
                    _ => (rt.val_to_string(&JsVal::Object(*oid)), String::from("g")),
                },
                Some(v) if !matches!(v, JsVal::Undefined) => (rt.val_to_string(v), String::from("g")),
                _ => (String::new(), String::from("g")),
            };
            let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                .map_err(|e| rt.throw_str(e))?;
            let matches: Vec<JsVal> = re
                .find_all(&s)
                .into_iter()
                .map(|m| {
                    let elems: Vec<JsVal> = m
                        .captures
                        .into_iter()
                        .map(|c| c.map(JsVal::str).unwrap_or(JsVal::Undefined))
                        .collect();
                    let arr = rt.alloc_array(elems);
                    let idx_chars = s[..m.start_byte].chars().count();
                    rt.set_prop_raw(arr, "index", JsVal::Number(idx_chars as f64));
                    rt.set_prop_raw(arr, "input", JsVal::str(&s));
                    JsVal::Object(arr)
                })
                .collect();
            Ok(JsVal::Object(rt.alloc_array(matches)))
        });
        self.set_native_method(sp, "search", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let (pattern, flags) = match args.first() {
                Some(JsVal::Object(oid)) => match &rt.heap[oid.0].kind {
                    ObjectKind::Regex { pattern, flags } => (pattern.clone(), flags.clone()),
                    _ => (rt.val_to_string(&JsVal::Object(*oid)), String::new()),
                },
                Some(v) if !matches!(v, JsVal::Undefined) => (rt.val_to_string(v), String::new()),
                _ => (String::new(), String::new()),
            };
            let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                .map_err(|e| rt.throw_str(e))?;
            let idx = re
                .exec(&s, 0)
                .map(|m| s[..m.start_byte].chars().count() as f64)
                .unwrap_or(-1.0);
            Ok(JsVal::Number(idx))
        });
        self.set_native_method(sp, "replace", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let replacer_fn = match args.get(1) {
                Some(JsVal::Object(fid))
                    if matches!(rt.heap[fid.0].kind, ObjectKind::Function(_)) =>
                {
                    Some(*fid)
                }
                _ => None,
            };
            if let Some(JsVal::Object(oid)) = args.first()
                && let ObjectKind::Regex { pattern, flags } = rt.heap[oid.0].kind.clone()
            {
                let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                    .map_err(|e| rt.throw_str(e))?;
                if let Some(fid) = replacer_fn {
                    let matches = if flags.contains('g') {
                        re.find_all(&s)
                    } else {
                        re.exec(&s, 0).into_iter().collect()
                    };
                    let mut out = String::with_capacity(s.len());
                    let mut last = 0usize;
                    for m in matches {
                        out.push_str(&s[last..m.start_byte]);
                        let mut cb_args: Vec<JsVal> = Vec::with_capacity(m.captures.len() + 2);
                        for cap in m.captures {
                            cb_args.push(match cap {
                                Some(c) => JsVal::str(c),
                                None => JsVal::Undefined,
                            });
                        }
                        let char_off = s[..m.start_byte].chars().count();
                        cb_args.push(JsVal::Number(char_off as f64));
                        cb_args.push(JsVal::str(&s));
                        let rep_v = rt.call_function(fid, JsVal::Undefined, &cb_args)?;
                        out.push_str(&rt.val_to_string(&rep_v));
                        last = m.end_byte;
                    }
                    out.push_str(&s[last..]);
                    return Ok(JsVal::str(out));
                }
                let rep = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
                return Ok(JsVal::str(re.replace(&s, &rep, flags.contains('g'))));
            }
            let pat = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(fid) = replacer_fn {
                if let Some(byte_pos) = s.find(&pat) {
                    let char_off = s[..byte_pos].chars().count();
                    let rep_v = rt.call_function(
                        fid,
                        JsVal::Undefined,
                        &[JsVal::str(&pat), JsVal::Number(char_off as f64), JsVal::str(&s)],
                    )?;
                    let rep_s = rt.val_to_string(&rep_v);
                    let mut out = String::with_capacity(s.len() + rep_s.len());
                    out.push_str(&s[..byte_pos]);
                    out.push_str(&rep_s);
                    out.push_str(&s[byte_pos + pat.len()..]);
                    return Ok(JsVal::str(out));
                }
                return Ok(JsVal::str(s));
            }
            let rep = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::str(s.replacen(&pat, &rep, 1)))
        });
        self.set_native_method(sp, "replaceAll", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let replacer_fn = match args.get(1) {
                Some(JsVal::Object(fid))
                    if matches!(rt.heap[fid.0].kind, ObjectKind::Function(_)) =>
                {
                    Some(*fid)
                }
                _ => None,
            };
            if let Some(JsVal::Object(oid)) = args.first()
                && let ObjectKind::Regex { pattern, flags } = rt.heap[oid.0].kind.clone()
            {
                let re = crate::regexp::CompiledRegex::compile(&pattern, &flags)
                    .map_err(|e| rt.throw_str(e))?;
                if let Some(fid) = replacer_fn {
                    let matches = re.find_all(&s);
                    let mut out = String::with_capacity(s.len());
                    let mut last = 0usize;
                    for m in matches {
                        out.push_str(&s[last..m.start_byte]);
                        let mut cb_args: Vec<JsVal> = Vec::with_capacity(m.captures.len() + 2);
                        for cap in m.captures {
                            cb_args.push(match cap {
                                Some(c) => JsVal::str(c),
                                None => JsVal::Undefined,
                            });
                        }
                        cb_args.push(JsVal::Number(s[..m.start_byte].chars().count() as f64));
                        cb_args.push(JsVal::str(&s));
                        let rep_v = rt.call_function(fid, JsVal::Undefined, &cb_args)?;
                        out.push_str(&rt.val_to_string(&rep_v));
                        last = m.end_byte;
                    }
                    out.push_str(&s[last..]);
                    return Ok(JsVal::str(out));
                }
                let rep = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
                return Ok(JsVal::str(re.replace(&s, &rep, true)));
            }
            let pat = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(fid) = replacer_fn {
                if pat.is_empty() {
                    return Ok(JsVal::str(s));
                }
                let mut out = String::with_capacity(s.len());
                let mut last = 0usize;
                for (byte_pos, _) in s.match_indices(&pat) {
                    out.push_str(&s[last..byte_pos]);
                    let char_off = s[..byte_pos].chars().count();
                    let rep_v = rt.call_function(
                        fid,
                        JsVal::Undefined,
                        &[JsVal::str(&pat), JsVal::Number(char_off as f64), JsVal::str(&s)],
                    )?;
                    out.push_str(&rt.val_to_string(&rep_v));
                    last = byte_pos + pat.len();
                }
                out.push_str(&s[last..]);
                return Ok(JsVal::str(out));
            }
            let rep = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::str(s.replace(&pat, &rep)))
        });
        self.set_native_method(sp, "repeat", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let n = (args.first().map(JsVal::to_i32).unwrap_or(0).max(0) as usize).min(65536);
            Ok(JsVal::str(s.repeat(n)))
        });
        self.set_native_method(sp, "padStart", |rt, this, args| {
            let s = rt.val_to_string(&this);
            let target_len = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
            let fill = args
                .get(1)
                .map(|v| rt.val_to_string(v))
                .filter(|f| !f.is_empty())
                .unwrap_or_else(|| String::from(" "));
            let cur_len = s.chars().count();
            if cur_len >= target_len {
                return Ok(JsVal::str(s));
            }
            let needed = target_len - cur_len;
            let prefix: String = fill.chars().cycle().take(needed).collect();
            Ok(JsVal::str(format!("{prefix}{s}")))
        });

        let str_ctor = self.alloc_native_fn("String", |rt, _, args| {
            Ok(JsVal::str(
                args.first().map(|v| rt.val_to_string(v)).unwrap_or_default(),
            ))
        });
        self.set_prop_raw(str_ctor, "prototype", JsVal::Object(sp));
        self.set_prop_raw(sp, "constructor", JsVal::Object(str_ctor));
        self.set_native_method(str_ctor, "fromCharCode", |_, _, args| {
            let mut s = String::with_capacity(args.len());
            for a in args {
                if let Some(c) = char::from_u32(a.to_u32() & 0xFFFF) {
                    s.push(c);
                }
            }
            Ok(JsVal::str(s))
        });
        self.set_native_method(str_ctor, "fromCodePoint", |_, _, args| {
            let mut s = String::with_capacity(args.len());
            for a in args {
                if let Some(c) = char::from_u32(a.to_u32()) {
                    s.push(c);
                }
            }
            Ok(JsVal::str(s))
        });
        self.set_native_method(str_ctor, "raw", |rt, _, args| {
            let Some(template) = args.first() else {
                return Err(rt.throw_str("TypeError: Cannot convert undefined or null to object"));
            };
            let raw_val = rt.get_prop(template, "raw")?;
            let raw_len = rt.get_prop(&raw_val, "length")?.to_u32() as usize;
            let mut out = String::new();
            for i in 0..raw_len {
                let seg = rt.get_prop(&raw_val, &i.to_string())?;
                out.push_str(&rt.val_to_string(&seg));
                if i + 1 < raw_len
                    && let Some(sub) = args.get(i + 1)
                {
                    out.push_str(&rt.val_to_string(sub));
                }
            }
            Ok(JsVal::str(out))
        });
        self.set_global("String", JsVal::Object(str_ctor));
    }

    fn install_math_json_date_errors(&mut self) {
        // `Math`
        let math = self.alloc_plain_obj();
        self.set_prop_raw(math, "PI", JsVal::Number(std::f64::consts::PI));
        self.set_prop_raw(math, "TAU", JsVal::Number(std::f64::consts::TAU));
        self.set_prop_raw(math, "E", JsVal::Number(std::f64::consts::E));
        self.set_prop_raw(math, "SQRT2", JsVal::Number(std::f64::consts::SQRT_2));
        self.set_prop_raw(math, "LN2", JsVal::Number(std::f64::consts::LN_2));
        self.set_prop_raw(math, "LN10", JsVal::Number(std::f64::consts::LN_10));

        for (name, f) in [
            ("abs", f64::abs as fn(f64) -> f64),
            ("floor", f64::floor),
            ("ceil", f64::ceil),
            ("round", |x: f64| (x + 0.5).floor()),
            ("trunc", f64::trunc),
            ("sqrt", f64::sqrt),
            ("cbrt", f64::cbrt),
            ("sin", f64::sin),
            ("cos", f64::cos),
            ("tan", f64::tan),
            ("asin", f64::asin),
            ("acos", f64::acos),
            ("atan", f64::atan),
            ("exp", f64::exp),
            ("log", f64::ln),
            ("log2", f64::log2),
            ("log10", f64::log10),
            ("fround", |x: f64| (x as f32) as f64),
            ("sign", |x: f64| {
                if x.is_nan() {
                    f64::NAN
                } else if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }),
        ] {
            let fn_id = self.alloc_obj(
                Some(self.function_proto),
                ObjectKind::Function(JsFunction::Native {
                    name,
                    func: match name {
                        "abs" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).abs())),
                        "floor" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).floor())),
                        "ceil" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).ceil())),
                        "round" => |_, _, a| Ok(JsVal::Number((a.first().map(JsVal::to_number).unwrap_or(f64::NAN) + 0.5).floor())),
                        "trunc" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).trunc())),
                        "sqrt" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).sqrt())),
                        "cbrt" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).cbrt())),
                        "sin" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).sin())),
                        "cos" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).cos())),
                        "tan" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).tan())),
                        "asin" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).asin())),
                        "acos" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).acos())),
                        "atan" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).atan())),
                        "exp" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).exp())),
                        "log" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).ln())),
                        "log2" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).log2())),
                        "log10" => |_, _, a| Ok(JsVal::Number(a.first().map(JsVal::to_number).unwrap_or(f64::NAN).log10())),
                        "fround" => |_, _, a| Ok(JsVal::Number((a.first().map(JsVal::to_number).unwrap_or(f64::NAN) as f32) as f64)),
                        _ => |_, _, a| {
                            let x = a.first().map(JsVal::to_number).unwrap_or(f64::NAN);
                            Ok(JsVal::Number(if x.is_nan() { f64::NAN } else if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 }))
                        },
                    },
                }),
            );
            let _ = f;
            self.set_prop_raw(math, name, JsVal::Object(fn_id));
        }

        self.set_native_method(math, "atan2", |_, _, args| {
            let y = args.first().map(JsVal::to_number).unwrap_or(0.0);
            let x = args.get(1).map(JsVal::to_number).unwrap_or(0.0);
            Ok(JsVal::Number(y.atan2(x)))
        });
        self.set_native_method(math, "pow", |_, _, args| {
            let x = args.first().map(JsVal::to_number).unwrap_or(0.0);
            let y = args.get(1).map(JsVal::to_number).unwrap_or(0.0);
            Ok(JsVal::Number(x.powf(y)))
        });
        self.set_native_method(math, "hypot", |_, _, args| {
            let sum: f64 = args.iter().map(|v| v.to_number().powi(2)).sum();
            Ok(JsVal::Number(sum.sqrt()))
        });
        self.set_native_method(math, "imul", |_, _, args| {
            let a = args.first().map(JsVal::to_i32).unwrap_or(0);
            let b = args.get(1).map(JsVal::to_i32).unwrap_or(0);
            Ok(JsVal::Number(a.wrapping_mul(b) as f64))
        });
        self.set_native_method(math, "min", |_, _, args| {
            let mut m = f64::INFINITY;
            for a in args {
                let v = a.to_number();
                if v.is_nan() {
                    return Ok(JsVal::Number(f64::NAN));
                }
                if v < m {
                    m = v;
                }
            }
            Ok(JsVal::Number(m))
        });
        self.set_native_method(math, "max", |_, _, args| {
            let mut m = f64::NEG_INFINITY;
            for a in args {
                let v = a.to_number();
                if v.is_nan() {
                    return Ok(JsVal::Number(f64::NAN));
                }
                if v > m {
                    m = v;
                }
            }
            Ok(JsVal::Number(m))
        });
        self.set_native_method(math, "random", |rt, _, _| Ok(JsVal::Number(rt.next_random())));
        self.set_global("Math", JsVal::Object(math));

        // `JSON`
        let json = self.alloc_plain_obj();
        self.set_native_method(json, "stringify", |rt, _, args| {
            let Some(v) = args.first() else {
                return Ok(JsVal::Undefined);
            };
            Ok(JsVal::str(json_stringify_val(rt, v, 0)))
        });
        self.set_native_method(json, "parse", |rt, _, args| {
            let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            json_parse_str(rt, &s)
        });
        self.set_global("JSON", JsVal::Object(json));

        // `Date`
        let date_ctor = self.alloc_native_fn("Date", |rt, this, args| {
            let ms = if args.is_empty() {
                epoch_ms_now()
            } else if args.len() == 1 {
                rt.to_numeric(&args[0])
            } else {
                make_date_utc_ms(args)
            };
            if let JsVal::Object(oid) = this {
                rt.set_prop_raw(oid, "_ms", JsVal::Number(ms));
                rt.set_native_method(oid, "getTime", |rt, t, _| rt.get_prop(&t, "_ms"));
                rt.set_native_method(oid, "valueOf", |rt, t, _| rt.get_prop(&t, "_ms"));
                rt.set_native_method(oid, "setMilliseconds", |rt, t, a| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    let updated = if a.is_empty() || matches!(a[0], JsVal::Undefined) || cur.is_nan() {
                        f64::NAN
                    } else {
                        let new_ms = rt.to_numeric(&a[0]);
                        if new_ms.is_nan() || !new_ms.is_finite() {
                            f64::NAN
                        } else {
                            (cur / 1000.0).floor() * 1000.0 + new_ms.trunc()
                        }
                    };
                    if let JsVal::Object(id) = t {
                        rt.set_prop_raw(id, "_ms", JsVal::Number(updated));
                    }
                    Ok(JsVal::Number(updated))
                });
                rt.set_native_method(oid, "getMilliseconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(if cur.is_nan() { f64::NAN } else { cur.rem_euclid(1000.0) }))
                });
                rt.set_native_method(oid, "getUTCMilliseconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(if cur.is_nan() { f64::NAN } else { cur.rem_euclid(1000.0) }))
                });
                rt.set_native_method(oid, "getFullYear", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_year_from_ms(cur)))
                });
                rt.set_native_method(oid, "getUTCFullYear", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_year_from_ms(cur)))
                });
                rt.set_native_method(oid, "getMonth", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_month_from_ms(cur)))
                });
                rt.set_native_method(oid, "getUTCMonth", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_month_from_ms(cur)))
                });
                rt.set_native_method(oid, "getDate", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_day_of_month_from_ms(cur)))
                });
                rt.set_native_method(oid, "getUTCDate", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_day_of_month_from_ms(cur)))
                });
                rt.set_native_method(oid, "getDay", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_weekday_from_ms(cur)))
                });
                rt.set_native_method(oid, "getUTCDay", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(date_weekday_from_ms(cur)))
                });
                rt.set_native_method(oid, "getHours", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 3_600_000.0).floor().rem_euclid(24.0)) as f64))
                });
                rt.set_native_method(oid, "getUTCHours", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 3_600_000.0).floor().rem_euclid(24.0)) as f64))
                });
                rt.set_native_method(oid, "getMinutes", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 60_000.0).floor().rem_euclid(60.0)) as f64))
                });
                rt.set_native_method(oid, "getUTCMinutes", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 60_000.0).floor().rem_euclid(60.0)) as f64))
                });
                rt.set_native_method(oid, "getSeconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 1_000.0).floor().rem_euclid(60.0)) as f64))
                });
                rt.set_native_method(oid, "getUTCSeconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(((cur / 1_000.0).floor().rem_euclid(60.0)) as f64))
                });
                rt.set_native_method(oid, "getMilliseconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(cur.rem_euclid(1_000.0)))
                });
                rt.set_native_method(oid, "getUTCMilliseconds", |rt, t, _| {
                    let cur = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::Number(cur.rem_euclid(1_000.0)))
                });
                rt.set_native_method(oid, "getTimezoneOffset", |_, _, _| Ok(JsVal::Number(0.0)));
                rt.set_native_method(oid, "toUTCString", |rt, t, _| {
                    let m = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::str(format!("{}ms UTC", m as i64)))
                });
                rt.set_native_method(oid, "toISOString", |rt, t, _| {
                    let m = rt.get_prop(&t, "_ms")?.to_number();
                    Ok(JsVal::str(format!("{}ms", m as i64)))
                });
                Ok(JsVal::Object(oid))
            } else {
                Ok(JsVal::str(format!("{}", ms as i64)))
            }
        });
        self.set_native_method(date_ctor, "now", |_, _, _| Ok(JsVal::Number(epoch_ms_now())));
        self.set_native_method(date_ctor, "parse", |rt, _, args| {
            let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Ok(n) = s.trim().parse::<f64>() {
                Ok(JsVal::Number(n))
            } else {
                Ok(JsVal::Number(epoch_ms_now()))
            }
        });
        self.set_native_method(date_ctor, "UTC", |_, _, args| {
            Ok(JsVal::Number(make_date_utc_ms(args)))
        });
        let date_proto = self.alloc_plain_obj();
        self.set_prop_raw(date_proto, "constructor", JsVal::Object(date_ctor));
        self.set_prop_raw(date_ctor, "prototype", JsVal::Object(date_proto));
        self.set_global("Date", JsVal::Object(date_ctor));

        // `Error` constructors & proper `Error.prototype` inheritance hierarchy
        let err_base_proto = self.alloc_plain_obj();
        self.set_prop_raw(err_base_proto, "name", JsVal::str("Error"));
        self.set_prop_raw(err_base_proto, "message", JsVal::str(""));
        for err_name in [
            "Error",
            "TypeError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "URIError",
            "EvalError",
            "AggregateError",
        ] {
            let err_proto = if err_name == "Error" {
                err_base_proto
            } else {
                let sub = self.alloc_obj(Some(err_base_proto), ObjectKind::Ordinary);
                self.set_prop_raw(sub, "name", JsVal::str(err_name));
                self.set_prop_raw(sub, "message", JsVal::str(""));
                sub
            };
            let ctor = self.alloc_native_fn(err_name, |rt, this, args| {
                let msg = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                let obj = if let JsVal::Object(oid) = this {
                    oid
                } else {
                    let ep = rt
                        .get_prop(&JsVal::Object(rt.global_obj), "Error")
                        .ok()
                        .and_then(|c| rt.get_prop(&c, "prototype").ok())
                        .and_then(|v| match v {
                            JsVal::Object(id) => Some(id),
                            _ => None,
                        });
                    rt.alloc_obj(ep.or(Some(rt.object_proto)), ObjectKind::Ordinary)
                };
                rt.set_prop_raw(obj, "message", JsVal::str(msg));
                Ok(JsVal::Object(obj))
            });
            self.set_prop_raw(err_proto, "constructor", JsVal::Object(ctor));
            self.set_prop_raw(ctor, "prototype", JsVal::Object(err_proto));
            self.set_global(err_name, JsVal::Object(ctor));
        }
    }

    fn install_promise_map_set(&mut self) {
        let pp = self.promise_proto;
        self.set_native_method(pp, "then", |rt, this, args| {
            let JsVal::Object(pid) = this else {
                return Err(rt.throw_str("TypeError: Promise.then on non-promise"));
            };
            let on_ful = match args.first() {
                Some(JsVal::Object(id))
                    if matches!(rt.heap[id.0].kind, ObjectKind::Function(_)) =>
                {
                    Some(*id)
                }
                _ => None,
            };
            let on_rej = match args.get(1) {
                Some(JsVal::Object(id))
                    if matches!(rt.heap[id.0].kind, ObjectKind::Function(_)) =>
                {
                    Some(*id)
                }
                _ => None,
            };
            let child = rt.create_promise(PromiseState::Pending);

            if let ObjectKind::Promise { state, reactions } = &mut rt.heap[pid.0].kind {
                match state.clone() {
                    PromiseState::Pending => {
                        reactions.push(PromiseReaction {
                            on_fulfilled: on_ful,
                            on_rejected: on_rej,
                            child_promise: child,
                        });
                    }
                    PromiseState::Fulfilled(v) => {
                        rt.microtasks.push_back(Microtask {
                            handler: on_ful,
                            arg: v,
                            is_reject: false,
                            child_promise: child,
                        });
                    }
                    PromiseState::Rejected(e) => {
                        rt.microtasks.push_back(Microtask {
                            handler: on_rej,
                            arg: e,
                            is_reject: true,
                            child_promise: child,
                        });
                    }
                }
            }
            Ok(JsVal::Object(child))
        });
        self.set_native_method(pp, "catch", |rt, this, args| {
            let rej = args.first().cloned().unwrap_or(JsVal::Undefined);
            let then_fn = rt.get_prop(&this, "then")?;
            if let JsVal::Object(fn_id) = then_fn {
                rt.call_function(fn_id, this, &[JsVal::Undefined, rej])
            } else {
                Ok(JsVal::Undefined)
            }
        });
        self.set_native_method(pp, "finally", |rt, this, args| {
            let cb = args.first().cloned().unwrap_or(JsVal::Undefined);
            let then_fn = rt.get_prop(&this, "then")?;
            if let JsVal::Object(fn_id) = then_fn {
                rt.call_function(fn_id, this, &[cb.clone(), cb])
            } else {
                Ok(JsVal::Undefined)
            }
        });

        let prom_ctor = self.alloc_native_fn("Promise", |rt, _, args| {
            let Some(&JsVal::Object(exec_fn)) = args.first() else {
                return Err(rt.throw_str("TypeError: Promise resolver is not a function"));
            };
            let pid = rt.create_promise(PromiseState::Pending);

            let res_fn = rt.alloc_native_fn("resolve", |rt, _, a| {
                let p = rt.get_prop(&JsVal::Object(ObjId(0)), "__unused").unwrap_or(JsVal::Undefined);
                let _ = (p, a);
                Ok(JsVal::Undefined)
            });
            // Bind `pid` onto resolve/reject closures cleanly via Bound native helper
            let resolve_helper = rt.alloc_native_fn("resolveBound", |rt, bound_p, a| {
                if let JsVal::Object(p_obj) = bound_p {
                    let v = a.first().cloned().unwrap_or(JsVal::Undefined);
                    rt.settle_promise(p_obj, v, false);
                }
                Ok(JsVal::Undefined)
            });
            let reject_helper = rt.alloc_native_fn("rejectBound", |rt, bound_p, a| {
                if let JsVal::Object(p_obj) = bound_p {
                    let e = a.first().cloned().unwrap_or(JsVal::Undefined);
                    rt.settle_promise(p_obj, e, true);
                }
                Ok(JsVal::Undefined)
            });
            let _ = res_fn;
            let resolve_bound = rt.alloc_obj(
                Some(rt.function_proto),
                ObjectKind::Function(JsFunction::Bound {
                    target: resolve_helper,
                    bound_this: JsVal::Object(pid),
                    bound_args: Vec::new(),
                }),
            );
            let reject_bound = rt.alloc_obj(
                Some(rt.function_proto),
                ObjectKind::Function(JsFunction::Bound {
                    target: reject_helper,
                    bound_this: JsVal::Object(pid),
                    bound_args: Vec::new(),
                }),
            );

            if let Err(err) = rt.call_function(
                exec_fn,
                JsVal::Undefined,
                &[JsVal::Object(resolve_bound), JsVal::Object(reject_bound)],
            ) {
                rt.settle_promise(pid, err, true);
            }
            Ok(JsVal::Object(pid))
        });
        self.set_prop_raw(prom_ctor, "prototype", JsVal::Object(pp));
        self.set_native_method(prom_ctor, "resolve", |rt, _, args| {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            let p = rt.create_promise(PromiseState::Pending);
            rt.settle_promise(p, v, false);
            Ok(JsVal::Object(p))
        });
        self.set_native_method(prom_ctor, "reject", |rt, _, args| {
            let e = args.first().cloned().unwrap_or(JsVal::Undefined);
            let p = rt.create_promise(PromiseState::Rejected(e));
            Ok(JsVal::Object(p))
        });
        self.set_native_method(prom_ctor, "all", |rt, _, args| {
            let items = match args.first() {
                Some(v) => rt.iterable_to_vec(v)?,
                None => Vec::new(),
            };
            rt.drain_microtasks();
            if items.is_empty() {
                let arr = rt.alloc_array(Vec::new());
                return Ok(JsVal::Object(
                    rt.create_promise(PromiseState::Fulfilled(JsVal::Object(arr))),
                ));
            }
            let out_p = rt.create_promise(PromiseState::Pending);
            let res_arr = rt.alloc_array(vec![JsVal::Undefined; items.len()]);
            let state_obj = rt.alloc_plain_obj();
            rt.set_prop_raw(state_obj, "results", JsVal::Object(res_arr));
            rt.set_prop_raw(state_obj, "out", JsVal::Object(out_p));
            let mut remaining = items.len();
            let mut pending_indices = Vec::new();
            for (i, item) in items.into_iter().enumerate() {
                if let JsVal::Object(oid) = &item
                    && let ObjectKind::Promise { state, .. } = &rt.heap[oid.0].kind
                {
                    match state.clone() {
                        PromiseState::Fulfilled(v) => {
                            if let ObjectKind::Array(vec) = &mut rt.heap[res_arr.0].kind {
                                vec[i] = v;
                            }
                            remaining -= 1;
                        }
                        PromiseState::Rejected(e) => {
                            rt.settle_promise(out_p, e, true);
                            return Ok(JsVal::Object(out_p));
                        }
                        PromiseState::Pending => {
                            pending_indices.push((i, *oid));
                        }
                    }
                } else {
                    if let ObjectKind::Array(vec) = &mut rt.heap[res_arr.0].kind {
                        vec[i] = item;
                    }
                    remaining -= 1;
                }
            }
            if remaining == 0 {
                rt.settle_promise(out_p, JsVal::Object(res_arr), false);
                return Ok(JsVal::Object(out_p));
            }
            rt.set_prop_raw(state_obj, "remaining", JsVal::Number(remaining as f64));
            let on_item_ok = rt.alloc_native_fn("__all_ok__", |rt, this, a| {
                let idx = a.first().map(|v| v.to_u32() as usize).unwrap_or(0);
                let val = a.get(1).cloned().unwrap_or(JsVal::Undefined);
                if let Ok(JsVal::Object(arr_id)) = rt.get_prop(&this, "results")
                    && let ObjectKind::Array(vec) = &mut rt.heap[arr_id.0].kind
                    && idx < vec.len()
                {
                    vec[idx] = val;
                }
                let rem = rt.get_prop(&this, "remaining")?.to_i32() - 1;
                let _ = rt.set_prop(&this, "remaining", JsVal::Number(rem as f64));
                if rem == 0
                    && let (Ok(JsVal::Object(out_id)), Ok(res_v)) =
                        (rt.get_prop(&this, "out"), rt.get_prop(&this, "results"))
                {
                    rt.settle_promise(out_id, res_v, false);
                }
                Ok(JsVal::Undefined)
            });
            let on_item_err = rt.alloc_native_fn("__all_err__", |rt, this, a| {
                let reason = a.first().cloned().unwrap_or(JsVal::Undefined);
                if let Ok(JsVal::Object(out_id)) = rt.get_prop(&this, "out") {
                    rt.settle_promise(out_id, reason, true);
                }
                Ok(JsVal::Undefined)
            });
            let bound_err = rt.alloc_obj(
                Some(rt.function_proto),
                ObjectKind::Function(JsFunction::Bound {
                    target: on_item_err,
                    bound_this: JsVal::Object(state_obj),
                    bound_args: Vec::new(),
                }),
            );
            for (idx, pid) in pending_indices {
                let bound_ok = rt.alloc_obj(
                    Some(rt.function_proto),
                    ObjectKind::Function(JsFunction::Bound {
                        target: on_item_ok,
                        bound_this: JsVal::Object(state_obj),
                        bound_args: vec![JsVal::Number(idx as f64)],
                    }),
                );
                let dummy = rt.create_promise(PromiseState::Pending);
                if let ObjectKind::Promise { reactions, .. } = &mut rt.heap[pid.0].kind {
                    reactions.push(PromiseReaction {
                        on_fulfilled: Some(bound_ok),
                        on_rejected: Some(bound_err),
                        child_promise: dummy,
                    });
                }
            }
            Ok(JsVal::Object(out_p))
        });
        self.set_native_method(prom_ctor, "allSettled", |rt, _, args| {
            let items = match args.first() {
                Some(v) => rt.iterable_to_vec(v)?,
                None => Vec::new(),
            };
            rt.drain_microtasks();
            if items.is_empty() {
                let arr = rt.alloc_array(Vec::new());
                return Ok(JsVal::Object(
                    rt.create_promise(PromiseState::Fulfilled(JsVal::Object(arr))),
                ));
            }
            let out_p = rt.create_promise(PromiseState::Pending);
            let res_arr = rt.alloc_array(vec![JsVal::Undefined; items.len()]);
            let state_obj = rt.alloc_plain_obj();
            rt.set_prop_raw(state_obj, "results", JsVal::Object(res_arr));
            rt.set_prop_raw(state_obj, "out", JsVal::Object(out_p));
            let mut remaining = items.len();
            let mut pending_indices = Vec::new();
            for (i, item) in items.into_iter().enumerate() {
                if let JsVal::Object(oid) = &item
                    && let ObjectKind::Promise { state, .. } = &rt.heap[oid.0].kind
                {
                    match state.clone() {
                        PromiseState::Fulfilled(v) => {
                            let entry = rt.alloc_plain_obj();
                            rt.set_prop_raw(entry, "status", JsVal::str("fulfilled"));
                            rt.set_prop_raw(entry, "value", v);
                            if let ObjectKind::Array(vec) = &mut rt.heap[res_arr.0].kind {
                                vec[i] = JsVal::Object(entry);
                            }
                            remaining -= 1;
                        }
                        PromiseState::Rejected(e) => {
                            let entry = rt.alloc_plain_obj();
                            rt.set_prop_raw(entry, "status", JsVal::str("rejected"));
                            rt.set_prop_raw(entry, "reason", e);
                            if let ObjectKind::Array(vec) = &mut rt.heap[res_arr.0].kind {
                                vec[i] = JsVal::Object(entry);
                            }
                            remaining -= 1;
                        }
                        PromiseState::Pending => {
                            pending_indices.push((i, *oid));
                        }
                    }
                } else {
                    let entry = rt.alloc_plain_obj();
                    rt.set_prop_raw(entry, "status", JsVal::str("fulfilled"));
                    rt.set_prop_raw(entry, "value", item);
                    if let ObjectKind::Array(vec) = &mut rt.heap[res_arr.0].kind {
                        vec[i] = JsVal::Object(entry);
                    }
                    remaining -= 1;
                }
            }
            if remaining == 0 {
                rt.settle_promise(out_p, JsVal::Object(res_arr), false);
                return Ok(JsVal::Object(out_p));
            }
            rt.set_prop_raw(state_obj, "remaining", JsVal::Number(remaining as f64));
            let on_settled = rt.alloc_native_fn("__all_settled__", |rt, this, a| {
                let idx = a.first().map(|v| v.to_u32() as usize).unwrap_or(0);
                let is_rej = a.get(1).map(|v| v.to_bool()).unwrap_or(false);
                let val = a.get(2).cloned().unwrap_or(JsVal::Undefined);
                let entry = rt.alloc_plain_obj();
                if is_rej {
                    rt.set_prop_raw(entry, "status", JsVal::str("rejected"));
                    rt.set_prop_raw(entry, "reason", val);
                } else {
                    rt.set_prop_raw(entry, "status", JsVal::str("fulfilled"));
                    rt.set_prop_raw(entry, "value", val);
                }
                if let Ok(JsVal::Object(arr_id)) = rt.get_prop(&this, "results")
                    && let ObjectKind::Array(vec) = &mut rt.heap[arr_id.0].kind
                    && idx < vec.len()
                {
                    vec[idx] = JsVal::Object(entry);
                }
                let rem = rt.get_prop(&this, "remaining")?.to_i32() - 1;
                let _ = rt.set_prop(&this, "remaining", JsVal::Number(rem as f64));
                if rem == 0
                    && let (Ok(JsVal::Object(out_id)), Ok(res_v)) =
                        (rt.get_prop(&this, "out"), rt.get_prop(&this, "results"))
                {
                    rt.settle_promise(out_id, res_v, false);
                }
                Ok(JsVal::Undefined)
            });
            for (idx, pid) in pending_indices {
                let b_ok = rt.alloc_obj(
                    Some(rt.function_proto),
                    ObjectKind::Function(JsFunction::Bound {
                        target: on_settled,
                        bound_this: JsVal::Object(state_obj),
                        bound_args: vec![JsVal::Number(idx as f64), JsVal::Bool(false)],
                    }),
                );
                let b_err = rt.alloc_obj(
                    Some(rt.function_proto),
                    ObjectKind::Function(JsFunction::Bound {
                        target: on_settled,
                        bound_this: JsVal::Object(state_obj),
                        bound_args: vec![JsVal::Number(idx as f64), JsVal::Bool(true)],
                    }),
                );
                let dummy = rt.create_promise(PromiseState::Pending);
                if let ObjectKind::Promise { reactions, .. } = &mut rt.heap[pid.0].kind {
                    reactions.push(PromiseReaction {
                        on_fulfilled: Some(b_ok),
                        on_rejected: Some(b_err),
                        child_promise: dummy,
                    });
                }
            }
            Ok(JsVal::Object(out_p))
        });
        self.set_native_method(prom_ctor, "race", |rt, _, args| {
            let items = match args.first() {
                Some(v) => rt.iterable_to_vec(v)?,
                None => Vec::new(),
            };
            rt.drain_microtasks();
            let out_p = rt.create_promise(PromiseState::Pending);
            let mut pending_pids = Vec::new();
            for item in items {
                if let JsVal::Object(oid) = &item
                    && let ObjectKind::Promise { state, .. } = &rt.heap[oid.0].kind
                {
                    match state.clone() {
                        PromiseState::Fulfilled(v) => {
                            rt.settle_promise(out_p, v, false);
                            return Ok(JsVal::Object(out_p));
                        }
                        PromiseState::Rejected(e) => {
                            rt.settle_promise(out_p, e, true);
                            return Ok(JsVal::Object(out_p));
                        }
                        PromiseState::Pending => pending_pids.push(*oid),
                    }
                } else {
                    rt.settle_promise(out_p, item, false);
                    return Ok(JsVal::Object(out_p));
                }
            }
            for pid in pending_pids {
                if let ObjectKind::Promise { reactions, .. } = &mut rt.heap[pid.0].kind {
                    reactions.push(PromiseReaction {
                        on_fulfilled: None,
                        on_rejected: None,
                        child_promise: out_p,
                    });
                }
            }
            Ok(JsVal::Object(out_p))
        });
        self.set_global("Promise", JsVal::Object(prom_ctor));

        let qm_fn = self.alloc_native_fn("queueMicrotask", |rt, _, args| {
            if let Some(JsVal::Object(cb)) = args.first() {
                let dummy = rt.create_promise(PromiseState::Pending);
                rt.microtasks.push_back(Microtask {
                    handler: Some(*cb),
                    arg: JsVal::Undefined,
                    is_reject: false,
                    child_promise: dummy,
                });
            }
            Ok(JsVal::Undefined)
        });
        self.set_global("queueMicrotask", JsVal::Object(qm_fn));

        let sc_fn = self.alloc_native_fn("structuredClone", |rt, _, args| {
            let val = args.first().cloned().unwrap_or(JsVal::Undefined);
            fn clone_val(rt: &mut JsRuntime, v: &JsVal, depth: usize) -> JsVal {
                if depth > 32 {
                    return v.clone();
                }
                match v {
                    JsVal::Object(oid) => match rt.heap[oid.0].kind.clone() {
                        ObjectKind::Array(items) => {
                            let cloned: Vec<JsVal> = items
                                .iter()
                                .map(|it| clone_val(rt, it, depth + 1))
                                .collect();
                            JsVal::Object(rt.alloc_array(cloned))
                        }
                        ObjectKind::Map(entries) => {
                            let cloned: Vec<(JsVal, JsVal)> = entries
                                .iter()
                                .map(|(k, val)| {
                                    (clone_val(rt, k, depth + 1), clone_val(rt, val, depth + 1))
                                })
                                .collect();
                            JsVal::Object(rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(cloned)))
                        }
                        ObjectKind::Set(items) => {
                            let cloned: Vec<JsVal> = items
                                .iter()
                                .map(|it| clone_val(rt, it, depth + 1))
                                .collect();
                            JsVal::Object(rt.alloc_obj(Some(rt.set_proto), ObjectKind::Set(cloned)))
                        }
                        ObjectKind::Ordinary => {
                            let props: Vec<(String, JsVal)> = rt.heap[oid.0]
                                .props
                                .iter()
                                .map(|(k, slot)| (k.clone(), slot.value.clone()))
                                .collect();
                            let out = rt.alloc_plain_obj();
                            for (k, pv) in props {
                                let cv = clone_val(rt, &pv, depth + 1);
                                rt.set_prop_raw(out, &k, cv);
                            }
                            JsVal::Object(out)
                        }
                        _ => v.clone(),
                    },
                    _ => v.clone(),
                }
            }
            Ok(clone_val(rt, &val, 0))
        });
        self.set_global("structuredClone", JsVal::Object(sc_fn));

        // `Map`
        let mp = self.map_proto;
        self.set_native_method(mp, "set", |rt, this, args| {
            let k = args.first().cloned().unwrap_or(JsVal::Undefined);
            let v = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &mut rt.heap[oid.0].kind
            {
                if let Some(pair) = entries.iter_mut().find(|(ek, _)| ek.strict_eq(&k)) {
                    pair.1 = v;
                } else {
                    entries.push((k, v));
                }
            }
            Ok(this)
        });
        self.set_native_method(mp, "get", |rt, this, args| {
            let k = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &rt.heap[oid.0].kind
            {
                return Ok(entries
                    .iter()
                    .find(|(ek, _)| ek.strict_eq(&k))
                    .map(|(_, v)| v.clone())
                    .unwrap_or(JsVal::Undefined));
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(mp, "has", |rt, this, args| {
            let k = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &rt.heap[oid.0].kind
            {
                return Ok(JsVal::Bool(entries.iter().any(|(ek, _)| ek.strict_eq(&k))));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(mp, "delete", |rt, this, args| {
            let k = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &mut rt.heap[oid.0].kind
            {
                let before = entries.len();
                entries.retain(|(ek, _)| !ek.strict_eq(&k));
                return Ok(JsVal::Bool(entries.len() < before));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(mp, "clear", |rt, this, _| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = &mut rt.heap[oid.0].kind
            {
                entries.clear();
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(mp, "entries", |rt, this, _| {
            let pairs = if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
            {
                entries
                    .into_iter()
                    .map(|(k, v)| JsVal::Object(rt.alloc_array(vec![k, v])))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(pairs)))
        });
        self.set_native_method(mp, "keys", |rt, this, _| {
            let keys = if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
            {
                entries.into_iter().map(|(k, _)| k).collect()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(keys)))
        });
        self.set_native_method(mp, "values", |rt, this, _| {
            let vals = if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
            {
                entries.into_iter().map(|(_, v)| v).collect()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(vals)))
        });
        self.set_native_method(mp, "@@iterator", |rt, this, _| {
            let pairs = if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
            {
                entries
                    .into_iter()
                    .map(|(k, v)| JsVal::Object(rt.alloc_array(vec![k, v])))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(pairs)))
        });
        self.set_native_method(mp, "forEach", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first() else {
                return Ok(JsVal::Undefined);
            };
            let cb_this = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Map(entries) = rt.heap[oid.0].kind.clone()
            {
                for (k, v) in entries {
                    let _ = rt.call_function(*cb, cb_this.clone(), &[v, k, this.clone()])?;
                }
            }
            Ok(JsVal::Undefined)
        });
        let map_ctor = self.alloc_native_fn("Map", |rt, _, args| {
            let mut entries = Vec::new();
            if let Some(iter) = args.first()
                && !iter.is_nullish()
                && let Ok(items) = rt.iterable_to_vec(iter)
            {
                for item in items {
                    if let (Ok(k), Ok(v)) = (rt.get_prop(&item, "0"), rt.get_prop(&item, "1")) {
                        if let Some(pair) = entries.iter_mut().find(|(ek, _): &&mut (JsVal, JsVal)| ek.strict_eq(&k)) {
                            pair.1 = v;
                        } else {
                            entries.push((k, v));
                        }
                    }
                }
            }
            Ok(JsVal::Object(rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(entries))))
        });
        self.set_prop_raw(map_ctor, "prototype", JsVal::Object(mp));
        self.set_global("Map", JsVal::Object(map_ctor));

        // `Set`
        let stp = self.set_proto;
        self.set_native_method(stp, "add", |rt, this, args| {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = &mut rt.heap[oid.0].kind
                && !items.iter().any(|x| x.strict_eq(&v))
            {
                items.push(v);
            }
            Ok(this)
        });
        self.set_native_method(stp, "has", |rt, this, args| {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = &rt.heap[oid.0].kind
            {
                return Ok(JsVal::Bool(items.iter().any(|x| x.strict_eq(&v))));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(stp, "delete", |rt, this, args| {
            let v = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = &mut rt.heap[oid.0].kind
            {
                let b = items.len();
                items.retain(|x| !x.strict_eq(&v));
                return Ok(JsVal::Bool(items.len() < b));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(stp, "clear", |rt, this, _| {
            if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = &mut rt.heap[oid.0].kind
            {
                items.clear();
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(stp, "values", |rt, this, _| {
            let items = if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = rt.heap[oid.0].kind.clone()
            {
                items
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(items)))
        });
        self.set_native_method(stp, "keys", |rt, this, _| {
            let items = if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = rt.heap[oid.0].kind.clone()
            {
                items
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(items)))
        });
        self.set_native_method(stp, "entries", |rt, this, _| {
            let pairs = if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = rt.heap[oid.0].kind.clone()
            {
                items
                    .into_iter()
                    .map(|v| JsVal::Object(rt.alloc_array(vec![v.clone(), v])))
                    .collect()
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(pairs)))
        });
        self.set_native_method(stp, "@@iterator", |rt, this, _| {
            let items = if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = rt.heap[oid.0].kind.clone()
            {
                items
            } else {
                Vec::new()
            };
            Ok(JsVal::Object(rt.alloc_iterator(items)))
        });
        self.set_native_method(stp, "forEach", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first() else {
                return Ok(JsVal::Undefined);
            };
            let cb_this = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this
                && let ObjectKind::Set(items) = rt.heap[oid.0].kind.clone()
            {
                for v in items {
                    let _ = rt.call_function(*cb, cb_this.clone(), &[v.clone(), v, this.clone()])?;
                }
            }
            Ok(JsVal::Undefined)
        });
        let set_ctor = self.alloc_native_fn("Set", |rt, _, args| {
            let mut items = Vec::new();
            if let Some(init) = args.first()
                && !init.is_nullish()
            {
                for x in rt.iterable_to_vec(init)? {
                    if !items.iter().any(|e: &JsVal| e.strict_eq(&x)) {
                        items.push(x);
                    }
                }
            }
            Ok(JsVal::Object(rt.alloc_obj(Some(rt.set_proto), ObjectKind::Set(items))))
        });
        self.set_prop_raw(set_ctor, "prototype", JsVal::Object(stp));
        self.set_global("Set", JsVal::Object(set_ctor));

        // `WeakMap` & `WeakSet` (backed by Map/Set semantics)
        let wm_ctor = self.alloc_native_fn("WeakMap", |rt, _, _| {
            Ok(JsVal::Object(rt.alloc_obj(Some(rt.map_proto), ObjectKind::Map(Vec::new()))))
        });
        self.set_prop_raw(wm_ctor, "prototype", JsVal::Object(mp));
        self.set_global("WeakMap", JsVal::Object(wm_ctor));

        let ws_ctor = self.alloc_native_fn("WeakSet", |rt, _, _| {
            Ok(JsVal::Object(rt.alloc_obj(Some(rt.set_proto), ObjectKind::Set(Vec::new()))))
        });
        self.set_prop_raw(ws_ctor, "prototype", JsVal::Object(stp));
        self.set_global("WeakSet", JsVal::Object(ws_ctor));

        // ES2021 `WeakRef` & `FinalizationRegistry`
        let wr_proto = self.alloc_plain_obj();
        self.set_native_method(wr_proto, "deref", |rt, this, _| rt.get_prop(&this, "__target__"));
        let wr_ctor = self.alloc_native_fn("WeakRef", |rt, this, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            if let JsVal::Object(oid) = this {
                rt.set_prop_raw(oid, "__target__", target);
                return Ok(JsVal::Object(oid));
            }
            let o = rt.alloc_plain_obj();
            rt.set_prop_raw(o, "__target__", target);
            Ok(JsVal::Object(o))
        });
        self.set_prop_raw(wr_ctor, "prototype", JsVal::Object(wr_proto));
        self.set_global("WeakRef", JsVal::Object(wr_ctor));

        let fr_proto = self.alloc_plain_obj();
        self.set_native_method(fr_proto, "register", |_, _, _| Ok(JsVal::Undefined));
        self.set_native_method(fr_proto, "unregister", |_, _, _| Ok(JsVal::Bool(false)));
        let fr_ctor = self.alloc_native_fn("FinalizationRegistry", |_, this, _| Ok(this));
        self.set_prop_raw(fr_ctor, "prototype", JsVal::Object(fr_proto));
        self.set_global("FinalizationRegistry", JsVal::Object(fr_ctor));

        // ES6 `Symbol` (true primitive type: `typeof Symbol() === "symbol"`)
        let sym_ctor = self.alloc_native_fn("Symbol", |rt, _, args| {
            let desc = args
                .first()
                .filter(|v| !matches!(v, JsVal::Undefined))
                .map(|v| rt.val_to_string(v))
                .unwrap_or_default();
            let id = rt.next_timer_id;
            rt.next_timer_id += 1;
            Ok(JsVal::symbol(format!("@@sym:{id}:{desc}")))
        });
        self.set_prop_raw(sym_ctor, "iterator", JsVal::symbol("@@iterator"));
        self.set_prop_raw(sym_ctor, "asyncIterator", JsVal::symbol("@@asyncIterator"));
        self.set_prop_raw(sym_ctor, "toStringTag", JsVal::symbol("@@toStringTag"));
        self.set_prop_raw(sym_ctor, "hasInstance", JsVal::symbol("@@hasInstance"));
        self.set_prop_raw(sym_ctor, "toPrimitive", JsVal::symbol("@@toPrimitive"));
        self.set_prop_raw(sym_ctor, "species", JsVal::symbol("@@species"));
        self.set_native_method(sym_ctor, "for", |rt, _, args| {
            let k = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
            Ok(JsVal::symbol(format!("@@global:{k}")))
        });
        self.set_native_method(sym_ctor, "keyFor", |_, _, args| {
            if let Some(JsVal::Symbol(s)) = args.first()
                && let Some(k) = s.strip_prefix("@@global:")
            {
                return Ok(JsVal::str(k));
            }
            Ok(JsVal::Undefined)
        });
        let sym_proto = self.alloc_plain_obj();
        self.set_prop_raw(sym_ctor, "prototype", JsVal::Object(sym_proto));
        self.set_global("Symbol", JsVal::Object(sym_ctor));

        // ES6 `Proxy` & `Reflect`
        let proxy_ctor = self.alloc_native_fn("Proxy", |rt, _, args| {
            let (Some(JsVal::Object(target)), Some(JsVal::Object(handler))) =
                (args.first(), args.get(1))
            else {
                return Err(rt.throw_str(
                    "TypeError: Cannot create proxy with a non-object as target or handler",
                ));
            };
            let proto = rt.heap[target.0].proto;
            let pid = rt.alloc_obj(
                proto,
                ObjectKind::Proxy {
                    target: *target,
                    handler: *handler,
                },
            );
            Ok(JsVal::Object(pid))
        });
        self.set_native_method(proxy_ctor, "revocable", |rt, _, args| {
            let (Some(JsVal::Object(target)), Some(JsVal::Object(handler))) =
                (args.first(), args.get(1))
            else {
                return Err(rt.throw_str(
                    "TypeError: Cannot create proxy with a non-object as target or handler",
                ));
            };
            let proto = rt.heap[target.0].proto;
            let pid = rt.alloc_obj(
                proto,
                ObjectKind::Proxy {
                    target: *target,
                    handler: *handler,
                },
            );
            let res = rt.alloc_plain_obj();
            rt.set_prop_raw(res, "proxy", JsVal::Object(pid));
            let rev = rt.alloc_native_fn("revoke", |_, _, _| Ok(JsVal::Undefined));
            rt.set_prop_raw(res, "revoke", JsVal::Object(rev));
            Ok(JsVal::Object(res))
        });
        self.set_global("Proxy", JsVal::Object(proxy_ctor));

        let reflect = self.alloc_plain_obj();
        self.set_native_method(reflect, "get", |rt, _, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            rt.get_prop(&target, &key)
        });
        self.set_native_method(reflect, "set", |rt, _, args| {
            let target = args.first().cloned().unwrap_or(JsVal::Undefined);
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            let val = args.get(2).cloned().unwrap_or(JsVal::Undefined);
            rt.set_prop(&target, &key, val)?;
            Ok(JsVal::Bool(true))
        });
        self.set_native_method(reflect, "has", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first() {
                return Ok(JsVal::Bool(rt.has_prop_on_chain(*oid, &key)));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(reflect, "apply", |rt, _, args| {
            let Some(JsVal::Object(fn_id)) = args.first() else {
                return Err(rt.throw_str("TypeError: Reflect.apply target is not a function"));
            };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let arg_list = match args.get(2) {
                Some(v) => rt.iterable_to_vec(v)?,
                None => Vec::new(),
            };
            rt.call_function(*fn_id, this_arg, &arg_list)
        });
        self.set_native_method(reflect, "construct", |rt, _, args| {
            let Some(JsVal::Object(ctor_id)) = args.first() else {
                return Err(rt.throw_str("TypeError: Reflect.construct target is not a constructor"));
            };
            let arg_list = match args.get(1) {
                Some(v) => rt.iterable_to_vec(v)?,
                None => Vec::new(),
            };
            rt.construct_object(*ctor_id, &arg_list)
        });
        self.set_native_method(reflect, "deleteProperty", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first() {
                rt.heap[oid.0].props.remove(&key);
                return Ok(JsVal::Bool(true));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(reflect, "ownKeys", |rt, _, args| {
            let mut keys = Vec::new();
            if let Some(JsVal::Object(oid)) = args.first() {
                keys = rt.heap[oid.0]
                    .props
                    .keys()
                    .map(|k| JsVal::str(k.clone()))
                    .collect();
            }
            Ok(JsVal::Object(rt.alloc_array(keys)))
        });
        self.set_native_method(reflect, "defineProperty", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let (Some(JsVal::Object(tid)), Some(JsVal::Object(desc_id))) =
                (args.first(), args.get(2))
            {
                let _ = rt.define_own_property_from_desc(*tid, &key, *desc_id);
                return Ok(JsVal::Bool(true));
            }
            Ok(JsVal::Bool(false))
        });
        self.set_native_method(reflect, "getOwnPropertyDescriptor", |rt, _, args| {
            let key = args.get(1).map(|v| rt.val_to_string(v)).unwrap_or_default();
            if let Some(JsVal::Object(oid)) = args.first()
                && let Some(slot) = rt.heap[oid.0].props.get(&key).cloned()
            {
                let d = rt.alloc_plain_obj();
                if slot.getter.is_some() || slot.setter.is_some() {
                    rt.set_prop_raw(
                        d,
                        "get",
                        slot.getter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                    );
                    rt.set_prop_raw(
                        d,
                        "set",
                        slot.setter.map(JsVal::Object).unwrap_or(JsVal::Undefined),
                    );
                } else {
                    rt.set_prop_raw(d, "value", slot.value);
                    rt.set_prop_raw(d, "writable", JsVal::Bool(true));
                }
                rt.set_prop_raw(d, "enumerable", JsVal::Bool(true));
                rt.set_prop_raw(d, "configurable", JsVal::Bool(true));
                return Ok(JsVal::Object(d));
            }
            Ok(JsVal::Undefined)
        });
        self.set_global("Reflect", JsVal::Object(reflect));
    }

    fn install_binary_and_typed_arrays(&mut self) {
        // `ArrayBuffer`
        let ab_proto = self.alloc_plain_obj();
        self.set_native_method(ab_proto, "slice", |rt, this, args| {
            let JsVal::Object(oid) = this else {
                return Err(rt.throw_str("TypeError: ArrayBuffer.slice on non-buffer"));
            };
            let ObjectKind::ArrayBuffer(buf) = &rt.heap[oid.0].kind else {
                return Err(rt.throw_str("TypeError: not an ArrayBuffer"));
            };
            let b = buf.borrow();
            let len = b.len() as i32;
            let s = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let e = resolve_rel_idx(args.get(1).map(JsVal::to_i32).unwrap_or(len), len);
            let sub = if e > s { b[s..e].to_vec() } else { Vec::new() };
            drop(b);
            let new_ab = rt.alloc_obj(
                Some(rt.object_proto),
                ObjectKind::ArrayBuffer(Rc::new(RefCell::new(sub))),
            );
            Ok(JsVal::Object(new_ab))
        });
        let ab_ctor = self.alloc_native_fn("ArrayBuffer", |rt, _, args| {
            let len = (args.first().map(JsVal::to_u32).unwrap_or(0) as usize).min(256 * 1024 * 1024);
            let id = rt.alloc_obj(
                Some(rt.object_proto),
                ObjectKind::ArrayBuffer(Rc::new(RefCell::new(vec![0u8; len]))),
            );
            Ok(JsVal::Object(id))
        });
        self.set_prop_raw(ab_ctor, "prototype", JsVal::Object(ab_proto));
        self.set_global("ArrayBuffer", JsVal::Object(ab_ctor));

        // Shared `TypedArray.prototype` methods (`set`, `subarray`, `slice`, `fill`)
        let tap = self.typed_array_proto;
        self.set_native_method(tap, "set", |rt, this, args| {
            let Some(src) = args.first() else {
                return Ok(JsVal::Undefined);
            };
            let offset = args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize;
            let vals = rt.iterable_to_vec(src)?;
            if let JsVal::Object(oid) = this
                && let ObjectKind::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                } = rt.heap[oid.0].kind.clone()
            {
                let mut b = buffer.borrow_mut();
                for (i, v) in vals.into_iter().enumerate() {
                    if offset + i < length {
                        kind.write_elem(&mut b, byte_offset, offset + i, v.to_number());
                    }
                }
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(tap, "subarray", |rt, this, args| {
            let JsVal::Object(oid) = this else {
                return Ok(JsVal::Undefined);
            };
            let ObjectKind::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } = rt.heap[oid.0].kind.clone()
            else {
                return Ok(JsVal::Undefined);
            };
            let len = length as i32;
            let s = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let e = resolve_rel_idx(
                args.get(1)
                    .filter(|v| !matches!(v, JsVal::Undefined))
                    .map(JsVal::to_i32)
                    .unwrap_or(len),
                len,
            );
            let sub_len = e.saturating_sub(s);
            let view = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer,
                    byte_offset: byte_offset + s * kind.bytes_per_element(),
                    length: sub_len,
                },
            );
            Ok(JsVal::Object(view))
        });
        self.set_native_method(tap, "slice", |rt, this, args| {
            let JsVal::Object(oid) = this else {
                return Ok(JsVal::Undefined);
            };
            let ObjectKind::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            } = rt.heap[oid.0].kind.clone()
            else {
                return Ok(JsVal::Undefined);
            };
            let len = length as i32;
            let s = resolve_rel_idx(args.first().map(JsVal::to_i32).unwrap_or(0), len);
            let e = resolve_rel_idx(
                args.get(1)
                    .filter(|v| !matches!(v, JsVal::Undefined))
                    .map(JsVal::to_i32)
                    .unwrap_or(len),
                len,
            );
            let sub_len = e.saturating_sub(s);
            let bpe = kind.bytes_per_element();
            let copy = buffer.borrow()
                [byte_offset + s * bpe..byte_offset + (s + sub_len) * bpe]
                .to_vec();
            let view = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer: Rc::new(RefCell::new(copy)),
                    byte_offset: 0,
                    length: sub_len,
                },
            );
            Ok(JsVal::Object(view))
        });
        self.set_native_method(tap, "fill", |rt, this, args| {
            let num = args.first().map(JsVal::to_number).unwrap_or(0.0);
            if let JsVal::Object(oid) = this
                && let ObjectKind::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                } = rt.heap[oid.0].kind.clone()
            {
                let mut b = buffer.borrow_mut();
                for i in 0..length {
                    kind.write_elem(&mut b, byte_offset, i, num);
                }
            }
            Ok(this)
        });

        self.set_native_method(tap, "forEach", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(JsVal::Undefined);
            };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let vals = rt.iterable_to_vec(&this)?;
            for (i, v) in vals.into_iter().enumerate() {
                let _ = rt.call_function(cb, this_arg.clone(), &[v, JsVal::Number(i as f64), this.clone()])?;
            }
            Ok(JsVal::Undefined)
        });
        self.set_native_method(tap, "map", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Ok(this);
            };
            let this_arg = args.get(1).cloned().unwrap_or(JsVal::Undefined);
            let kind = if let JsVal::Object(oid) = this
                && let ObjectKind::TypedArray { kind, .. } = rt.heap[oid.0].kind
            {
                kind
            } else {
                TypedKind::Uint8
            };
            let vals = rt.iterable_to_vec(&this)?;
            let mut out = Vec::with_capacity(vals.len());
            for (i, v) in vals.into_iter().enumerate() {
                out.push(rt.call_function(cb, this_arg.clone(), &[v, JsVal::Number(i as f64), this.clone()])?);
            }
            Ok(JsVal::Object(alloc_typed_array_from_vals(rt, kind, &out)))
        });
        self.set_native_method(tap, "indexOf", |rt, this, args| {
            let needle = args.first().map(JsVal::to_number).unwrap_or(f64::NAN);
            let vals = rt.iterable_to_vec(&this)?;
            let len = vals.len() as i32;
            let from = resolve_rel_idx(args.get(1).map(JsVal::to_i32).unwrap_or(0), len);
            for (i, v) in vals.iter().enumerate().skip(from) {
                if v.to_number() == needle {
                    return Ok(JsVal::Number(i as f64));
                }
            }
            Ok(JsVal::Number(-1.0))
        });
        self.set_native_method(tap, "includes", |rt, this, args| {
            let needle = args.first().map(JsVal::to_number).unwrap_or(f64::NAN);
            let vals = rt.iterable_to_vec(&this)?;
            Ok(JsVal::Bool(vals.iter().any(|v| {
                let n = v.to_number();
                n == needle || (n.is_nan() && needle.is_nan())
            })))
        });
        self.set_native_method(tap, "join", |rt, this, args| {
            let sep = match args.first() {
                Some(v) if !matches!(v, JsVal::Undefined) => rt.val_to_string(v),
                _ => String::from(","),
            };
            let vals = rt.iterable_to_vec(&this)?;
            let joined: Vec<String> = vals.iter().map(|v| rt.val_to_string(v)).collect();
            Ok(JsVal::str(joined.join(&sep)))
        });
        self.set_native_method(tap, "reduce", |rt, this, args| {
            let Some(JsVal::Object(cb)) = args.first().cloned() else {
                return Err(rt.throw_str("TypeError: TypedArray.reduce requires callback"));
            };
            let vals = rt.iterable_to_vec(&this)?;
            let mut idx = 0usize;
            let mut acc = if args.len() >= 2 {
                args[1].clone()
            } else if !vals.is_empty() {
                idx = 1;
                vals[0].clone()
            } else {
                return Err(rt.throw_str("TypeError: Reduce of empty TypedArray with no initial value"));
            };
            while idx < vals.len() {
                acc = rt.call_function(cb, JsVal::Undefined, &[acc, vals[idx].clone(), JsVal::Number(idx as f64), this.clone()])?;
                idx += 1;
            }
            Ok(acc)
        });
        self.set_native_method(tap, "@@iterator", |rt, this, _| {
            let vals = rt.iterable_to_vec(&this)?;
            Ok(JsVal::Object(rt.alloc_iterator(vals)))
        });

        // All 9 TypedArray constructors
        for (name, kind, fn_ptr, from_ptr, of_ptr) in [
            ("Int8Array", TypedKind::Int8, construct_ta::<0> as NativeFn, construct_ta_from::<0> as NativeFn, construct_ta_of::<0> as NativeFn),
            ("Uint8Array", TypedKind::Uint8, construct_ta::<1> as NativeFn, construct_ta_from::<1> as NativeFn, construct_ta_of::<1> as NativeFn),
            ("Uint8ClampedArray", TypedKind::Uint8Clamped, construct_ta::<2> as NativeFn, construct_ta_from::<2> as NativeFn, construct_ta_of::<2> as NativeFn),
            ("Int16Array", TypedKind::Int16, construct_ta::<3> as NativeFn, construct_ta_from::<3> as NativeFn, construct_ta_of::<3> as NativeFn),
            ("Uint16Array", TypedKind::Uint16, construct_ta::<4> as NativeFn, construct_ta_from::<4> as NativeFn, construct_ta_of::<4> as NativeFn),
            ("Int32Array", TypedKind::Int32, construct_ta::<5> as NativeFn, construct_ta_from::<5> as NativeFn, construct_ta_of::<5> as NativeFn),
            ("Uint32Array", TypedKind::Uint32, construct_ta::<6> as NativeFn, construct_ta_from::<6> as NativeFn, construct_ta_of::<6> as NativeFn),
            ("Float32Array", TypedKind::Float32, construct_ta::<7> as NativeFn, construct_ta_from::<7> as NativeFn, construct_ta_of::<7> as NativeFn),
            ("Float64Array", TypedKind::Float64, construct_ta::<8> as NativeFn, construct_ta_from::<8> as NativeFn, construct_ta_of::<8> as NativeFn),
        ] {
            let ctor = self.alloc_native_fn(name, fn_ptr);
            self.set_prop_raw(ctor, "prototype", JsVal::Object(tap));
            self.set_prop_raw(
                ctor,
                "BYTES_PER_ELEMENT",
                JsVal::Number(kind.bytes_per_element() as f64),
            );
            self.set_native_method(ctor, "from", from_ptr);
            self.set_native_method(ctor, "of", of_ptr);
            self.set_global(name, JsVal::Object(ctor));
        }

        // `DataView`
        let dvp = self.dataview_proto;
        self.set_native_method(dvp, "getUint8", |rt, this, a| dv_get(rt, this, a, 1, false, false));
        self.set_native_method(dvp, "getInt8", |rt, this, a| dv_get(rt, this, a, 1, true, false));
        self.set_native_method(dvp, "getUint16", |rt, this, a| dv_get(rt, this, a, 2, false, false));
        self.set_native_method(dvp, "getInt16", |rt, this, a| dv_get(rt, this, a, 2, true, false));
        self.set_native_method(dvp, "getUint32", |rt, this, a| dv_get(rt, this, a, 4, false, false));
        self.set_native_method(dvp, "getInt32", |rt, this, a| dv_get(rt, this, a, 4, true, false));
        self.set_native_method(dvp, "getFloat32", |rt, this, a| dv_get(rt, this, a, 4, false, true));
        self.set_native_method(dvp, "getFloat64", |rt, this, a| dv_get(rt, this, a, 8, false, true));
        self.set_native_method(dvp, "setUint8", |rt, this, a| dv_set(rt, this, a, 1, false));
        self.set_native_method(dvp, "setInt8", |rt, this, a| dv_set(rt, this, a, 1, false));
        self.set_native_method(dvp, "setUint16", |rt, this, a| dv_set(rt, this, a, 2, false));
        self.set_native_method(dvp, "setInt16", |rt, this, a| dv_set(rt, this, a, 2, false));
        self.set_native_method(dvp, "setUint32", |rt, this, a| dv_set(rt, this, a, 4, false));
        self.set_native_method(dvp, "setInt32", |rt, this, a| dv_set(rt, this, a, 4, false));
        self.set_native_method(dvp, "setFloat32", |rt, this, a| dv_set(rt, this, a, 4, true));
        self.set_native_method(dvp, "setFloat64", |rt, this, a| dv_set(rt, this, a, 8, true));

        let dv_ctor = self.alloc_native_fn("DataView", |rt, _, args| {
            let Some(JsVal::Object(ab_id)) = args.first() else {
                return Err(rt.throw_str("TypeError: DataView requires an ArrayBuffer"));
            };
            let ObjectKind::ArrayBuffer(buf) = rt.heap[ab_id.0].kind.clone() else {
                return Err(rt.throw_str("TypeError: DataView first argument must be ArrayBuffer"));
            };
            let total = buf.borrow().len();
            let off = (args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize).min(total);
            let len = args
                .get(2)
                .map(|v| (v.to_u32() as usize).min(total - off))
                .unwrap_or(total - off);
            let id = rt.alloc_obj(
                Some(rt.dataview_proto),
                ObjectKind::DataView {
                    buffer: buf,
                    byte_offset: off,
                    byte_length: len,
                },
            );
            Ok(JsVal::Object(id))
        });
        self.set_prop_raw(dv_ctor, "prototype", JsVal::Object(dvp));
        self.set_global("DataView", JsVal::Object(dv_ctor));

        // `TextEncoder` & `TextDecoder` (essential for JS <-> WebAssembly UTF-8 strings!)
        let te_ctor = self.alloc_native_fn("TextEncoder", |rt, _, _| {
            let obj = rt.alloc_plain_obj();
            rt.set_prop_raw(obj, "encoding", JsVal::str("utf-8"));
            rt.set_native_method(obj, "encode", |rt, _, args| {
                let s = args.first().map(|v| rt.val_to_string(v)).unwrap_or_default();
                let bytes = s.into_bytes();
                let len = bytes.len();
                let ta = rt.alloc_obj(
                    Some(rt.typed_array_proto),
                    ObjectKind::TypedArray {
                        kind: TypedKind::Uint8,
                        buffer: Rc::new(RefCell::new(bytes)),
                        byte_offset: 0,
                        length: len,
                    },
                );
                Ok(JsVal::Object(ta))
            });
            Ok(JsVal::Object(obj))
        });
        self.set_global("TextEncoder", JsVal::Object(te_ctor));

        let td_ctor = self.alloc_native_fn("TextDecoder", |rt, _, _| {
            let obj = rt.alloc_plain_obj();
            rt.set_prop_raw(obj, "encoding", JsVal::str("utf-8"));
            rt.set_native_method(obj, "decode", |rt, _, args| {
                let bytes = args
                    .first()
                    .and_then(|v| rt.extract_buffer_source(v))
                    .unwrap_or_default();
                Ok(JsVal::str(String::from_utf8_lossy(&bytes)))
            });
            Ok(JsVal::Object(obj))
        });
        self.set_global("TextDecoder", JsVal::Object(td_ctor));
    }
}

fn typed_kind_from_id(id: u8) -> TypedKind {
    match id {
        0 => TypedKind::Int8,
        1 => TypedKind::Uint8,
        2 => TypedKind::Uint8Clamped,
        3 => TypedKind::Int16,
        4 => TypedKind::Uint16,
        5 => TypedKind::Int32,
        6 => TypedKind::Uint32,
        7 => TypedKind::Float32,
        _ => TypedKind::Float64,
    }
}

fn alloc_typed_array_from_vals(rt: &mut JsRuntime, kind: TypedKind, vals: &[JsVal]) -> ObjId {
    let bpe = kind.bytes_per_element();
    let mut raw = vec![0u8; vals.len() * bpe];
    for (i, v) in vals.iter().enumerate() {
        kind.write_elem(&mut raw, 0, i, v.to_number());
    }
    rt.alloc_obj(
        Some(rt.typed_array_proto),
        ObjectKind::TypedArray {
            kind,
            buffer: Rc::new(RefCell::new(raw)),
            byte_offset: 0,
            length: vals.len(),
        },
    )
}

fn construct_ta_from<const KIND_ID: u8>(
    rt: &mut JsRuntime,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let kind = typed_kind_from_id(KIND_ID);
    let src = args.first().cloned().unwrap_or(JsVal::Undefined);
    let mut vals = rt.iterable_to_vec(&src)?;
    if let Some(JsVal::Object(map_fn)) = args.get(1).cloned()
        && matches!(rt.heap[map_fn.0].kind, ObjectKind::Function(_))
    {
        let this_arg = args.get(2).cloned().unwrap_or(JsVal::Undefined);
        let mut mapped = Vec::with_capacity(vals.len());
        for (i, v) in vals.into_iter().enumerate() {
            mapped.push(rt.call_function(map_fn, this_arg.clone(), &[v, JsVal::Number(i as f64)])?);
        }
        vals = mapped;
    }
    Ok(JsVal::Object(alloc_typed_array_from_vals(rt, kind, &vals)))
}

fn construct_ta_of<const KIND_ID: u8>(
    rt: &mut JsRuntime,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let kind = typed_kind_from_id(KIND_ID);
    Ok(JsVal::Object(alloc_typed_array_from_vals(rt, kind, args)))
}

fn construct_ta<const KIND_ID: u8>(
    rt: &mut JsRuntime,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let kind = typed_kind_from_id(KIND_ID);
    let bpe = kind.bytes_per_element();

    match args.first() {
        None => {
            let id = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer: Rc::new(RefCell::new(Vec::new())),
                    byte_offset: 0,
                    length: 0,
                },
            );
            Ok(JsVal::Object(id))
        }
        Some(JsVal::Object(oid))
            if matches!(rt.heap[oid.0].kind, ObjectKind::ArrayBuffer(_)) =>
        {
            let ObjectKind::ArrayBuffer(shared_buf) = rt.heap[oid.0].kind.clone() else {
                unreachable!()
            };
            let total_bytes = shared_buf.borrow().len();
            let byte_off = (args.get(1).map(JsVal::to_u32).unwrap_or(0) as usize).min(total_bytes);
            let avail_elems = (total_bytes - byte_off) / bpe;
            let len = args
                .get(2)
                .filter(|v| !matches!(v, JsVal::Undefined))
                .map(|v| (v.to_u32() as usize).min(avail_elems))
                .unwrap_or(avail_elems);
            let id = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer: shared_buf,
                    byte_offset: byte_off,
                    length: len,
                },
            );
            Ok(JsVal::Object(id))
        }
        Some(arg @ JsVal::Object(_)) => {
            let vals = rt.iterable_to_vec(arg)?;
            let len = vals.len();
            let mut raw = vec![0u8; len * bpe];
            for (i, v) in vals.into_iter().enumerate() {
                kind.write_elem(&mut raw, 0, i, v.to_number());
            }
            let id = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer: Rc::new(RefCell::new(raw)),
                    byte_offset: 0,
                    length: len,
                },
            );
            Ok(JsVal::Object(id))
        }
        Some(len_val) => {
            let len = (len_val.to_u32() as usize).min(64 * 1024 * 1024);
            let id = rt.alloc_obj(
                Some(rt.typed_array_proto),
                ObjectKind::TypedArray {
                    kind,
                    buffer: Rc::new(RefCell::new(vec![0u8; len * bpe])),
                    byte_offset: 0,
                    length: len,
                },
            );
            Ok(JsVal::Object(id))
        }
    }
}

fn dv_get(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    width: usize,
    signed: bool,
    is_float: bool,
) -> Result<JsVal, JsVal> {
    let JsVal::Object(oid) = this else {
        return Err(rt.throw_str("TypeError: DataView method on non-DataView"));
    };
    let ObjectKind::DataView {
        buffer,
        byte_offset,
        byte_length,
    } = &rt.heap[oid.0].kind
    else {
        return Err(rt.throw_str("TypeError: invalid DataView"));
    };
    let rel = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
    let little = args.get(1).map(JsVal::to_bool).unwrap_or(false);
    if rel + width > *byte_length {
        return Err(rt.throw_str("RangeError: DataView offset out of bounds"));
    }
    let b = buffer.borrow();
    let s = &b[*byte_offset + rel..*byte_offset + rel + width];
    let val = match (width, signed, is_float, little) {
        (1, false, false, _) => s[0] as f64,
        (1, true, false, _) => (s[0] as i8) as f64,
        (2, false, false, true) => u16::from_le_bytes([s[0], s[1]]) as f64,
        (2, false, false, false) => u16::from_be_bytes([s[0], s[1]]) as f64,
        (2, true, false, true) => i16::from_le_bytes([s[0], s[1]]) as f64,
        (2, true, false, false) => i16::from_be_bytes([s[0], s[1]]) as f64,
        (4, false, false, true) => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (4, false, false, false) => u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (4, true, false, true) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (4, true, false, false) => i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (4, _, true, true) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (4, _, true, false) => f32::from_be_bytes([s[0], s[1], s[2], s[3]]) as f64,
        (8, _, true, true) => {
            f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
        }
        (8, _, true, false) => {
            f64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
        }
        _ => 0.0,
    };
    Ok(JsVal::Number(val))
}

fn dv_set(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    width: usize,
    is_float: bool,
) -> Result<JsVal, JsVal> {
    let JsVal::Object(oid) = this else {
        return Err(rt.throw_str("TypeError: DataView method on non-DataView"));
    };
    let ObjectKind::DataView {
        buffer,
        byte_offset,
        byte_length,
    } = rt.heap[oid.0].kind.clone()
    else {
        return Err(rt.throw_str("TypeError: invalid DataView"));
    };
    let rel = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
    let num = args.get(1).map(JsVal::to_number).unwrap_or(0.0);
    let little = args.get(2).map(JsVal::to_bool).unwrap_or(false);
    if rel + width > byte_length {
        return Err(rt.throw_str("RangeError: DataView offset out of bounds"));
    }
    let mut b = buffer.borrow_mut();
    let dst = &mut b[byte_offset + rel..byte_offset + rel + width];
    match (width, is_float, little) {
        (1, false, _) => dst[0] = num as i64 as u8,
        (2, false, true) => dst.copy_from_slice(&(num as i64 as u16).to_le_bytes()),
        (2, false, false) => dst.copy_from_slice(&(num as i64 as u16).to_be_bytes()),
        (4, false, true) => dst.copy_from_slice(&(num as i64 as u32).to_le_bytes()),
        (4, false, false) => dst.copy_from_slice(&(num as i64 as u32).to_be_bytes()),
        (4, true, true) => dst.copy_from_slice(&(num as f32).to_le_bytes()),
        (4, true, false) => dst.copy_from_slice(&(num as f32).to_be_bytes()),
        (8, true, true) => dst.copy_from_slice(&num.to_le_bytes()),
        (8, true, false) => dst.copy_from_slice(&num.to_be_bytes()),
        _ => {}
    }
    Ok(JsVal::Undefined)
}

pub fn format_js_number(n: f64) -> String {
    if n.is_nan() {
        String::from("NaN")
    } else if n == f64::INFINITY {
        String::from("Infinity")
    } else if n == f64::NEG_INFINITY {
        String::from("-Infinity")
    } else if n == 0.0 {
        String::from("0")
    } else {
        format!("{n}")
    }
}

fn resolve_rel_idx(idx: i32, len: i32) -> usize {
    if idx < 0 {
        (len + idx).max(0) as usize
    } else {
        idx.min(len).max(0) as usize
    }
}

fn parse_js_float_prefix(s: &str) -> f64 {
    let t = s.trim_start();
    let mut end = 0usize;
    let bytes = t.as_bytes();
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let mut dot = false;
    while end < bytes.len() {
        if bytes[end].is_ascii_digit() {
            end += 1;
        } else if bytes[end] == b'.' && !dot {
            dot = true;
            end += 1;
        } else if (bytes[end] == b'e' || bytes[end] == b'E') && end > 0 {
            end += 1;
            if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
                end += 1;
            }
        } else {
            break;
        }
    }
    t[..end].parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_js_int(s: &str, mut radix: i32) -> f64 {
    let mut t = s.trim_start();
    let mut sign = 1.0f64;
    if let Some(r) = t.strip_prefix('-') {
        sign = -1.0;
        t = r;
    } else if let Some(r) = t.strip_prefix('+') {
        t = r;
    }
    if (radix == 0 || radix == 16)
        && let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))
    {
        t = hex;
        radix = 16;
    }
    if radix == 0 {
        radix = 10;
    }
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let mut val = 0.0f64;
    let mut any = false;
    for ch in t.chars() {
        if let Some(d) = ch.to_digit(radix as u32) {
            val = val * (radix as f64) + (d as f64);
            any = true;
        } else {
            break;
        }
    }
    if any { sign * val } else { f64::NAN }
}

fn epoch_ms_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Exact Howard Hinnant civil-to-days since Unix epoch (1970-01-01 = 0).
fn days_from_civil(year: i64, month1: i64, day1: i64) -> i64 {
    let y = year - i64::from(month1 <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month1 + if month1 > 2 { -3 } else { 9 }) + 2) / 5 + day1 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Exact Howard Hinnant days-since-Unix-epoch to `(year, month1..=12, day1..=31)`.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

fn make_date_utc_ms(args: &[JsVal]) -> f64 {
    let get_int = |idx: usize, default: f64| -> Option<i64> {
        let v = match args.get(idx) {
            Some(x) => x.to_number(),
            None => default,
        };
        if !v.is_finite() {
            return None;
        }
        Some(v.trunc() as i64)
    };
    let Some(raw_y) = get_int(0, 1970.0) else {
        return f64::NAN;
    };
    let Some(raw_m) = get_int(1, 0.0) else {
        return f64::NAN;
    };
    let Some(d) = get_int(2, 1.0) else {
        return f64::NAN;
    };
    let Some(h) = get_int(3, 0.0) else {
        return f64::NAN;
    };
    let Some(min) = get_int(4, 0.0) else {
        return f64::NAN;
    };
    let Some(sec) = get_int(5, 0.0) else {
        return f64::NAN;
    };
    let Some(ms) = get_int(6, 0.0) else {
        return f64::NAN;
    };
    let mut yr = if (0..=99).contains(&raw_y) {
        1900 + raw_y
    } else {
        raw_y
    };
    yr += raw_m.div_euclid(12);
    let m1 = raw_m.rem_euclid(12) + 1;
    let days = days_from_civil(yr, m1, 1) + (d - 1);
    let total_ms = (((days * 24 + h) * 60 + min) * 60 + sec) * 1000 + ms;
    total_ms as f64
}

fn date_year_from_ms(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    civil_from_days(days).0 as f64
}

fn date_month_from_ms(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    (civil_from_days(days).1 - 1) as f64
}

fn date_day_of_month_from_ms(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    civil_from_days(days).2 as f64
}

fn date_weekday_from_ms(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    // 1970-01-01 was Thursday (4)
    (days + 4).rem_euclid(7) as f64
}

fn json_stringify_val(rt: &mut JsRuntime, val: &JsVal, depth: usize) -> String {
    if depth > 16 {
        return String::from("null");
    }
    match val {
        JsVal::Undefined | JsVal::Null => String::from("null"),
        JsVal::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        JsVal::Number(n) => {
            if n.is_finite() {
                format_js_number(*n)
            } else {
                String::from("null")
            }
        }
        JsVal::Str(s) => escape_json_str(s),
        JsVal::Symbol(_) => String::from("null"),
        JsVal::Object(oid) => match rt.heap[oid.0].kind.clone() {
            ObjectKind::Array(items) => {
                let parts: Vec<String> = items
                    .iter()
                    .map(|x| json_stringify_val(rt, x, depth + 1))
                    .collect();
                format!("[{}]", parts.join(","))
            }
            ObjectKind::Ordinary => {
                let keys = rt.enumerable_keys(val);
                let mut pairs = Vec::with_capacity(keys.len());
                for k in keys {
                    if let Ok(v) = rt.get_prop(val, &k) {
                        if matches!(v, JsVal::Undefined) {
                            continue;
                        }
                        if let JsVal::Object(vid) = &v
                            && matches!(rt.heap[vid.0].kind, ObjectKind::Function(_))
                        {
                            continue;
                        }
                        pairs.push(format!(
                            "{}:{}",
                            escape_json_str(&k),
                            json_stringify_val(rt, &v, depth + 1)
                        ));
                    }
                }
                format!("{{{}}}", pairs.join(","))
            }
            _ => String::from("{}"),
        },
    }
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn json_parse_str(rt: &mut JsRuntime, src: &str) -> Result<JsVal, JsVal> {
    let mut idx = 0usize;
    let val = parse_json_rec(rt, src, &mut idx)?;
    Ok(val)
}

fn parse_json_rec(rt: &mut JsRuntime, s: &str, i: &mut usize) -> Result<JsVal, JsVal> {
    let b = s.as_bytes();
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
    if *i >= b.len() {
        return Err(rt.throw_str("SyntaxError: Unexpected end of JSON input"));
    }
    match b[*i] {
        b'n' if s[*i..].starts_with("null") => {
            *i += 4;
            Ok(JsVal::Null)
        }
        b't' if s[*i..].starts_with("true") => {
            *i += 4;
            Ok(JsVal::Bool(true))
        }
        b'f' if s[*i..].starts_with("false") => {
            *i += 5;
            Ok(JsVal::Bool(false))
        }
        b'"' => {
            let str_v = parse_json_string(rt, s, i)?;
            Ok(JsVal::str(str_v))
        }
        b'[' => {
            *i += 1;
            let mut items = Vec::new();
            loop {
                while *i < b.len() && b[*i].is_ascii_whitespace() {
                    *i += 1;
                }
                if *i < b.len() && b[*i] == b']' {
                    *i += 1;
                    break;
                }
                items.push(parse_json_rec(rt, s, i)?);
                while *i < b.len() && b[*i].is_ascii_whitespace() {
                    *i += 1;
                }
                if *i < b.len() && b[*i] == b',' {
                    *i += 1;
                } else if *i < b.len() && b[*i] == b']' {
                    *i += 1;
                    break;
                } else {
                    return Err(rt.throw_str("SyntaxError: Expected ',' or ']' in JSON array"));
                }
            }
            Ok(JsVal::Object(rt.alloc_array(items)))
        }
        b'{' => {
            *i += 1;
            let obj = rt.alloc_plain_obj();
            loop {
                while *i < b.len() && b[*i].is_ascii_whitespace() {
                    *i += 1;
                }
                if *i < b.len() && b[*i] == b'}' {
                    *i += 1;
                    break;
                }
                let key = parse_json_string(rt, s, i)?;
                while *i < b.len() && b[*i].is_ascii_whitespace() {
                    *i += 1;
                }
                if *i >= b.len() || b[*i] != b':' {
                    return Err(rt.throw_str("SyntaxError: Expected ':' in JSON object"));
                }
                *i += 1;
                let val = parse_json_rec(rt, s, i)?;
                rt.set_prop_raw(obj, &key, val);
                while *i < b.len() && b[*i].is_ascii_whitespace() {
                    *i += 1;
                }
                if *i < b.len() && b[*i] == b',' {
                    *i += 1;
                } else if *i < b.len() && b[*i] == b'}' {
                    *i += 1;
                    break;
                } else {
                    return Err(rt.throw_str("SyntaxError: Expected ',' or '}' in JSON object"));
                }
            }
            Ok(JsVal::Object(obj))
        }
        _ => {
            let st = *i;
            if b[*i] == b'-' {
                *i += 1;
            }
            while *i < b.len()
                && (b[*i].is_ascii_digit()
                    || b[*i] == b'.'
                    || b[*i] == b'e'
                    || b[*i] == b'E'
                    || b[*i] == b'+'
                    || b[*i] == b'-')
            {
                *i += 1;
            }
            let n = s[st..*i]
                .parse::<f64>()
                .map_err(|_| rt.throw_str("SyntaxError: Invalid JSON number"))?;
            Ok(JsVal::Number(n))
        }
    }
}

fn parse_json_string(rt: &mut JsRuntime, s: &str, i: &mut usize) -> Result<String, JsVal> {
    let b = s.as_bytes();
    if *i >= b.len() || b[*i] != b'"' {
        return Err(rt.throw_str("SyntaxError: Expected JSON string"));
    }
    *i += 1;
    let mut out = String::new();
    while *i < b.len() {
        if b[*i] == b'"' {
            *i += 1;
            return Ok(out);
        }
        if b[*i] == b'\\' {
            *i += 1;
            if *i >= b.len() {
                break;
            }
            match b[*i] {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'u' if *i + 4 < b.len() => {
                    let cp = u32::from_str_radix(&s[*i + 1..*i + 5], 16).unwrap_or(0xFFFD);
                    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    *i += 4;
                }
                other => out.push(other as char),
            }
            *i += 1;
            continue;
        }
        let ch = s[*i..].chars().next().unwrap();
        out.push(ch);
        *i += ch.len_utf8();
    }
    Err(rt.throw_str("SyntaxError: Unterminated JSON string"))
}
