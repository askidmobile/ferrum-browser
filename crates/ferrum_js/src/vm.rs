//! ES6+ JavaScript Virtual Machine, Closure Interpreter, Microtask Promise Queue,
//! and Built-in Standard Library (`Object`, `Array`, `String`, `Math`, `JSON`, `Date`,
//! `Promise`, `Map`, `Set`, `ArrayBuffer`, `DataView`, `TypedArray`s, `TextEncoder`/`Decoder`).

pub(crate) mod coroutine;
pub use coroutine::generator::State as GeneratorState;
mod json;
mod objects;
mod object_literal;
mod intrinsics;
mod iteration;
pub(crate) use iteration::Cursor as AsyncCursor;
mod disposal;
pub use disposal::State as ResourceState;
mod arguments;
pub(crate) mod assignment;
pub use iteration::IteratorState;
mod classes;
mod descriptor;
mod proxy_object;
mod proxy;
mod patterns;
mod primitives;
mod scopes;
mod strings;
pub(crate) use strings::as_text;
pub(crate) mod symbols;
mod binary;
pub(crate) mod numbers;
#[cfg(feature="conformance")]
mod test_agents;
#[cfg(feature="conformance")]
mod test262;
pub(crate) mod atomics;
mod buffers;
pub(crate) mod bigints;
mod numeric_vm;
pub use numeric_vm::uses_native_vm;
pub mod jit;
pub(crate) mod numeric_loop;
pub(crate) mod numeric_fn;
mod math;
mod timers;
#[cfg(test)]
mod checkpoints;
pub(crate) mod keyed;
pub(crate) mod weak;
mod shape;
use shape::{Shape, MAX_SHAPES};
pub use timers::TimerTask;
pub use json::json_parse_str;
pub(crate) use json::background as async_json;
pub(crate) use json::stringify as json_stringify;
mod modules;
pub use modules::javascript_mime;
pub mod perf;
pub use perf::{
    HeapMemoryStats, JsTickTelemetry, LONG_TASK_RING_CAP, LONG_TASK_THRESHOLD_US, LongTaskRecord,
    PerfStage, SLOW_FRAME_THRESHOLD_US, TimerTraceRecord,
};
pub(crate) use perf::ScheduledTiming;

pub const TASK_STEP_BUDGET: usize = 1_500_000_000;
/// Dedicated workers run on their own OS thread and are terminated through
/// the interrupt ticket, so CPU-bound library work (e.g. proof-of-work solvers
/// in anti-bot widgets) must not be aborted by the UI task cap.
pub(crate) const WORKER_TASK_STEP_BUDGET: usize = (usize::MAX / 2) & !1023;
/// One-time budget for the first catch or finally entered after a run
/// exhausted its budget, so cleanup and fallback paths still execute.
/// The grant is never renewed: once spent, every later budget request
/// fails again, so endless recovery loops still terminate.
const CATCH_GRACE_STEP_BUDGET: usize = TASK_STEP_BUDGET / 64;

/// v2 execution-path switch (plan §2.3, stage 1 item 5): `FERRUM_V2=on`
/// lazily compiles and runs eligible user functions on the register
/// bytecode interpreter; any other value keeps the default AST paths. The
/// flag reads once per runtime and is overridable from tests/differential
/// tooling through [`JsRuntime::set_v2_mode`].
fn v2_mode_from_env() -> bool {
    matches!(
        std::env::var("FERRUM_V2").as_deref(),
        Ok("on") | Ok("1") | Ok("true")
    )
}

mod promise;
pub(crate) mod wasm;
mod chain;
mod calls;
pub(crate) mod quick;
pub use quick::coverage::{QuickCoverage, coverage_enabled, format_coverage, take_coverage};
pub use quick::profile::{CompileProfile, FallbackReason, FunctionCost, FunctionProfile};
pub use quick::{QuickMode, quick_mode};
use quick::profile::Path as DispatchPath;
mod reclaim;
pub use reclaim::{GenerationalGcStats, IncrementalPhaseSnapshot, MinorGcStats};
pub(crate) mod array;

use crate::ast::*;
#[cfg(test)]
use crate::parser::parse_script;
use crate::parser::{
    MAX_AST_BYTES, parse_script_with_budget, parse_script_with_origin_and_size, PreParsedScript,
};
use crate::value::*;
use ferrum_html::{Document, NodeId};
use ferrum_image::ImageResource;
use ferrum_net::{HttpClient, Url};
use ferrum_render::{Canvas2dContext, FontSystem};
use ferrum_webgl::WebGlContext;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static NEXT_RUNTIME_ID: AtomicU16 = AtomicU16::new(1);

fn alloc_runtime_id() -> u16 {
    loop {
        let id = NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[derive(Clone)]
pub struct FrameLoadResult {
    pub frame_nid: NodeId,
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub transfer: Option<crate::requests::Transfer>,
}

#[derive(Clone)]
pub struct Microtask {
    pub handler: Option<ObjId>,
    pub arg: JsVal,
    pub is_reject: bool,
    pub target: ReactionTarget,
}

enum Job {
    Promise(Microtask),
    Thenable { promise: ObjId, then: ObjId, receiver: ObjId },
    Callback(ObjId),
    CallbackValue(ObjId, JsVal),
    Mutations,
}


enum StmtFlow {
    Empty,
    Normal(JsVal),
    Return(JsVal),
    Tail(calls::Call),
    Break(Option<String>,Option<JsVal>),
    Continue(Option<String>,Option<JsVal>),
}

impl StmtFlow {
    // UpdateEmpty: a declaration with no completion value preserves the
    // previous one. A statement that actually evaluates to undefined does not.
    fn updated(self, previous:Option<JsVal>)->Self {
        match self {
            Self::Empty => previous.map_or(Self::Empty, Self::Normal),
            Self::Break(label,None)=> Self::Break(label,previous),
            Self::Continue(label,None)=>Self::Continue(label,previous),
            other=>other
        }
    }
    fn statement(self)->Self { self.updated(Some(JsVal::Undefined)) }
    fn loop_value(self,label:Option<&String>,last:&mut JsVal)->Result<bool,Self>{
        match self {
            Self::Normal(v)=> {*last=v; Ok(false)}
            Self::Empty=>Ok(false),
            Self::Continue(l,v) if l.is_none() || l.as_ref()==label=>{
                if let Some(v)=v{*last=v}
                Ok(false)
            }
            Self::Break(l,v) if l.is_none() || l.as_ref()==label=>{
                if let Some(v)=v{*last=v}
                Ok(true)
            }
            other=>Err(other.updated(Some(last.clone())))
        }
    }
}

#[derive(Clone)]
pub(crate) struct CallFrame {
    pub fn_obj: Option<ObjId>,
    pub label: Option<&'static str>,
    pub origin: Option<Arc<ScriptOrigin>>,
    pub pos: u32,
    pub is_constructor: bool,
    // True when the frame has source positions (script/eval or a user
    // function with a source span) and may receive set_frame_pos updates.
    pub positioned: bool,
}

#[derive(Debug, Clone)]
pub struct PendingDynamicScript {
    pub node: NodeId,
    pub request: ferrum_net::HttpRequest,
    pub ordered: bool,
}

#[derive(Debug, Clone)]
pub enum PendingWrittenScript {
    External {
        node: NodeId,
        request: ferrum_net::HttpRequest,
    },
    Inline {
        node: NodeId,
        code: String,
    },
}

pub struct SavedCurrentScript {
    prev_global: Option<NodeId>,
    doc_slot: Option<(NodeId, Option<NodeId>)>,
}

/// Cumulative and last-cycle garbage-collection telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcStats {
    pub collections: u64,
    pub last_pause_us: u64,
    pub max_pause_us: u64,
    pub last_live_objects: usize,
    pub last_live_envs: usize,
    /// Occupied object slots visited slot-by-slot during the last sweep.
    /// Slots in wholly dead chunks are released as a unit and not counted.
    pub last_swept_slots: usize,
    pub last_dropped_chunks: usize,
    pub last_deferred_chunks: usize,
    pub last_deferred_buffers: usize,
    /// Exact heap accounting snapshot after the last collection: live
    /// objects/envs, page/slot counts, property/string/array/env bytes and
    /// the deferred-release queue. Peak fields are high-water marks for the
    /// runtime (since creation), not just the last cycle.
    pub last_memory: perf::HeapMemoryStats,
}

pub struct JsRuntime {
    pub heap: HeapArena,
    pub envs: Vec<LexEnv>,
    pub global_obj: ObjId,
    pub global_env: EnvId,

    pub object_proto: ObjId,
    pub function_proto: ObjId,
    pub array_proto: ObjId,
    pub string_proto: ObjId,
    pub number_proto: ObjId,
    bigint_proto: ObjId,
    pub promise_proto: ObjId,
    promise_ctor: ObjId,
    pub(crate) error_prototypes: [ObjId;12],
    pub typed_array_proto: ObjId,
    buffer_objects: binary::Buffers,
    buffer_limits: buffers::Registry,
    pub(crate) wasm_shared_buffers: FxHashMap<ObjId, (ObjId, usize)>,
    pub(crate) wasm_gc_wrappers: FxHashMap<usize, (std::rc::Weak<ferrum_wasm::GcObject>, ObjId)>,
    pub(crate) wasm_js_exceptions:
        FxHashMap<u32, (std::rc::Weak<ferrum_wasm::WasmException>, JsVal)>,
    pub(crate) next_wasm_js_exn: u32,
    atomic_waits: Vec<atomics::Pending>,
    #[cfg(feature="conformance")]
    test_agent:Option<Box<test_agents::Agent>>,
    classes: classes::State,
    pub dataview_proto: ObjId,
    pub map_proto: ObjId,
    pub set_proto: ObjId,
    pub dom_proto: ObjId,
    pub(crate) dom_interfaces: FxHashMap<&'static str, ObjId>,
    pub canvas2d_proto: ObjId,
    pub webgl_proto: ObjId,

    pub doc: Document,
    pub(crate) page_visible: bool,
    pub(crate) page_focused: bool,
    /// Host-set flag: the document still has pending parser work, scripts,
    /// images or subframe loads. While it stands, a visible page's drains
    /// get a finite slice even without rAF, animation or media demand,
    /// so paint and input are serviced between portions during load.
    pub page_loading: bool,
    pub base_url: Url,
    pub document_base_url: Url,
    pub(crate) created_scripts: std::collections::HashSet<NodeId>,
    /// Script nodes of a document replaced by `document.open()`: queued
    /// parser scripts must not run against the new document (Chrome 159).
    pub(crate) invalidated_scripts: std::collections::HashSet<NodeId>,
    /// Documents whose parser-blocking script is executing (including its
    /// load event and microtask checkpoint): `document.open()` on such a
    /// document is a no-op while its parser is active (Chrome 159).
    pub(crate) active_parser_docs: Vec<NodeId>,
    /// Parser-blocking scripts queued outside the root ordered queue (in-heap
    /// child realms): the host wraps their execution with `begin_parser_script`.
    pub(crate) parser_blocking_scripts: std::collections::HashSet<NodeId>,
    pub(crate) force_async_scripts: std::collections::HashSet<NodeId>,
    pub(crate) script_parser_docs: FxHashMap<NodeId, NodeId>,
    pub(crate) script_prep_docs: FxHashMap<NodeId, NodeId>,
    pub(crate) doc_current_scripts: FxHashMap<NodeId, NodeId>,
    /// Per-document `Document.designMode` state ("on" when present).
    pub(crate) design_mode_docs: FxHashMap<NodeId, bool>,
    pub pending_scripts: Vec<PendingDynamicScript>,
    pub written_scripts: VecDeque<PendingWrittenScript>,
    /// Root document whose `document.close()` events wait for the written
    /// script queue to drain (deferred by the host after scripts finish).
    pub pending_root_close: Option<NodeId>,
    pub http_client: HttpClient,
    pub fonts: FontSystem,
    pub images: HashMap<String, ImageResource>,
    pub(crate) image_tasks: crate::images::ImageTasks,
    pub view: crate::view::View,
    pub(crate) dom_queries: crate::web_apis::selectors::Cache,
    /// True while the embedder is handling active user input (scroll/wheel);
    /// idle callbacks yield until the input burst settles.
    pub suppress_idle: bool,
    /// Optional tight frame deadline (in `now_ms()` units) active while
    /// servicing a scroll frame so microtask/observer/passive-wheel drains stay bounded.
    pub(crate) scroll_deadline: Option<f64>,
    /// Deadline (in `now_ms()` units) of the current host frame turn shared by
    /// timers, rAF, microtask checkpoints, observers and idle callbacks.
    pub(crate) turn_deadline: Option<f64>,
    pub node_bounds: HashMap<NodeId, (f32, f32, f32, f32)>,
    pub viewport_size: (f32, f32),
    /// Physical screen size and work area (`width`, `height`, `availWidth`, `availHeight`).
    pub screen_size: (f32, f32, f32, f32),
    pub visual_viewport: Option<ObjId>,
    pub scroll_pos: (f32, f32),

    pub dom_wrappers: FxHashMap<NodeId, ObjId>,
    pub(crate) style_sheets: FxHashMap<NodeId, ObjId>,
    pub(crate) attribute_maps: FxHashMap<NodeId, ObjId>,
    pub(crate) dom_collections: FxHashMap<(NodeId, &'static str), ObjId>,
    pub(crate) attributes: FxHashMap<(NodeId, Option<String>, String), ObjId>,
    pub iframe_docs: HashMap<NodeId, NodeId>,
    pub frames: crate::frames::FrameState,
    pub(crate) realms: crate::realms::RealmTable,
    pub frame_tx: std::sync::mpsc::Sender<FrameLoadResult>,
    pub frame_rx: std::sync::mpsc::Receiver<FrameLoadResult>,
    pub loaded_frame_urls: HashMap<NodeId, String>,
    pub pending_frame_count: usize,
    pub(crate) in_flight_frames: HashMap<u64, crate::requests::Transfer>,
    pub(crate) frame_activity_gen: u64,
    pub current_script: Option<NodeId>,
    pub(crate) write_cursors: HashMap<NodeId, NodeId>,
    reporting_error: bool,
    pub(crate) open_doc_buffers: HashMap<NodeId, crate::document_write::WriteStream>,
    pub(crate) next_write_stream_generation: u64,
    /// Last write-stream generation handed out per document by
    /// `document.open()`: close-event dispatch compares it to detect a
    /// replacement stream even after that stream has already closed.
    pub(crate) doc_open_generations: HashMap<NodeId, u64>,
    pub node_iterators: Vec<crate::dom_traversal_range::NodeIteratorState>,
    pub tree_walkers: Vec<crate::dom_traversal_range::TreeWalkerState>,
    pub ranges: Vec<crate::dom_traversal_range::RangeState>,
    /// Released slots in `ranges` available for reuse by new live ranges.
    pub(crate) free_ranges: Vec<usize>,
    /// Live JS `Range` wrapper object ids per range slot. A slot with any
    /// wrapper must not be mutated in place or reused while script can observe
    /// it, and the sweep remaps the live wrappers directly without walking the
    /// whole heap.
    pub(crate) range_wrappers: FxHashMap<usize, Vec<ObjId>>,
    pub(crate) selections: Vec<crate::selection::SelectionState>,
    /// Documents with a queued `selectionchange` task (one event per task).
    pub(crate) pending_selectionchange: Vec<NodeId>,
    pub(crate) canvas_contexts: FxHashMap<NodeId, (ObjId, &'static str)>,
    pub(crate) canvas_updates: crate::web_apis::bitmap::CanvasUpdates,
    pub canvas2d_map: HashMap<NodeId, Canvas2dContext>,
    pub webgl_map: HashMap<NodeId, WebGlContext>,
    modules: modules::ModuleMap,
    pub(crate) events: crate::events::State,
    pub(crate) trusted: crate::trusted::State,
    pub(crate) workers: crate::workers::State,
    pub(crate) channels: crate::channels::State,
    pub(crate) realtime: crate::realtime::State,
    pub(crate) fullscreen: crate::fullscreen::State,
    /// Permissions-Policy gates for `clipboard-read` / `clipboard-write`.
    /// Set by the embedder from the document policy; both start allowed.
    pub(crate) clipboard_read_allowed: bool,
    pub(crate) clipboard_write_allowed: bool,
    pub(crate) media: crate::media::State,
    pub(crate) crypto_jobs: crate::webcrypto::CryptoJobs,
    pub(crate) custom: crate::components::Registry,
    pub(crate) queries:crate::media_query::Queries,
    pub(crate) animations: crate::animations::State,
    pub(crate) reads: VecDeque<crate::file_reader::Read>,
    pub node_listeners: FxHashMap<(NodeId, String), Vec<crate::events::Listener>>,
    pub doc_listeners: FxHashMap<String, Vec<crate::events::Listener>>,
    pub win_listeners: FxHashMap<String, Vec<crate::events::Listener>>,

    microtasks: VecDeque<Job>,
    draining: bool,
    /// Script evaluation keeps its original unbounded microtask checkpoint
    /// when the visible page has no rendering demand; host ticks and timer
    /// turns still use the finite frame budget.
    checkpoint_unbounded: bool,
    pub(crate) checkpoint_pending: bool,
    cleanups: VecDeque<ObjId>,
    pub timers: std::collections::BTreeMap<u32,TimerTask>,
    pub raf_queue: std::collections::BTreeMap<u32,ObjId>,
    scheduling: timers::Scheduling,
    pub next_timer_id: u32,
    next_symbol_id:u64,
    pub start_instant: Instant,
    pub(crate) timeline: crate::performance::Timeline,

    pub console: Vec<ConsoleEntry>,
    pub(crate) console_counts: FxHashMap<String, u64>,
    pub(crate) console_timers: FxHashMap<String, f64>,
    pub transfers: Vec<crate::requests::Transfer>,
    pub(crate) requests: crate::requests::Requests,
    continuations: FxHashMap<ObjId, coroutine::Execution>,
    async_arrays: FxHashMap<ObjId, iteration::FromAsync>,
    pub(crate) web_storage:crate::storage::State,
    pub(crate) indexed:crate::indexed::State,
    pub(crate) streams:crate::streams::State,
    pub(crate) web_audio: crate::web_apis::audio::State,
    pub(crate) video_codecs: crate::web_apis::codecs::State,
    pub(crate) gamepads: crate::web_apis::gamepad::State,
    pub(crate) media_session: crate::web_apis::media_session::State,
    pub(crate) history: crate::history::Session,
    pub pending_navigation: Option<String>,
    pub pending_navigation_referrer_policy: Option<ferrum_net::ReferrerPolicy>,
    pub pending_navigation_creator_base: Option<ferrum_net::Url>,
    pub pending_navigation_creator_origin: Option<String>,
    pub pending_navigation_explicit_blank: bool,
    pub pending_form: Option<ferrum_net::HttpRequest>,
    /// Request and whether an activated link should focus its new tab
    /// even when queued by a later task rather than the input handler.
    pub pending_open_tabs: VecDeque<(crate::OpenTabRequest, bool)>,
    pub pending_popup_ops: VecDeque<(u64, crate::PopupOp)>,
    pub popup_sandbox: Option<crate::PopupSandbox>,
    pub(crate) popup_handles: HashMap<u64, ObjId>,
    pub(crate) popup_realms: HashMap<u64, (u16, u64)>,
    pub(crate) popup_locations: HashMap<u64, (String, String)>,
    pub(crate) popup_closables: HashMap<u64, bool>,
    pub(crate) named_popups: HashMap<String, u64>,
    pub(crate) host_named_windows: HashMap<String, bool>,
    pub(crate) rejected_close_handles: HashMap<u64, (ObjId, (u16, u64), Option<String>)>,
    pub(crate) opener_reply_handles: HashMap<(u32, u64, u64, Option<(u16, u64)>), ObjId>,
    pub(crate) submitting: Vec<NodeId>,
    pub(crate) form_data_stack: Vec<NodeId>,
    pub replace_navigation: bool,
    pub(crate) location: ObjId,
    boolean_proto: ObjId,
    regexp_ctor:ObjId,
    regexp_proto:ObjId,
    regexp_exec:ObjId,
    regexp_iterator:ObjId,
    symbol_proto: ObjId,
    string_iterator_proto: ObjId,
    array_iterator_proto: ObjId,
    array_next: ObjId,
    pub(crate) array_values: ObjId,
    string_index: strings::IndexCache,
    pub pending_reload: bool,
    pub pending_scroll: Option<(f32, f32)>,
    pub alerts: Vec<String>,
    pub dom_mutated: bool,
    /// A connected canvas bitmap changed without changing CSS or box geometry.
    pub canvas_dirty: bool,
    /// Embedder-provided parser pool for background module pre-parse jobs.
    /// When unset, module sources parse on the document thread as before.
    pub(crate) module_preparse_pool: Option<crate::vm::modules::ModuleParsePool>,
    /// Per-script AST memory budget. Tabs derive it from the renderer memory
    /// limit via [`crate::parser::ast_budget_for_memory_limit`]; standalone
    /// embedders keep the [`MAX_AST_BYTES`] default.
    pub(crate) ast_budget: usize,
    pub focused_node: Option<NodeId>,
    pub focus_changed: bool,
    /// Labels currently inside native activation forwarding (prevents cross-label cycles).
    pub(crate) active_label_clicks: Vec<NodeId>,
    /// Last visual X-goal for Up/Down caret movement inside an editing host.
    pub(crate) contenteditable_goal_x: Option<(NodeId, f32)>,
    /// Active IME composition session anchored in an editing host.
    pub(crate) composition: Option<crate::content_editable::CompositionState>,
    /// Empty Text nodes created by our own line-break/Enter edits as caret
    /// placeholders. Tracked explicitly so foreign empty Text anchors are
    /// never mutated by typing.
    pub(crate) caret_placeholders: std::collections::HashSet<NodeId>,
    /// Per-Text offsets of U+00A0 characters inserted by this editor as
    /// temporary collapsible spaces. Only these may be rebalanced back to
    /// U+0020 when the space becomes interior; document/paste NBSP stays.
    pub(crate) temporary_nbsp: FxHashMap<NodeId, std::collections::HashSet<usize>>,
    pub dark_mode: bool,
    pub reduced_motion: bool,
    /// When `true`, the embedder (`Tab` / `View` IPC) owns `reduced_motion` and
    /// `media_query::tick` must not overwrite it via direct OS polling.
    pub(crate) reduced_motion_managed: bool,
    /// Ordered BCP-47 language preference tags backing `navigator.language`,
    /// `navigator.languages`, and ECMA-402 `Intl` defaults.
    pub languages: Vec<String>,
    pub(crate) navigator_languages_obj: Option<ObjId>,
    pub csp: Option<ferrum_net::CspPolicy>,
    pub scripting_enabled: bool,

    pub step_budget: usize,
    /// Set once the single catch-grace budget of the current run was
    /// granted; re-armed whenever a fresh top-level budget is installed.
    granted_catch_grace: bool,
    pub call_depth: usize,
    pub(crate) active_calls: Vec<CallFrame>,
    /// v2 bytecode engine state (plan §2.3): descriptor table, live frames
    /// and coverage counters. Frames double as GC roots (see the mark phase).
    pub(crate) v2: crate::v2::exec::V2State,
    /// Execution-path switch: `FERRUM_V2=on` routes eligible user functions
    /// through the v2 bytecode interpreter; the default keeps every call on
    /// the existing paths.
    pub(crate) v2_mode: bool,
    template_objects: FxHashMap<usize,(std::sync::Weak<TemplateParts>,ObjId)>,
    converting: Vec<ObjId>,
    joining: Vec<ObjId>,
    free_envs: Vec<usize>,
    // Empty buffers only. Scripts and closures never retain borrowed arguments.
    pub(crate) free_args: Vec<Vec<JsVal>>,
    // Lexical scopes created under a call may be recycled immediately
    // once it returns, except for scopes referenced by closures, modules
    // and suspended execution contexts.
    call_scopes: Vec<(EnvId, u32)>,
    retained_scopes: Vec<bool>,
    allocs_since_gc: usize,
    runtime_id: u16,
    /// All published shapes indexed by shape id; slot 0 is an unused
    /// placeholder and slot 1 is [`ROOT_SHAPE`]. Entries are immutable.
    shapes: Vec<Shape>,
    literal_cache: object_literal::Cache,
    next_shape_id: u32,
    /// Total created transitions, bounded by `MAX_SHAPES`.
    shape_count: u32,
    gc_obj_marked: Vec<bool>,
    gc_env_marked: Vec<bool>,
    gc_edges: Vec<u8>,
    gc_obj_work: Vec<ObjId>,
    gc_env_work: Vec<EnvId>,
    gc_temp_roots: Vec<ObjId>,
    gc_reclaim: reclaim::Queue,
    gc_gen: reclaim::GenerationalState,
    pub(crate) kept_objects: Vec<ObjId>,
    gc_last_time: Option<Instant>,
    gc_last_live: usize,
    gc_stats: GcStats,
    /// Small property buffers retained inside recycled free slots by the
    /// last sweep (bounded by RETAINED_FREE_SLOTS); included in the
    /// accounting `other_bytes` until the next sweep recomputes it.
    retained_free_prop_bytes: u64,
    /// Heap-accounting accumulator reused across stop-the-world collections.
    /// Keeping the accumulator keeps its FxHashSet of accounted string
    /// pointers allocated instead of building a fresh SipHash set per GC.
    gc_heap_acc: perf::HeapAccountAcc,
    rng_state: u64,
    ident_cache: IdentCache,
    /// Annex B.3.3 eligibility per block-level FunctionDeclaration AST.
    /// Weak references guard against pointer reuse after a dynamic script is dropped.
    annex_b_functions: HashMap<usize, (std::sync::Weak<FunctionAst>, bool)>,
    pub(crate) dom_version: u64,
    pub(crate) perf: perf::JsPerfTracker,
}

const NO_CACHE_INDEX: u16 = u16::MAX;

enum IdentCacheEntry {
    Local(u8, u16),
    // Pointer keys may outlive a dynamically evaluated script's AST, so a
    // global entry verifies the identifier text and the live binding slot.
    // Cached indices are validated against the slot's key on every use; a
    // delete/redefine that reorders slots simply misses and falls back.
    Global(JsString, u16, u16),
    // Own data property of the realm global object resolved after the whole
    // lexical chain missed. The slot key and descriptor are rechecked on
    // every hit; `hops` is the number of scopes walked to the global object.
    Prop(JsString, u16, u8),
}

enum IdentAssign {
    With(ObjId),
    Import(EnvId),
    Binding {
        env: EnvId,
        idx: Option<usize>,
        hops: u16,
        cached: bool,
    },
    Global,
    Unresolvable,
}

// Direct-mapped pointer cache keyed by AST node address. Linear probing or
// hashing a general HashMap dominated the cost of a cached local variable
// read; a single multiply and slot comparison keeps resolution cheap while a
// collision simply evicts the slot and triggers a full lookup.
const IDENT_CACHE_SLOTS: usize = 1024;
struct IdentCache {
    slots: Vec<Option<(usize, IdentCacheEntry)>>,
}
impl IdentCache {
    #[inline]
    fn new() -> Self {
        Self { slots: Vec::new() }
    }
    #[inline]
    fn index(&self, key: usize) -> usize {
        let h = (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((h >> 32) as usize) & (self.slots.len() - 1)
    }
    #[inline]
    fn get(&self, key: usize) -> Option<&IdentCacheEntry> {
        if self.slots.is_empty() {
            return None;
        }
        let slot = &self.slots[self.index(key)];
        match slot {
            Some((k, entry)) if *k == key => Some(entry),
            _ => None,
        }
    }
    #[inline]
    fn insert(&mut self, key: usize, entry: IdentCacheEntry) {
        if self.slots.is_empty() {
            self.slots.resize_with(IDENT_CACHE_SLOTS, || None);
        }
        let idx = self.index(key);
        self.slots[idx] = Some((key, entry));
    }
    #[inline]
    fn clear(&mut self) {
        self.slots.clear();
    }
}

fn collect_hoist_plan(ast: &FunctionAst) -> Option<CallHoistPlan> {
    // Borrow names during collection. Slots keeps insertion order, using
    // an index for large bundles instead of rescanning every earlier name.
    let mut lexicals = Slots::<(), &str>::default();
    let mut vars = Slots::<(), &str>::default();
    let mut funcs = Slots::<&Arc<FunctionAst>, &str>::default();
    let mut stack: Vec<(&JsStmt, bool)> = ast.body.iter().rev().map(|s| (s, true)).collect();
    while let Some((st, is_top)) = stack.pop() {
        match st {
            JsStmt::VarDecl {
                kind: VarKind::Var,
                decls,
            } => {
                for (pat, _) in decls {
                    pat.visit_names(&mut |name| { vars.insert(name, ()); });
                }
            }
            JsStmt::VarDecl {
                kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                decls,
            } if is_top => {
                for (pat, _) in decls {
                    pat.visit_names(&mut |name| { lexicals.insert(name, ()); });
                }
            }
            JsStmt::ClassDecl(c) if is_top => {
                lexicals.insert(&c.name, ());
            }
            JsStmt::FuncDecl(fn_ast) => {
                if is_top {
                    if let Some(name) = &fn_ast.name {
                        // A repeat replaces the body at the first declaration's position.
                        funcs.insert(name, fn_ast);
                    }
                } else if !ast.strict {
                    // Sloppy-mode block-level function declarations follow Annex B.3.3.
                    return None;
                }
            }
            JsStmt::Block(inner) => {
                for s in inner.iter().rev() {
                    stack.push((s, false));
                }
            }
            JsStmt::Labeled(_, inner) => stack.push((inner, false)),
            JsStmt::With(w) => stack.push((&w.1, false)),
            JsStmt::If(if_stmt) => {
                if let Some(eb) = &if_stmt.else_branch {
                    stack.push((eb, false));
                }
                stack.push((&if_stmt.then_branch, false));
            }
            JsStmt::While(w) => stack.push((&w.body, false)),
            JsStmt::DoWhile(d) => stack.push((&d.body, false)),
            JsStmt::For(f) => {
                stack.push((&f.body, false));
                if let Some(i) = &f.init {
                    stack.push((i, false));
                }
            }
            JsStmt::ForInOf(f) => {
                if f.var_kind == Some(VarKind::Var) {
                    f.pattern.visit_names(&mut |name| { vars.insert(name, ()); });
                }
                stack.push((&f.body, false));
            }
            JsStmt::Switch(sw) => {
                for (_, case) in &sw.cases {
                    for s in case.iter().rev() {
                        stack.push((s, false));
                    }
                }
            }
            JsStmt::Try(tr) => {
                if let Some(fb) = &tr.finally_block {
                    for s in fb.iter().rev() {
                        stack.push((s, false));
                    }
                }
                if let Some(cb) = &tr.catch_block {
                    for s in cb.iter().rev() {
                        stack.push((s, false));
                    }
                }
                for s in tr.try_block.iter().rev() {
                    stack.push((s, false));
                }
            }
            _ => {}
        }
    }
    Some(CallHoistPlan {
        // Compute the collisions once, before throwing away the indexes.
        disjoint_params: ast.simple_params && ast.params.iter().all(|p| {
            matches!(&p.pattern, BindingPattern::Ident(name)
                if !vars.contains_key(name) && !lexicals.contains_key(name))
        }),
        lexicals: lexicals.keys().copied().map(JsString::from).collect(),
        vars: vars.keys().copied()
            .filter(|name| !lexicals.contains_key(name) && !funcs.contains_key(name))
            .map(JsString::from)
            .collect(),
        funcs: funcs.iter()
            .map(|(&name, &func)| (JsString::from(name), Arc::clone(func)))
            .collect(),
    })
}

/// Maximum retained `JsRuntime::console` entries before oldest messages are pruned.
pub const MAX_CONSOLE_ENTRIES: usize = 4096;
/// Maximum dead heap slots retaining up to eight properties.
const RETAINED_FREE_SLOTS: usize = 4096;
// Keep the same bound on the number of retained bindings while covering
// helpers with a few parameters followed by a group of local declarations.
const RETAINED_ENV_SLOTS: usize = RETAINED_FREE_SLOTS / 2;
const ENV_BUFFER_CAP: usize = 16;

/// Appends a console entry to `console` while keeping it bounded at `MAX_CONSOLE_ENTRIES`.
pub(crate) fn push_console_vec(console: &mut Vec<ConsoleEntry>, entry: ConsoleEntry) {
    if console.len() >= MAX_CONSOLE_ENTRIES {
        let overflow = console.len() + 1 - MAX_CONSOLE_ENTRIES;
        let drop_count = overflow.max(256).min(console.len());
        console.drain(..drop_count);
    }
    console.push(entry);
}

/// Marks wrappers and records every node of a detached tree reachable from a
/// live JS reference. Connected trees are kept wholesale by the arena sweep.
fn trace_dom_tree(
    doc: &Document,
    wrappers: &FxHashMap<NodeId, ObjId>,
    detached: &mut std::collections::HashSet<NodeId>,
    reachable: &mut std::collections::HashSet<NodeId>,
    id: NodeId,
    mut mark_obj: impl FnMut(ObjId),
) {
    let Some(start) = doc.get(id) else { return };
    for root in [doc.host_including_root(id), start.owner_doc] {
        if root == doc.root() || !detached.insert(root) {
            continue;
        }
        let mut nodes = doc.including_shadow(root);
        let mut i = 0;
        while i < nodes.len() {
            let node = nodes[i];
            if doc.contains(node) {
                reachable.insert(node);
            }
            if let Some(&wrapper) = wrappers.get(&node) {
                mark_obj(wrapper);
            }
            if let Some(content) = doc.template_contents(node) {
                nodes.extend(doc.including_shadow(content));
            }
            i += 1;
        }
    }
}

impl JsRuntime {
    /// Appends a console entry while keeping `self.console` bounded at `MAX_CONSOLE_ENTRIES`.
    pub fn push_console_entry(&mut self, entry: ConsoleEntry) {
        push_console_vec(&mut self.console, entry);
    }
}

impl JsRuntime {
    pub fn new(doc: Document, base_url: Url, http_client: HttpClient) -> Self {
        let mut rt = Self::new_realm(doc, base_url, http_client, Default::default());
        rt.reduced_motion = ferrum_platform::reduced_motion().unwrap_or(false);
        rt
    }

    /// The embedder grants this flag only to documents in an isolated
    /// group with a compatible COEP and Permissions-Policy.
    pub fn new_document(doc: Document, base_url: Url, http_client: HttpClient, isolated: bool) -> Self {
        let allowed = isolated && (base_url.is_https() || (base_url.scheme=="http" && base_url.is_loopback()))
            && http_client.embedder_policy != ferrum_net::EmbedderPolicy::UnsafeNone;
        Self::new_realm(doc, base_url, http_client, crate::workers::State::document(allowed))
    }

    #[cfg(feature = "conformance")]
    pub fn new_conformance(doc:Document,base_url:Url,http_client:HttpClient)->Self {
        Self::new_realm(doc,base_url,http_client,crate::workers::State::document(true))
    }

    pub(crate) fn new_realm(doc: Document, base_url: Url, http_client: HttpClient, workers:crate::workers::State) -> Self {
        let (frame_tx, frame_rx) = std::sync::mpsc::channel();
        let initial_fullscreen = doc.fullscreen.clone();
        let mut rt = Self {
            heap: HeapArena::new(),
            envs: Vec::with_capacity(128),
            global_obj: ObjId::new(0),
            global_env: EnvId(0),
            object_proto: ObjId::new(0),
            function_proto: ObjId::new(0),
            array_proto: ObjId::new(0),
            string_proto: ObjId::new(0),
            number_proto: ObjId::new(0),
        bigint_proto: ObjId::new(0),
            promise_proto: ObjId::new(0),
            promise_ctor: ObjId::new(0),
            error_prototypes: [ObjId::new(0);12],
            typed_array_proto: ObjId::new(0),
            buffer_objects: HashMap::new(),
            buffer_limits: Default::default(),
            wasm_shared_buffers: fx_hash_map(),
            wasm_gc_wrappers: fx_hash_map(),
            wasm_js_exceptions: fx_hash_map(),
            next_wasm_js_exn: 0,
            atomic_waits: Vec::new(),
            #[cfg(feature="conformance")]
            test_agent: None,
            classes:Default::default(),
            dataview_proto: ObjId::new(0),
            map_proto: ObjId::new(0),
            set_proto: ObjId::new(0),
            dom_proto: ObjId::new(0),
            dom_interfaces: fx_hash_map(),
            canvas2d_proto: ObjId::new(0),
            webgl_proto: ObjId::new(0),
            doc,
            page_visible: true,
            page_focused: true,
            document_base_url: base_url.clone(),
            base_url,
            created_scripts: Default::default(),
            invalidated_scripts: Default::default(),
            active_parser_docs: Vec::new(),
            parser_blocking_scripts: Default::default(),
            force_async_scripts: Default::default(),
            script_parser_docs: fx_hash_map(),
            script_prep_docs: fx_hash_map(),
            doc_current_scripts: fx_hash_map(),
            design_mode_docs: fx_hash_map(),
            pending_scripts: Vec::new(),
            written_scripts: VecDeque::new(),
            pending_root_close: None,
            http_client,
            fonts: FontSystem::new(),
            images: HashMap::new(),
            image_tasks: Default::default(),
            view: crate::view::View::default(),
            dom_queries: Default::default(),
            suppress_idle: false,
            scroll_deadline: None,
            turn_deadline: None,
            node_bounds: HashMap::new(),
            viewport_size: (1280.0, 720.0),
            screen_size: ferrum_platform::screen_metrics()
                .map(|(w, h, aw, ah)| (w as f32, h as f32, aw as f32, ah as f32))
                .unwrap_or((1920.0, 1080.0, 1920.0, 1040.0)),
            visual_viewport: None,
            scroll_pos: (0.0, 0.0),
            dom_wrappers: fx_hash_map(),
            style_sheets: fx_hash_map(),
            attribute_maps: fx_hash_map(),
            dom_collections: fx_hash_map(),
            attributes: fx_hash_map(),
            iframe_docs: HashMap::new(),
            frames: crate::frames::FrameState::default(),
            realms: crate::realms::RealmTable::default(),
            workers,
            frame_tx,
            frame_rx,
            loaded_frame_urls: HashMap::new(),
            pending_frame_count: 0,
            in_flight_frames: HashMap::new(),
            frame_activity_gen: 0,
            current_script: None,
            write_cursors: HashMap::new(),
            reporting_error: false,
            open_doc_buffers: HashMap::new(),
            next_write_stream_generation: 1,
            doc_open_generations: HashMap::new(),
            node_iterators: Vec::new(),
            tree_walkers: Vec::new(),
            ranges: Vec::new(),
            free_ranges: Vec::new(),
            range_wrappers: fx_hash_map(),
            selections: Vec::new(),
            pending_selectionchange: Vec::new(),
            canvas_contexts: fx_hash_map(),
            canvas_updates: Default::default(),
            canvas2d_map: HashMap::new(),
            webgl_map: HashMap::new(),
            modules: modules::ModuleMap::default(),
            channels: Default::default(),
            realtime: Default::default(),
            fullscreen: crate::fullscreen::State::with_initial(&initial_fullscreen),
            clipboard_read_allowed: true,
            clipboard_write_allowed: true,
            media: Default::default(),
            crypto_jobs: Default::default(),
            custom: Default::default(),
            queries:Default::default(),
            animations: Default::default(),
            reads: Default::default(),
            events: crate::events::State::default(),
            trusted: crate::trusted::State::default(),
            node_listeners: fx_hash_map(),
            doc_listeners: fx_hash_map(),
            win_listeners: fx_hash_map(),
            microtasks: VecDeque::new(),
            draining: false,
            checkpoint_unbounded: false,
            checkpoint_pending: false,
            cleanups: VecDeque::new(),
            timers: Default::default(),
            raf_queue: Default::default(),
            scheduling: Default::default(),
            next_timer_id: 1,
            next_symbol_id:0,
            start_instant: Instant::now(),
            timeline: Default::default(),
            console: Vec::new(),
            console_counts: fx_hash_map(),
            console_timers: fx_hash_map(),
            transfers: Vec::new(),
            requests: Default::default(),
            continuations: fx_hash_map(),
            async_arrays: fx_hash_map(),
            web_storage:Default::default(),
            indexed:Default::default(),
            streams:Default::default(),
            web_audio: Default::default(),
            video_codecs: Default::default(),
            gamepads: Default::default(),
            media_session: Default::default(),
            history: Default::default(),
            pending_navigation: None,
            pending_navigation_referrer_policy: None,
            pending_navigation_creator_base: None,
            pending_navigation_creator_origin: None,
            pending_navigation_explicit_blank: false,
            pending_form: None,
            pending_open_tabs: VecDeque::new(),
            pending_popup_ops: VecDeque::new(),
            popup_sandbox: None,
            popup_handles: HashMap::new(),
            popup_realms: HashMap::new(),
            popup_locations: HashMap::new(),
            popup_closables: HashMap::new(),
            named_popups: HashMap::new(),
            host_named_windows: HashMap::new(),
            rejected_close_handles: HashMap::new(),
            opener_reply_handles: HashMap::new(),
            submitting: Vec::new(),
            form_data_stack: Vec::new(),
            replace_navigation: false,
            location: ObjId::new(0),
            boolean_proto: ObjId::new(0),
            regexp_ctor:ObjId::new(0),regexp_proto:ObjId::new(0),regexp_exec:ObjId::new(0),regexp_iterator:ObjId::new(0),
            symbol_proto: ObjId::new(0),
            string_iterator_proto: ObjId::new(0),
            array_iterator_proto: ObjId::new(0),
            array_next: ObjId::new(0),
            array_values: ObjId::new(0),
            string_index: Default::default(),
            pending_reload: false,
            pending_scroll: None,
            alerts: Vec::new(),
            dom_mutated: false,
            canvas_dirty: false,
            focused_node: None,
            focus_changed: false,
            active_label_clicks: Vec::new(),
            contenteditable_goal_x: None,
            composition: None,
            caret_placeholders: std::collections::HashSet::new(),
            temporary_nbsp: fx_hash_map(),
            dark_mode: false,
            reduced_motion: false,
            reduced_motion_managed: false,
            languages: vec![String::from("en-US"), String::from("en")],
            navigator_languages_obj: None,
            csp: None,
            module_preparse_pool: None,
            ast_budget: MAX_AST_BYTES,
            scripting_enabled: true,
            step_budget: 1_500_000,
            granted_catch_grace: false,
            page_loading: false,
            call_depth: 0,
            active_calls: Vec::new(),
            v2: crate::v2::exec::V2State::default(),
            v2_mode: v2_mode_from_env(),
            template_objects: fx_hash_map(),
            converting: Vec::new(),
            joining: Vec::new(),
            free_envs: Vec::new(),
            free_args: Vec::new(),
            call_scopes: Vec::new(),
            retained_scopes: Vec::new(),
            allocs_since_gc: 0,
            runtime_id: alloc_runtime_id(),
            shapes: vec![Shape::root(), Shape::root()],
            literal_cache: object_literal::Cache::default(),
            next_shape_id: 2,
            shape_count: 0,
            gc_obj_marked: Vec::new(),
            gc_env_marked: Vec::new(),
            gc_edges: Vec::new(),
            gc_obj_work: Vec::new(),
            gc_env_work: Vec::new(),
            gc_temp_roots: Vec::new(),
            gc_reclaim: reclaim::Queue::default(),
            gc_gen: reclaim::GenerationalState::new(),
            kept_objects: Vec::new(),
            gc_last_time: None,
            gc_last_live: 0,
            gc_stats: GcStats::default(),
            retained_free_prop_bytes: 0,
            gc_heap_acc: perf::HeapAccountAcc::default(),
            ident_cache: IdentCache::new(),
            annex_b_functions: HashMap::new(),
            dom_version: 0,
            perf: perf::JsPerfTracker::default(),
            rng_state: 0x9E37_79B9_7F4A_7C15
                ^ (SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(12345)),
        };

        // Inline scripts run before the first UI tick. Give them the
        // same reserve for geometry reads as subsequent event turns.
        rt.perf.timer_trace = perf::timer_trace_from_env();
        rt.view.begin_tick();
        rt.init_realm_intrinsics();
        let doc_root = rt.doc.root();
        let doc_obj = rt.dom_wrappers.get(&doc_root).copied().unwrap_or(ObjId::new(0));
        rt.realms.init_main(rt.global_obj, rt.global_env, rt.location, doc_root, doc_obj);
        rt
    }

    /// Clear any `document.write()` insertion cursor tracked for `script_nid`.
    pub fn clear_write_cursor(&mut self, script_nid: NodeId) {
        self.write_cursors.remove(&script_nid);
        if let Some(owner_doc) = self.doc.nodes.get(script_nid.0).map(|n| n.owner_doc)
            && owner_doc != self.doc.root()
            && let Some(r) = self.realms.active_realm_for_doc(owner_doc)
        {
            crate::realms::finish_executing_awaited_script(self, r, script_nid);
        }
    }

    pub(crate) fn init_realm_intrinsics(&mut self) {
        self.object_proto = self.alloc_obj(None, ObjectKind::Ordinary);
        let obj_p = self.object_proto;
        self.function_proto = self.alloc_obj(Some(obj_p), ObjectKind::Function(JsFunction::Native {
            name: "", func: |_,_,_| Ok(JsVal::Undefined)
        }));
        self.array_proto = self
            .alloc_obj(Some(obj_p), ObjectKind::Array(ArrayPayload::default()));
        self.string_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.number_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.bigint_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.promise_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.typed_array_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.dataview_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.map_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.set_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.dom_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.canvas2d_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.webgl_proto = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.global_obj = self.alloc_obj(Some(obj_p), ObjectKind::Ordinary);
        self.heap[self.global_obj.0].invalidate_shape();

        self.global_env = self.alloc_env_inner(None, true, false);
        self.retained_scopes[self.global_env.0] = true;

        self.install_es_stdlib();
        atomics::install(self);
        crate::url_api::install_codecs(self);
        self.initialize_intrinsics();
        arguments::install(self);
        crate::web_apis::install_web_apis(self);
    }

    #[inline]
    pub(crate) fn current_doc_root(&self) -> NodeId {
        self.realms.current_doc_root(self.doc.root())
    }

    fn swap_realm_intrinsics(&mut self, other: &mut crate::realms::RealmIntrinsics) {
        std::mem::swap(&mut self.global_obj, &mut other.global_obj);
        std::mem::swap(&mut self.global_env, &mut other.global_env);
        std::mem::swap(&mut self.object_proto, &mut other.object_proto);
        std::mem::swap(&mut self.function_proto, &mut other.function_proto);
        std::mem::swap(&mut self.array_proto, &mut other.array_proto);
        std::mem::swap(&mut self.string_proto, &mut other.string_proto);
        std::mem::swap(&mut self.number_proto, &mut other.number_proto);
        std::mem::swap(&mut self.bigint_proto, &mut other.bigint_proto);
        std::mem::swap(&mut self.promise_proto, &mut other.promise_proto);
        std::mem::swap(&mut self.promise_ctor, &mut other.promise_ctor);
        std::mem::swap(&mut self.error_prototypes, &mut other.error_prototypes);
        std::mem::swap(&mut self.typed_array_proto, &mut other.typed_array_proto);
        std::mem::swap(&mut self.dataview_proto, &mut other.dataview_proto);
        std::mem::swap(&mut self.map_proto, &mut other.map_proto);
        std::mem::swap(&mut self.set_proto, &mut other.set_proto);
        std::mem::swap(&mut self.dom_proto, &mut other.dom_proto);
        std::mem::swap(&mut self.dom_interfaces, &mut other.dom_interfaces);
        std::mem::swap(&mut self.canvas2d_proto, &mut other.canvas2d_proto);
        std::mem::swap(&mut self.webgl_proto, &mut other.webgl_proto);
        std::mem::swap(&mut self.location, &mut other.location);
        std::mem::swap(&mut self.boolean_proto, &mut other.boolean_proto);
        std::mem::swap(&mut self.regexp_ctor, &mut other.regexp_ctor);
        std::mem::swap(&mut self.regexp_proto, &mut other.regexp_proto);
        std::mem::swap(&mut self.regexp_exec, &mut other.regexp_exec);
        std::mem::swap(&mut self.regexp_iterator, &mut other.regexp_iterator);
        std::mem::swap(&mut self.symbol_proto, &mut other.symbol_proto);
        std::mem::swap(&mut self.string_iterator_proto, &mut other.string_iterator_proto);
        std::mem::swap(&mut self.array_iterator_proto, &mut other.array_iterator_proto);
        std::mem::swap(&mut self.array_next, &mut other.array_next);
        std::mem::swap(&mut self.array_values, &mut other.array_values);
        std::mem::swap(&mut self.visual_viewport, &mut other.visual_viewport);
        std::mem::swap(&mut self.navigator_languages_obj, &mut other.navigator_languages_obj);
        std::mem::swap(&mut self.viewport_size, &mut other.viewport_size);
        std::mem::swap(&mut self.scroll_pos, &mut other.scroll_pos);
        std::mem::swap(&mut self.pending_scroll, &mut other.pending_scroll);
        std::mem::swap(&mut self.document_base_url, &mut other.document_base_url);
        std::mem::swap(&mut self.csp, &mut other.csp);
        self.streams.swap_realm_handles(&mut other.streams_sizes);
        self.trusted.swap_realm_handles(
            &mut other.trusted_factory,
            &mut other.trusted_default,
            &mut other.trusted_empty,
            &mut other.trusted_names,
        );
        self.indexed.swap_realm_handles(
            &mut other.indexed_factory,
            &mut other.indexed_buckets_handles,
            &mut other.indexed_cache_global,
        );
        self.web_storage.swap_realm_handles(&mut other.storage_objects);
        std::mem::swap(&mut self.history, &mut other.history);
        self.custom.swap_realm(&mut other.custom_registry);
        self.animations.swap_realm_handles(&mut other.animations_timeline);
        self.queries
            .swap_realm_handles(&mut other.queries_orientation, &mut other.queries_landscape);
        std::mem::swap(&mut self.timeline, &mut other.timeline);
        self.fonts.swap_web_faces(&mut other.web_faces);
    }

    #[inline]
    pub(crate) fn switch_realm(&mut self, target: u16) {
        let cur = self.realms.current;
        if cur == target {
            return;
        }
        let Some(mut saved) = self.realms.take_saved(target) else {
            return;
        };
        self.swap_realm_intrinsics(&mut saved);
        self.realms.put_saved(cur, saved);
        self.realms.current = target;
        self.ident_cache.clear();
    }

    #[inline]
    pub(crate) fn with_realm<T>(&mut self, target: u16, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = self.realms.current;
        if prev != target {
            self.switch_realm(target);
        }
        let result = f(self);
        if self.realms.current != prev {
            self.switch_realm(prev);
        }
        result
    }

    /// Initializes parser-inserted blank `<iframe>` child realms once host
    /// policy flags (`opaque`, `csp`, `depth`, `dark_mode`, `languages`) are set.
    pub fn connect_initial_blank_iframes(&mut self) {
        crate::realms::connect_initial_blank_iframes(self);
    }

    /// Returns `true` if the `<iframe>` node is owned by an in-heap child realm.
    pub fn owns_in_heap_frame(&self, frame: NodeId) -> bool {
        self.realms.owns_frame(frame)
    }

    /// Returns `true` if the `<iframe>` node is currently restricted from same-origin access.
    pub fn is_restricted_iframe_node(&self, frame: NodeId) -> bool {
        crate::realms::is_restricted_iframe(self, frame)
    }

    /// Returns `(sub_doc, live_generation)` when an active in-heap iframe has
    /// renderable or mutated DOM content that needs live visual mirroring in `Tab`.
    pub fn in_heap_frame_live_version(&self, frame: NodeId) -> Option<(NodeId, u64)> {
        crate::realms::in_heap_frame_live_version(self, frame)
    }

    /// Synchronizes decoded `@font-face` web fonts from a visual mirror's `FontSystem`
    /// into the owning live child realm without leaking family mappings across realms.
    pub fn sync_mirror_fonts(&mut self, realm: u16, mirror_fonts: &ferrum_render::FontSystem) {
        if realm == 0 || !self.realms.is_active(realm) {
            return;
        }
        let mut remapped: HashMap<String, Vec<ferrum_render::text::WebFace>> = HashMap::new();
        for (family, faces) in mirror_fonts.web_faces() {
            let mut out = Vec::with_capacity(faces.len());
            for face in faces {
                let Some(font) = mirror_fonts.font_at(face.slot) else {
                    continue;
                };
                let Some(local_slot) = self.fonts.add_shared_font(font) else {
                    continue;
                };
                out.push(ferrum_render::text::WebFace {
                    slot: local_slot,
                    widths: face.widths,
                    weights: face.weights,
                    italic: face.italic,
                    ranges: face.ranges.clone(),
                });
            }
            if !out.is_empty() {
                remapped.insert(family.clone(), out);
            }
        }
        let changed = if realm == self.realms.current {
            self.fonts.set_web_faces(remapped)
        } else {
            self.realms.set_web_faces_for(realm, remapped)
        };
        if changed {
            self.realms.invalidate_layout(realm);
        }
    }

    /// Returns the effective base URL of `nid`'s owning document realm.
    pub fn node_base_url(&self, nid: NodeId) -> &Url {
        let doc_root = if matches!(self.doc.nodes[nid.0].kind, ferrum_html::NodeKind::Document) {
            nid
        } else {
            self.doc.nodes[nid.0].owner_doc
        };
        if let Some(realm) = self.realms.realm_for_doc(doc_root) {
            self.realms.document_base_url_for(realm, &self.document_base_url)
        } else {
            &self.document_base_url
        }
    }

    /// Clones the live DOM tree of an active in-heap iframe for scriptless
    /// visual rendering and input routing in `Tab`.
    pub fn clone_in_heap_frame_doc(&self, frame: NodeId) -> Option<crate::realms::MirrorDoc> {
        crate::realms::clone_in_heap_frame_doc(self, frame)
    }

    /// Returns the active owning realm (`0` for the main document, or a child
    /// `RealmId`) if `id` is connected to that realm's document tree.
    pub fn active_realm_for_connected_node(&self, id: NodeId) -> Option<u16> {
        if crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            Some(0)
        } else {
            self.realms.connected_realm_for_node(&self.doc, id)
        }
    }

    /// Returns the document root `NodeId` of an active realm (or `self.doc.root()` for realm 0).
    pub fn realm_doc_root(&self, realm: u16) -> Option<NodeId> {
        if realm == 0 {
            return Some(self.doc.root());
        }
        self.realms
            .meta(realm)
            .filter(|m| m.active)
            .map(|m| m.document_root)
    }

    /// Navigates an in-heap child browsing context via a user link activation (`<a href>`).
    pub fn navigate_child_realm(&mut self, realm: u16, raw_url: String) {
        self.navigate_child_realm_with_referrer(realm, raw_url, None);
    }

    /// Navigates an in-heap child browsing context via a user link activation,
    /// preserving any per-link `referrerpolicy` or `rel="noreferrer"` policy.
    pub fn navigate_child_realm_with_referrer(
        &mut self,
        realm: u16,
        raw_url: String,
        referrer_policy: Option<ferrum_net::ReferrerPolicy>,
    ) {
        let _ = crate::realms::navigate_location_with_referrer(
            self,
            realm,
            raw_url,
            false,
            true,
            referrer_policy,
        );
    }

    /// Returns the effective base URL of an active realm (`0` = main document).
    pub fn realm_base_url(&self, realm: u16) -> ferrum_net::Url {
        self.realms
            .document_base_url_for(realm, &self.document_base_url)
            .clone()
    }

    /// Returns the active realm's CSP policy (`0` = main document).
    pub fn realm_csp(&self, realm: u16) -> Option<ferrum_net::CspPolicy> {
        if realm == 0 {
            return self.csp.clone();
        }
        if self.realms.current == realm {
            return self.csp.clone();
        }
        self.realms.saved_csp(realm)
    }

    /// Returns the active child realm ID owning `doc_root`, if any.
    pub fn realm_for_doc(&self, doc_root: NodeId) -> Option<u16> {
        self.realms.active_realm_for_doc(doc_root)
    }

    /// Returns the active in-heap child realm ID embedded by `frame`, if any.
    pub fn realm_for_frame(&self, frame: NodeId) -> Option<u16> {
        self.realms
            .realm_for_frame(frame)
            .filter(|&r| self.realms.is_active(r))
    }

    /// Invalidates cached style/layout snapshots for an active realm (`0` = main document).
    pub fn invalidate_child_layout(&mut self, realm: u16) {
        if realm == 0 {
            self.view.invalidate();
        } else {
            self.realms.invalidate_layout(realm);
        }
    }

    /// Scrolls an active in-heap child realm vertically so `node` is visible inside
    /// its viewport (e.g. when sequential keyboard navigation focuses a child control).
    pub fn scroll_child_node_into_view(&mut self, realm: u16, node: NodeId) {
        if realm == 0 || !self.realms.is_active(realm) {
            return;
        }
        self.flush_child_realm_layout(realm);
        let Some(&(_, y, _, h)) = self.node_bounds.get(&node) else {
            return;
        };
        let vp = self.realms.viewport_size_resolved(realm, self.viewport_size);
        let (scroll_x, scroll_y) = self.realms.scroll_pos_for(realm, self.scroll_pos);
        let content_h = self.realms.meta(realm).map_or(0.0, |m| m.content_size.1);
        let max_y = (content_h - vp.1).max(0.0);
        let bottom = y + h;
        let next_y = if y < scroll_y {
            (y - 16.0).max(0.0)
        } else if bottom > scroll_y + vp.1 {
            (bottom - vp.1 + 16.0).min(max_y).max(0.0)
        } else {
            return;
        };
        if (next_y - scroll_y).abs() > 0.5 {
            let pos = (scroll_x, next_y);
            self.realms
                .set_scroll_pos_for(realm, pos, &mut self.scroll_pos);
            self.realms
                .set_pending_scroll_for(realm, Some(pos), &mut self.pending_scroll);
            self.doc.mark_dirty();
        }
    }

    /// Returns the active child-realm focus chain for `nid` (excluding realm 0),
    /// ordered from outermost child realm to innermost child realm.
    pub fn focused_child_realm_chain(&self, nid: NodeId) -> Vec<u16> {
        crate::realms::focused_child_realm_chain(self, nid)
    }

    /// Dispatches a trusted non-bubbling `focus` or `blur` event on an active
    /// in-heap child realm's `Window`.
    pub fn dispatch_window_focus_blur(&mut self, realm: u16, kind: &str) {
        crate::realms::dispatch_window_focus_blur(self, realm, kind);
    }

    /// Returns whether `realm` and all enclosing in-heap iframes allow sandbox `token`.
    pub fn realm_sandbox_allows(&self, realm: u16, token: &str) -> bool {
        crate::realms::sandbox_allows_chain(self, realm, token)
    }

    /// Returns whether `realm` and all enclosing in-heap iframes allow top-level navigation.
    pub fn realm_sandbox_allows_top_nav(&self, realm: u16, user_activation: bool) -> bool {
        crate::realms::sandbox_allows_top_nav(self, realm, user_activation)
    }

    /// Returns the parent realm ID of an active in-heap child realm.
    pub fn realm_parent(&self, realm: u16) -> Option<u16> {
        self.realms.meta(realm).and_then(|m| m.parent_realm)
    }

    /// Returns the embedding `<iframe>` node ID for an active in-heap child realm.
    pub fn realm_frame_node(&self, realm: u16) -> Option<NodeId> {
        self.realms.meta(realm).and_then(|m| m.frame_node)
    }

    /// Resolves `self.focused_node` into the top-level main document (retargeting
    /// focus inside any descendant in-heap iframe to its embedding `<iframe>` element).
    pub fn focused_node_in_main_doc(&self) -> Option<NodeId> {
        crate::realms::focused_node_for_root(self, self.doc.root())
    }

    /// Resolves `self.focused_node` into the top-level main document without
    /// retargeting through shadow boundaries: focus inside a main-document
    /// shadow tree stays the real node, and only in-heap iframe focus is
    /// retargeted to its embedding `<iframe>` element.
    pub fn focused_node_in_main_realm(&self) -> Option<NodeId> {
        crate::realms::focused_node_in_main_realm(self)
    }

    pub fn focused_node_for_root(&self, doc_root: NodeId) -> Option<NodeId> {
        crate::realms::focused_node_for_root(self, doc_root)
    }

    /// Resolves `self.focused_node` into the document `doc_root` without
    /// retargeting through shadow trees, retargeting only across in-heap
    /// iframe boundaries to the embedding `<iframe>` element.
    pub fn focused_node_for_root_unretargeted(&self, doc_root: NodeId) -> Option<NodeId> {
        crate::realms::focused_node_for_root_unretargeted(self, doc_root)
    }

    pub fn focused_in_heap_frame_chain(&self) -> Option<(NodeId, u16)> {
        crate::realms::focused_in_heap_frame_chain(self)
    }

    pub fn active_realm_for_node(&self, nid: NodeId) -> Option<u16> {
        crate::realms::active_realm_for_node(self, nid)
    }

    /// Resumes any in-heap child realms waiting on visual-mirror script-blocking
    /// stylesheets or load-blocking resources once their mirrors settle.
    pub fn reconcile_mirror_resources(
        &mut self,
        loading_mirror_realms: &std::collections::HashSet<u16>,
        loading_css_mirror_realms: &std::collections::HashSet<u16>,
        installed_mirror_gens: &HashMap<u16, u64>,
    ) {
        crate::realms::reconcile_mirror_resources(
            self,
            loading_mirror_realms,
            loading_css_mirror_realms,
            installed_mirror_gens,
        );
    }

    /// Marks a mirrored `<link>` stylesheet node in `realm` as settled (loaded or errored)
    /// so any parser script barrier waiting on it can advance.
    pub fn mark_mirror_style_settled(&mut self, realm: u16, link_nid: NodeId) {
        self.realms.mark_mirror_style_settled(realm, link_nid);
    }

    /// Returns `true` the first time a mirrored `<link>` element settles for `(link_nid, href)`.
    pub fn record_fired_mirror_link(&mut self, realm: u16, link_nid: NodeId, href: String) -> bool {
        self.realms.record_fired_mirror_link(realm, link_nid, href)
    }

    /// Takes a pending programmatic window scroll request (`scrollTo`/`scrollBy`)
    /// queued inside an active in-heap child realm.
    pub fn take_child_pending_scroll(&mut self, realm: u16) -> Option<(f32, f32)> {
        self.realms
            .take_pending_scroll_for(realm, &mut self.pending_scroll)
    }

    /// Returns the last known CSS-pixel scroll offset for an in-heap child realm.
    pub fn child_scroll_pos(&self, realm: u16) -> (f32, f32) {
        self.realms.scroll_pos_for(realm, self.scroll_pos)
    }

    /// Updates the CSS-pixel scroll offset observed on a child realm's visual mirror.
    pub fn set_child_scroll_pos(&mut self, realm: u16, pos: (f32, f32)) {
        let prev = self.realms.scroll_pos_for(realm, self.scroll_pos);
        self.realms
            .set_scroll_pos_for(realm, pos, &mut self.scroll_pos);
        if (prev.0 - pos.0).abs() > 0.01 || (prev.1 - pos.1).abs() > 0.01 {
            self.view.observers.scroll_dirty = true;
        }
    }

    /// Returns `true` when any active in-heap child realm has an unapplied window scroll.
    pub fn has_pending_child_scroll(&self) -> bool {
        self.realms.has_pending_child_scroll(self.pending_scroll)
    }

    /// Returns all host-backed (non-in-heap) `<iframe>` descendants inside active
    /// in-heap child realms so `Tab::discover_frames()` can embed them as live Tabs.
    pub fn in_heap_remote_frames(&self) -> Vec<crate::realms::InHeapRemoteFrame> {
        crate::realms::in_heap_remote_frames(self)
    }

    /// Returns the effective document base URL for `realm` (`0` for the main document).
    pub fn document_base_url_for_realm(&self, realm: u16) -> &Url {
        self.realms
            .document_base_url_for(realm, &self.document_base_url)
    }

    #[inline]
    pub(crate) fn dom_interface_in_realm(&self, realm: u16, key: &str) -> Option<ObjId> {
        self.realms.dom_interface_for(realm, &self.dom_interfaces, key)
    }

    #[inline]
    pub(crate) fn timeline_in_realm(&self, realm: u16) -> Option<&crate::performance::Timeline> {
        self.realms.timeline_for(realm, &self.timeline)
    }

    /// Notifies the owning in-heap child realm that a nested host-backed `<iframe>`
    /// finished loading (or failed/denied), allowing its `window.load` to proceed.
    pub fn on_nested_remote_frame_done(&mut self, frame: NodeId) {
        crate::realms::on_nested_remote_frame_done(self, frame);
    }

    /// Reconciles `pending_remote_frames` in active child realms against the set
    /// of currently uncommitted host children.
    pub fn reconcile_pending_remote_frames(
        &mut self,
        active_pending: &std::collections::HashSet<NodeId>,
    ) {
        crate::realms::reconcile_pending_remote_frames(self, active_pending);
    }

    /// Returns `true` if `frame` is connected to the main document or an active
    /// in-heap child document.
    pub fn is_connected_frame_node(&self, frame: NodeId) -> bool {
        crate::realms::connected_active_realm(self, frame).is_some()
    }

    /// Returns `true` if `realm` is the main document (`0`), an active in-heap
    /// child realm, or a live connected same-origin mirror realm.
    #[inline]
    pub(crate) fn is_live_context_realm(&self, realm: u16) -> bool {
        realm == 0
            || self.realms.is_active(realm)
            || self.frames.is_live_mirror_realm(self, realm)
    }

    /// Enters `realm` if active (returning the previous realm ID for `leave_realm`).
    pub fn enter_active_realm(&mut self, realm: u16) -> Option<u16> {
        if realm != 0 && !self.realms.is_active(realm) {
            return None;
        }
        let prev = self.realms.current;
        if prev != realm {
            self.switch_realm(realm);
        }
        Some(prev)
    }

    /// Returns `true` if any in-heap iframe navigation, external child script,
    /// or `load` task is pending.
    pub fn has_pending_iframe_nav(&self) -> bool {
        self.realms.has_pending_nav()
    }

    /// Switches to the active realm owning `script_nid` (returning the previous
    /// realm ID), or `None` if the script's owning child realm was detached or
    /// disallows scripts.
    pub fn enter_script_node_realm(&mut self, script_nid: NodeId) -> Option<u16> {
        let owner_doc = self.doc.nodes.get(script_nid.0)?.owner_doc;
        let target_realm = if owner_doc == self.doc.root() {
            0
        } else {
            let r = self.realms.active_realm_for_doc(owner_doc)?;
            if !self.realms.scripts_allowed(r) {
                return None;
            }
            crate::realms::begin_executing_awaited_script(self, r, script_nid);
            r
        };
        let prev = self.realms.current;
        if prev != target_realm {
            self.switch_realm(target_realm);
        }
        Some(prev)
    }

    /// Restores the active realm previously returned by `enter_script_node_realm`.
    pub fn leave_realm(&mut self, prev: u16) {
        if self.realms.current != prev {
            self.switch_realm(prev);
        }
    }

    /// Synchronizes every active in-heap child realm's viewport dimensions from
    /// the current host layout tree (`self.view.layout`).
    pub fn sync_in_heap_frame_viewports(&mut self) {
        crate::realms::sync_in_heap_frame_viewports(self);
    }

    /// Resumes any child-realm parser script queue waiting on `script_nid` and
    /// completes the child document lifecycle once all parser scripts finish.
    pub fn finish_child_external_script(&mut self, script_nid: NodeId) {
        crate::realms::on_child_external_script_done(self, script_nid);
    }

    /// Number of currently live in-heap realms (including main realm 0).
    pub fn live_realm_count(&self) -> usize {
        self.realms.live_realm_count()
    }

    /// Number of active (connected) in-heap child realms.
    pub fn active_child_realm_count(&self) -> usize {
        self.realms.active_child_count()
    }

    /// Number of live dedicated Web Workers owned by this runtime.
    pub fn active_worker_count(&self) -> usize {
        self.workers.live_count()
    }

    pub(crate) fn collect_active_frame_transfers(&self, out: &mut Vec<crate::requests::Transfer>) {
        let start_idx = out.len();
        out.extend(self.in_flight_frames.values().cloned());
        out[start_idx..].sort_unstable_by_key(|t| t.id);
    }

    pub(crate) fn active_frame_transfer_count(&self) -> usize {
        self.in_flight_frames.len()
    }

    pub(crate) fn cancel_in_flight_frame_transfers(&mut self) {
        let (frame_tx, frame_rx) = std::sync::mpsc::channel();
        self.frame_tx = frame_tx;
        self.frame_rx = frame_rx;
        self.pending_frame_count = 0;
        if self.in_flight_frames.is_empty() {
            return;
        }
        let mut items: Vec<crate::requests::Transfer> =
            self.in_flight_frames.drain().map(|(_, t)| t).collect();
        items.sort_unstable_by_key(|t| t.id);
        for t in items {
            let start = t.started_at;
            self.transfers.push(t.cancel(start));
        }
        self.frame_activity_gen = self.frame_activity_gen.wrapping_add(1);
    }

    /// Returns the primary BCP-47 locale tag for `navigator.language` and
    /// ECMA-402 `Intl` defaults (falling back to `"en-US"` if empty).
    pub fn default_locale(&self) -> &str {
        self.languages
            .first()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("en-US")
    }

    /// Updates the ordered BCP-47 language preference list exposed through
    /// `navigator.language`, `navigator.languages`, and `Intl` defaults.
    /// Empty entries are filtered out; an empty list falls back to
    /// `["en-US", "en"]`. Invalidates the cached `navigator.languages` array
    /// only when the effective list changes.
    pub fn set_languages(&mut self, languages: Vec<String>) {
        let mut cleaned = Vec::with_capacity(languages.len());
        for tag in languages {
            let trimmed = tag.trim();
            if !trimmed.is_empty() && !cleaned.iter().any(|existing| existing == trimmed) {
                cleaned.push(trimmed.to_owned());
            }
        }
        if cleaned.is_empty() {
            cleaned.push(String::from("en-US"));
            cleaned.push(String::from("en"));
        }
        if self.languages != cleaned {
            self.languages = cleaned;
            self.navigator_languages_obj = None;
            self.workers.set_languages(&self.languages);
        }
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
        // The same native storage always represents one JS ArrayBuffer.
        // Use pointer identity only as a key. The map is swept with the heap.
        let (proto, backing) = match &kind {
            ObjectKind::ArrayBuffer(buf) => {
                let key = buf.key();
                if let Some(&id) = self.buffer_objects.get(&key) {
                    return id;
                }
                (self.dom_interfaces.get(if buf.is_shared() { "SharedArrayBuffer" } else { "ArrayBuffer" }).copied().or(proto), Some(key))
            }
            ObjectKind::TypedArray { kind, .. } =>
                (self.dom_interfaces.get(kind.name()).copied().or(proto), None),
            ObjectKind::DataView { .. } => (Some(self.dataview_proto), None),
            _ => (proto, None),
        };
        let dda = matches!(&kind, ObjectKind::NodeCollection(c) if c.is_all());
        self.allocs_since_gc += 1;
        let slot = self.heap.allocate();
        self.heap[slot].reuse(proto, kind);
        let id = ObjId::allocated(slot, dda);
        self.heap[id.0].realm = self.realms.current;
        if let Some(key) = backing {
            self.buffer_objects.insert(key, id);
        }
        self.gc_gen.record_alloc(id);
        id
    }

    pub fn alloc_plain_obj(&mut self) -> ObjId {
        self.alloc_obj(Some(self.object_proto), ObjectKind::Ordinary)
    }

    pub fn alloc_array(&mut self, items: Vec<JsVal>) -> ObjId {
        self.alloc_obj(
            Some(self.array_proto),
            ObjectKind::Array(ArrayPayload::from_values(items)),
        )
    }

    pub fn alloc_frozen_array(&mut self, items: Vec<JsVal>) -> ObjId {
        let arr = self.alloc_array(items);
        let obj = &mut self.heap[arr.0];
        obj.extensible = false;
        obj.sealed_elements = true;
        obj.frozen_elements = true;
        obj.length_readonly = true;
        arr
    }

    pub fn record_script_parser_doc(&mut self, nid: NodeId, doc_id: NodeId) {
        self.script_parser_docs.insert(nid, doc_id);
    }

    pub fn clear_script_parser_doc(&mut self, nid: NodeId) {
        self.script_parser_docs.remove(&nid);
    }

    pub fn mark_script_unstarted(&mut self, nid: NodeId) {
        self.created_scripts.insert(nid);
    }

    pub fn record_script_prepared(&mut self, nid: NodeId) {
        if let Some(node) = self.doc.nodes.get(nid.0) {
            self.script_prep_docs.insert(nid, node.owner_doc);
        }
    }

    pub fn script_can_execute_in_current_doc(&self, nid: NodeId) -> bool {
        if self.invalidated_scripts.contains(&nid) {
            return false;
        }
        let Some(node) = self.doc.nodes.get(nid.0) else {
            return false;
        };
        let cur_doc = node.owner_doc;
        if let Some(&parser_doc) = self.script_parser_docs.get(&nid)
            && parser_doc != cur_doc
        {
            return false;
        }
        if let Some(&prep_doc) = self.script_prep_docs.get(&nid)
            && prep_doc != cur_doc
        {
            return false;
        }
        true
    }

    pub fn mark_parser_blocking_script(&mut self, nid: NodeId) {
        self.parser_blocking_scripts.insert(nid);
    }

    pub fn take_parser_blocking_script(&mut self, nid: NodeId) -> bool {
        self.parser_blocking_scripts.remove(&nid)
    }

    pub fn begin_parser_script(&mut self, nid: NodeId) {
        let doc = self
            .doc
            .nodes
            .get(nid.0)
            .map_or_else(|| self.doc.root(), |node| node.owner_doc);
        self.active_parser_docs.push(doc);
    }

    pub fn end_parser_script(&mut self) {
        self.active_parser_docs.pop();
    }

    pub fn push_current_script(&mut self, next: Option<NodeId>) -> SavedCurrentScript {
        let prev_global = std::mem::replace(&mut self.current_script, next);
        let doc_slot = match next {
            Some(nid) => {
                let in_shadow = self.doc.shadow(self.doc.tree_root_id(nid)).is_some();
                if let Some(node) = self.doc.nodes.get(nid.0) {
                    let doc_id = node.owner_doc;
                    let prev_doc = if in_shadow {
                        self.doc_current_scripts.remove(&doc_id)
                    } else {
                        self.doc_current_scripts.insert(doc_id, nid)
                    };
                    Some((doc_id, prev_doc))
                } else {
                    None
                }
            }
            None => {
                let doc_id = self.current_doc_root();
                let prev_doc = self.doc_current_scripts.remove(&doc_id);
                prev_doc.map(|p| (doc_id, Some(p)))
            }
        };
        SavedCurrentScript {
            prev_global,
            doc_slot,
        }
    }

    pub fn pop_current_script(&mut self, saved: SavedCurrentScript) {
        self.current_script = saved.prev_global;
        if let Some((doc_id, prev_doc)) = saved.doc_slot {
            match prev_doc {
                Some(prev_nid) => {
                    self.doc_current_scripts.insert(doc_id, prev_nid);
                }
                None => {
                    self.doc_current_scripts.remove(&doc_id);
                }
            }
        }
    }

    pub fn alloc_native_fn(&mut self, name: &'static str, func: NativeFn) -> ObjId {
        self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::Native { name, func }),
        )
    }

    pub fn alloc_env(&mut self, parent: Option<EnvId>, is_function_scope: bool) -> EnvId {
        self.alloc_env_inner(parent, is_function_scope, true)
    }
    #[inline]
    fn alloc_temp_env(&mut self, parent: Option<EnvId>) -> EnvId {
        self.alloc_env_inner(parent, false, false)
    }
    fn alloc_env_inner(&mut self, parent: Option<EnvId>, is_function_scope: bool, track: bool) -> EnvId {
        self.allocs_since_gc += 1;
        let strict=parent.is_some_and(|id|self.envs[id.0].strict);
        let tail_calls=!is_function_scope && parent.is_some_and(|id|self.envs[id.0].tail_calls);
        let with_active=parent.is_some_and(|id|self.envs[id.0].with_object||self.envs[id.0].with_active);
        let may_eval=parent.is_some_and(|id|self.envs[id.0].may_eval);
        let slot=if let Some(slot)=self.free_envs.pop(){
            let env=&mut self.envs[slot];
            env.parent=parent;
            env.is_function_scope=is_function_scope;
            env.strict=strict;
            env.with_object=false;
            env.with_active=with_active;
            env.may_eval=may_eval;
            env.parameters=false;
            env.catch_parameter=false;
            env.resources=None;
            env.tail_calls=tail_calls;
            env.generation=env.generation.wrapping_add(1);
            env.live=true;
            debug_assert!(env.bindings.is_empty());
            slot
        }else{
            let slot=self.envs.len();
            if slot>=65536 && slot==self.envs.capacity() {
                self.envs.reserve_exact(slot/4);
            }
            self.envs.push(LexEnv{parent,is_function_scope,bindings:Slots::default(),strict,with_object:false,with_active,may_eval,parameters:false,catch_parameter:false,resources:None,tail_calls,generation:0,live:true});
            self.retained_scopes.push(false);
            slot
        };
        self.retained_scopes[slot]=self.call_depth==0;
        if track && self.call_depth>0 {self.call_scopes.push((EnvId(slot), self.envs[slot].generation));}
        EnvId(slot)
    }

    fn retain_scope(&mut self, mut id:EnvId) {
        while !self.retained_scopes[id.0] {
            self.retained_scopes[id.0]=true;
            let Some(parent)=self.envs[id.0].parent else{break};
            id=parent;
        }
    }
    fn release_env_slot(&mut self, id:usize){
        // Allocation pops the most recently released scope. After a large
        // sweep, dropping its buffer on every return would cause a fresh
        // allocation on the very next call. Evict the far end of the
        // retained window instead, keeping the total bounded.
        if let Some(i) = self.free_envs.len().checked_sub(RETAINED_ENV_SLOTS) {
            let oldest = self.free_envs[i];
            debug_assert!(!self.envs[oldest].live);
            self.envs[oldest].bindings.reset_for_pool(false, 0);
        }
        let scope=&mut self.envs[id];
        scope.parent=None;
        scope.resources=None;
        scope.generation=scope.generation.wrapping_add(1);
        scope.live=false;
        scope.bindings.reset_for_pool(true, ENV_BUFFER_CAP);
        self.free_envs.push(id);
        self.allocs_since_gc=self.allocs_since_gc.saturating_sub(1);
    }
    #[inline]
    fn release_temp_env(&mut self, id:EnvId){
        let slot=id.0;
        if self.retained_scopes[slot] || !self.envs[slot].live { return; }
        self.release_env_slot(slot);
    }
    fn release_call_scopes(&mut self, first:usize){
        while self.call_scopes.len()>first{
            let (id, cached_generation)=self.call_scopes.pop().unwrap();
            if self.envs[id.0].generation != cached_generation || !self.envs[id.0].live { continue; }
            if self.retained_scopes[id.0]{continue}
            self.release_env_slot(id.0);
        }
    }

    /// Returns `(live_objects, live_envs)` currently allocated on the JS VM heap.
    pub fn gc_live_counts(&self) -> (usize, usize) {
        (
            self.heap.live_slots(),
            self.envs.len().saturating_sub(self.free_envs.len()),
        )
    }

    /// Snapshot of GC telemetry (pause, live set, swept slots, deferred pages,
    /// and the exact heap-accounting snapshot recorded after the last cycle).
    pub fn gc_stats(&self) -> GcStats {
        self.gc_stats
    }

    /// Snapshot of generational & incremental GC telemetry (`JS-18` / `P0-02`).
    pub fn generational_gc_stats(&self) -> GenerationalGcStats {
        self.gc_gen.stats()
    }

    /// Opens an exact root-stack scope for scoped rooting across GC cycles.
    pub fn push_root_scope(&mut self, tag: &'static str, stack_map_id: Option<u32>) -> usize {
        self.gc_gen.roots.push_frame(tag, stack_map_id)
    }

    /// Closes an exact root-stack scope previously opened by [`Self::push_root_scope`].
    pub fn pop_root_scope(&mut self, depth: usize) {
        self.gc_gen.roots.pop_frame(depth);
    }

    /// Pushes an exact object root into the active root scope.
    pub fn push_root_obj(&mut self, id: ObjId) {
        self.gc_gen.roots.push_obj(id);
    }

    /// Pushes an exact lexical environment root into the active root scope.
    pub fn push_root_env(&mut self, id: EnvId) {
        self.gc_gen.roots.push_env(id);
    }

    /// Starts a bounded tri-color incremental mark cycle at top level (`call_depth == 0`).
    /// Returns `false` if active JS frames are on the stack (same root-set safety rule
    /// as `collect_garbage`).
    pub fn begin_incremental_gc(&mut self) -> bool {
        if self.call_depth != 0 {
            return false;
        }
        self.gc_gen.marker.begin(self.heap.len(), self.envs.len());
        for root_o in [
            self.global_obj,
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.boolean_proto,
            self.regexp_ctor,
            self.regexp_proto,
            self.regexp_exec,
            self.regexp_iterator,
            self.symbol_proto,
            self.string_iterator_proto,
            self.array_iterator_proto,
            self.array_next,
            self.array_values,
            self.location,
            self.number_proto,
            self.bigint_proto,
            self.promise_proto,
            self.promise_ctor,
            self.typed_array_proto,
            self.dataview_proto,
            self.map_proto,
            self.set_proto,
            self.dom_proto,
            self.canvas2d_proto,
            self.webgl_proto,
        ] {
            self.gc_gen.marker.mark_obj_gray(root_o);
        }
        for &root_o in self.gc_temp_roots.iter().chain(&self.kept_objects) {
            self.gc_gen.marker.mark_obj_gray(root_o);
        }
        for &proto in self.dom_interfaces.values() {
            self.gc_gen.marker.mark_obj_gray(proto);
        }
        self.gc_gen.marker.mark_env_gray(self.global_env);
        {
            use crate::v2::value::V2Value;
            for frame in &self.v2.frames {
                self.gc_gen.marker.mark_obj_gray(frame.fn_obj);
                self.gc_gen.marker.mark_env_gray(frame.closure);
                for value in frame
                    .regs
                    .iter()
                    .chain(&frame.consts)
                    .chain(std::iter::once(&frame.this))
                {
                    if let Some((idx, _)) = value.as_object() {
                        self.gc_gen.marker.mark_obj_gray(ObjId::new(idx));
                    }
                }
            }
        }
        let mut root_objs = Vec::new();
        let mut root_envs = Vec::new();
        self.gc_gen.roots.trace(
            |obj| root_objs.push(obj),
            |env| root_envs.push(env),
            |_| {},
        );
        for obj in root_objs {
            self.gc_gen.marker.mark_obj_gray(obj);
        }
        for env in root_envs {
            self.gc_gen.marker.mark_env_gray(env);
        }
        true
    }

    /// Advances an active tri-color incremental mark cycle by at most `work_budget`
    /// popped objects/environments. Returns `true` when marking completes (or idle).
    pub fn step_incremental_gc(&mut self, work_budget: usize) -> bool {
        if self.call_depth != 0 {
            return false;
        }
        let heap = &self.heap;
        let envs = &self.envs;
        self.gc_gen.marker.step(
            work_budget,
            |oid, mark_o, mark_e| {
                let cid = oid.0 >> CHUNK_SHIFT;
                let off = oid.0 & (CHUNK_SIZE - 1);
                let Some(chunk) = heap.chunk(cid) else { return };
                let obj = &chunk.slots[off];
                if !obj.alive {
                    return;
                }
                if let Some(p) = obj.proto() {
                    mark_o(p);
                }
                obj.props.for_each_entry(|_, slot| {
                    if let JsVal::Object(v) = slot.value {
                        mark_o(v);
                    }
                    if slot.accessor {
                        if let Some(g) = slot.getter() {
                            mark_o(g);
                        }
                        if let Some(s) = slot.setter() {
                            mark_o(s);
                        }
                    }
                });
                match &obj.kind {
                    ObjectKind::Array(ArrayPayload::Values(values)) => {
                        for item in values {
                            if let JsVal::Object(v) = *item {
                                mark_o(v);
                            }
                        }
                    }
                    ObjectKind::Map(entries) | ObjectKind::Set(entries) => {
                        for (k, v) in entries.iter() {
                            if let JsVal::Object(ko) = *k {
                                mark_o(ko);
                            }
                            if let JsVal::Object(vo) = *v {
                                mark_o(vo);
                            }
                        }
                    }
                    ObjectKind::Proxy { target, handler } => {
                        mark_o(*target);
                        mark_o(*handler);
                    }
                    ObjectKind::Promise(promise) => {
                        match &promise.state {
                            PromiseState::Fulfilled(JsVal::Object(v))
                            | PromiseState::Rejected(JsVal::Object(v)) => mark_o(*v),
                            _ => {}
                        }
                        for r in &promise.reactions {
                            if let Some(f) = r.on_fulfilled {
                                mark_o(f);
                            }
                            if let Some(f) = r.on_rejected {
                                mark_o(f);
                            }
                            for id in r.target.roots() {
                                mark_o(id);
                            }
                        }
                    }
                    ObjectKind::Function(JsFunction::User { closure, extra, .. }) => {
                        mark_e(*closure);
                        if let Some(extra) = extra {
                            if let Some(JsVal::Object(t)) = extra.lexical_this {
                                mark_o(t);
                            }
                            if let Some(sc) = extra.home {
                                mark_o(sc);
                            }
                        }
                    }
                    ObjectKind::Function(JsFunction::Bound(b)) => {
                        mark_o(b.target);
                        if let JsVal::Object(t) = b.bound_this {
                            mark_o(t);
                        }
                        for a in &b.bound_args {
                            if let JsVal::Object(ao) = *a {
                                mark_o(ao);
                            }
                        }
                    }
                    _ => {}
                }
            },
            |eid, mark_o, mark_e| {
                let Some(env) = envs.get(eid.0) else { return };
                if !env.live {
                    return;
                }
                if let Some(p) = env.parent {
                    mark_e(p);
                }
                if let Some(id) = env.resources {
                    mark_o(id);
                }
                env.bindings.for_each_entry(|_, entry| {
                    if let JsVal::Object(v) = entry.val {
                        mark_o(v);
                    }
                });
            },
        )
    }

    /// Completes an active incremental mark cycle by exporting its mark summary
    /// and running the authoritative full sweep (preserving ephemerons, detached
    /// DOM trees, and host subsystems until full write-barrier coverage lands).
    pub fn finish_incremental_gc(&mut self) -> Option<(usize, usize)> {
        if self.call_depth != 0 || !self.gc_gen.marker.is_active() {
            return None;
        }
        let (obj_marked, env_marked) = self.gc_gen.marker.finish(self.heap.len(), self.envs.len());
        let marked_objs = obj_marked.iter().filter(|&&m| m).count();
        let marked_envs = env_marked.iter().filter(|&&m| m).count();
        self.collect_garbage();
        Some((marked_objs, marked_envs))
    }

    /// Current heap accounting: objects, pages/slots, out-of-line
    /// properties/strings/arrays/envs and the deferred queue are scanned
    /// exactly for this runtime's own heap. Dedicated workers contribute the
    /// last snapshot they published; this call requests a refresh from each
    /// live worker without blocking on a busy one, so their totals can lag
    /// until the worker's next turn. Walks only occupied slots; callers that
    /// need it periodically (the Performance panel, telemetry probes) should
    /// cache between polls.
    pub fn heap_memory_stats(&self) -> perf::HeapMemoryStats {
        self.workers.request_heap_refresh();
        let arena = self.heap.stats();
        let mut acc = perf::HeapAccountAcc::default();
        let mut live_objects = 0usize;
        self.heap.for_each_live(|_, obj| {
            live_objects += 1;
            perf::account_object(obj, &mut acc);
        });
        let mut live_envs = 0usize;
        for env in &self.envs {
            if env.live {
                live_envs += 1;
                perf::account_env(env, &mut acc);
            }
        }
        let scratch_bytes = self.gc_heap_acc.retained_bytes();
        self.finish_heap_memory_stats(
            arena,
            live_objects,
            live_envs,
            &mut acc,
            self.retained_free_prop_bytes,
            scratch_bytes,
        )
    }

    pub(crate) fn finish_heap_memory_stats(
        &self,
        arena: HeapArenaStats,
        live_objects: usize,
        live_envs: usize,
        acc: &mut perf::HeapAccountAcc,
        retained_free_prop_bytes: u64,
        scratch_bytes: u64,
    ) -> perf::HeapMemoryStats {
        // Buffers retained by swept-free environments live in the env slot
        // pool, not in reachable bindings.
        for env in &self.envs {
            if !env.live {
                acc.env_bytes = acc
                    .env_bytes
                    .saturating_add(env.bindings.accounted_bytes() as u64);
            }
        }
        acc.env_bytes = acc.env_bytes.saturating_add(
            (self.envs.capacity() * std::mem::size_of::<LexEnv>()
                + self.retained_scopes.capacity() * std::mem::size_of::<bool>()
                + self.free_envs.capacity() * std::mem::size_of::<usize>()) as u64,
        );
        acc.other_bytes = acc
            .other_bytes
            .saturating_add(retained_free_prop_bytes)
            .saturating_add(scratch_bytes);
        for &id in self.buffer_objects.values() {
            if let Some(obj) = self.heap.get(id.0)
                && obj.alive
                && let ObjectKind::ArrayBuffer(buf) = &obj.kind
            {
                // Registry-backed ArrayBuffers and standalone typed arrays
                // share `add_buffer`'s pointer dedup, so aliases and wrappers
                // materialized through `.buffer` are charged exactly once.
                acc.add_buffer(buf.key(), buf.len());
            }
        }
        for c in self.canvas2d_map.values() {
            acc.other_bytes = acc
                .other_bytes
                .saturating_add((c.surface.data.len() as u64) * 2);
        }
        for c in self.webgl_map.values() {
            acc.other_bytes = acc
                .other_bytes
                .saturating_add((c.color_buffer.len() as u64) * 3);
        }
        acc.other_bytes = acc
            .other_bytes
            .saturating_add(self.v2.heap.accounted_bytes() as u64);
        let deferred_buffers = self.gc_reclaim.pending_buffers();
        let deferred_pages = self.gc_reclaim.pending_chunks();
        let deferred_bytes = self.gc_reclaim.pending_bytes();
        let (worker_objects, worker_bytes) = self.workers.heap_totals();
        let total_bytes = arena
            .page_bytes
            .saturating_add(acc.prop_bytes)
            .saturating_add(acc.string_bytes)
            .saturating_add(acc.array_bytes)
            .saturating_add(acc.env_bytes)
            .saturating_add(acc.other_bytes)
            .saturating_add(deferred_bytes)
            .saturating_add(worker_bytes);
        perf::HeapMemoryStats {
            live_objects,
            live_envs,
            heap_pages: arena.pages,
            heap_slots: arena.slots,
            heap_span_slots: arena.span_slots,
            peak_live_objects: arena.peak_live_slots,
            peak_heap_pages: arena.peak_pages,
            object_bytes: arena.page_bytes,
            prop_bytes: acc.prop_bytes,
            string_bytes: acc.string_bytes,
            array_bytes: acc.array_bytes,
            env_bytes: acc.env_bytes,
            other_bytes: acc.other_bytes,
            deferred_bytes,
            deferred_buffers,
            deferred_pages,
            worker_objects,
            worker_bytes,
            total_bytes,
        }
    }

    /// Marks the popup handle associated with `popup_id` as closed by the host
    /// and releases its named-popup registration so future calls with the same
    /// name open a fresh tab.
    pub fn mark_popup_closed(&mut self, popup_id: u64) {
        let removed_win = self.popup_handles.remove(&popup_id);
        let rejected_win = self
            .rejected_close_handles
            .remove(&popup_id)
            .map(|(win, _, _)| win);
        for win in removed_win.into_iter().chain(rejected_win) {
            if self.heap.get(win.0).is_some_and(|o| o.alive) {
                self.set_hidden(win, "@@opened_closed", JsVal::Bool(true));
            }
        }
        let mut closed_names = Vec::new();
        self.named_popups.retain(|name, id| {
            if *id == popup_id {
                closed_names.push(name.clone());
                false
            } else {
                true
            }
        });
        for name in &closed_names {
            self.host_named_windows.remove(name);
        }
        self.popup_realms.remove(&popup_id);
        self.popup_locations.remove(&popup_id);
        self.popup_closables.remove(&popup_id);
    }

    /// Optimistically marks a popup handle closed after a local `win.close()` call,
    /// retaining it briefly so a host rejection on a non-script-closable target
    /// can restore `closed = false`.
    pub(crate) fn mark_popup_closed_optimistic(&mut self, popup_id: u64) {
        let removed_win = self.popup_handles.remove(&popup_id);
        if let Some(win) = removed_win
            && self.heap.get(win.0).is_some_and(|o| o.alive)
        {
            self.set_hidden(win, "@@opened_closed", JsVal::Bool(true));
        }
        let mut closed_names = Vec::new();
        self.named_popups.retain(|name, id| {
            if *id == popup_id {
                closed_names.push(name.clone());
                false
            } else {
                true
            }
        });
        for name in &closed_names {
            self.host_named_windows.remove(name);
        }
        let removed_realm = self.popup_realms.remove(&popup_id).unwrap_or((0, 0));
        if let Some(win) = removed_win {
            if self.rejected_close_handles.len() >= 32
                && let Some(&evict_key) = self.rejected_close_handles.keys().next()
            {
                self.rejected_close_handles.remove(&evict_key);
            }
            self.rejected_close_handles
                .insert(popup_id, (win, removed_realm, closed_names.into_iter().next()));
        }
    }

    /// Updates script-closability of an opened popup handle. When the host rejects
    /// a close on a non-script-closable browsing context, restores `closed = false`
    /// and returns `true`.
    pub fn mark_popup_closable(&mut self, popup_id: u64, closable: bool) -> bool {
        if self.popup_closables.len() >= 128
            && !self.popup_closables.contains_key(&popup_id)
            && let Some(&evict) = self.popup_closables.keys().next()
        {
            self.popup_closables.remove(&evict);
        }
        self.popup_closables.insert(popup_id, closable);
        if let Some(&win) = self.popup_handles.get(&popup_id)
            && self.heap.get(win.0).is_some_and(|o| o.alive)
        {
            self.set_hidden(win, "@@opened_closable", JsVal::Bool(closable));
            return false;
        }
        if !closable
            && let Some((win, realm, name)) = self.rejected_close_handles.remove(&popup_id)
            && self.heap.get(win.0).is_some_and(|o| o.alive)
        {
            self.set_hidden(win, "@@opened_closed", JsVal::Bool(false));
            self.set_hidden(win, "@@opened_closable", JsVal::Bool(false));
            self.popup_handles.insert(popup_id, win);
            self.popup_realms.insert(popup_id, realm);
            if let Some(n) = name
                && !n.is_empty()
            {
                self.named_popups.insert(n.clone(), popup_id);
                self.host_named_windows.insert(n, false);
            }
            return true;
        }
        false
    }

    /// Synchronizes `named_popups` when an opened popup changes its live `window.name`.
    pub fn mark_popup_renamed(&mut self, popup_id: u64, new_name: &str) {
        self.named_popups.retain(|_, id| *id != popup_id);
        if !new_name.is_empty()
            && let Some(&win) = self.popup_handles.get(&popup_id)
            && self.heap.get(win.0).is_some_and(|o| o.alive)
            && !matches!(
                self.get_hidden(win, "@@opened_closed"),
                Some(JsVal::Bool(true))
            )
        {
            self.named_popups.insert(new_name.to_owned(), popup_id);
        }
    }

    /// Synchronizes an opened popup handle's live committed URL and origin
    /// (empty `url` with `"null"` origin marks a cross-origin destination so
    /// reads throw `SecurityError` without exposing cross-origin URLs).
    pub fn mark_popup_navigated(&mut self, popup_id: u64, url: &str, origin: &str) {
        if self.popup_locations.len() >= 128
            && !self.popup_locations.contains_key(&popup_id)
            && let Some(&evict) = self.popup_locations.keys().next()
        {
            self.popup_locations.remove(&evict);
        }
        self.popup_locations
            .insert(popup_id, (url.to_owned(), origin.to_owned()));
        if let Some(&win) = self.popup_handles.get(&popup_id)
            && self.heap.get(win.0).is_some_and(|o| o.alive)
            && let Some(JsVal::Object(loc_id)) = self.get_hidden(win, "@@opened_loc")
            && self.heap.get(loc_id.0).is_some_and(|o| o.alive)
        {
            if url.is_empty() || origin.is_empty() || origin == "null" {
                self.set_hidden(loc_id, "@@opened_cross_origin", JsVal::Bool(true));
                self.set_hidden(loc_id, "@@opened_origin", JsVal::str("null"));
            } else {
                self.set_hidden(loc_id, "@@opened_cross_origin", JsVal::Bool(false));
                self.set_hidden(loc_id, "@@opened_href", JsVal::str(url));
                self.set_hidden(loc_id, "@@opened_origin", JsVal::str(origin));
            }
        }
    }

    /// Installs an embedder-provided parser pool for background module
    /// pre-parse. Fetched JavaScript modules larger than 4 KiB are parsed on
    /// the pool and handed to the document thread already parsed; when unset,
    /// module sources parse on the document thread as before.
    pub fn set_module_preparse_pool(&mut self, pool: crate::vm::modules::ModuleParsePool) {
        self.module_preparse_pool = Some(pool);
    }

    /// Sets the per-script AST budget for this runtime. Each tab derives it
    /// from its renderer memory limit (`ferrum_js::parser::ast_budget_for_memory_limit`);
    /// the default is [`MAX_AST_BYTES`]. The budget applies to every classic
    /// script, `eval`, `new Function` and ES module parsed by this runtime and
    /// is inherited by nested parses via the active script origin.
    pub fn set_ast_budget(&mut self, budget: usize) {
        self.ast_budget = budget;
    }

    /// Returns the per-script AST budget currently configured on this runtime.
    pub fn ast_budget(&self) -> usize {
        self.ast_budget
    }

    /// Returns the AST budget of the innermost active script/eval/function
    /// frame (`ScriptOrigin` recorded by the outer parser), or the runtime
    /// default when no parsed frame is active.
    pub(crate) fn current_ast_budget(&self) -> usize {
        for frame in self.active_calls.iter().rev() {
            if let Some(origin) = frame.origin.as_deref() {
                return origin.ast_budget();
            }
            if let Some(id) = frame.fn_obj
                && let Some(obj) = self.heap.get(id.0)
                && let ObjectKind::Function(JsFunction::User { ast, .. }) = &obj.kind
                && let Some(src) = &ast.source
            {
                return src.origin.ast_budget();
            }
        }
        self.ast_budget
    }

    /// Updates the set of live host-managed named windows reachable in this
    /// tab's browsing-context group along with whether each is script-closable.
    pub fn set_host_named_windows(&mut self, names: &[(String, bool)]) {
        self.host_named_windows.clear();
        for (name, closable) in names.iter().take(64) {
            if !name.is_empty() && name.len() <= 4096 {
                self.host_named_windows.insert(name.clone(), *closable);
            }
        }
    }

    /// Marks all opener reply proxies for `(opener_tab_id, opener_nav_gen, popup_id)`
    /// as closed when the opener tab closes.
    pub fn mark_opener_closed(&mut self, opener_tab_id: u32, opener_nav_gen: u64, popup_id: u64) {
        let mut closed = Vec::new();
        self.opener_reply_handles.retain(|&(tid, nav_gen, pid, _), &mut proxy| {
            if tid == opener_tab_id && nav_gen == opener_nav_gen && pid == popup_id {
                closed.push(proxy);
                false
            } else {
                true
            }
        });
        for proxy in closed {
            if self.heap.get(proxy.0).is_some_and(|o| o.alive) {
                self.set_hidden(proxy, "@@reply_closed", JsVal::Bool(true));
            }
        }
    }

    /// Initializes `window.opener` on a newly created popup document before any
    /// page scripts execute, binding it to the host-routed opener reply proxy.
    pub fn set_window_opener(&mut self, opener_tab_id: u32, opener_nav_gen: u64, popup_id: u64) {
        self.with_realm(0, |rt| {
            let proxy = crate::web_apis::opener_reply_proxy(
                rt,
                opener_tab_id,
                opener_nav_gen,
                popup_id,
                None,
            );
            rt.set_global("opener", JsVal::Object(proxy));
        });
    }

    /// Returns true if `realm`'s `window.name` equals `target`.
    pub fn window_name_matches(&self, realm: u16, target: &str) -> bool {
        !target.is_empty()
            && crate::frames::window_name_for_realm(self, realm).as_deref() == Some(target)
    }

    /// Returns true if this runtime opened and owns the popup handle `popup_id`.
    pub fn owns_popup(&self, popup_id: u64) -> bool {
        self.popup_realms.contains_key(&popup_id) || self.popup_handles.contains_key(&popup_id)
    }

    /// Registers a named-anchor popup ID against its opening `realm` so replies
    /// via `window.opener.postMessage` route back to that realm even when no
    /// script handle was returned up front.
    pub fn register_anchor_popup(&mut self, popup_id: u64, realm: u16) {
        if let Some(identity) = self.realms.realm_identity(realm) {
            self.popup_realms.insert(popup_id, identity);
        }
    }

    /// Returns the effective sandbox flags active on `realm`.
    pub fn realm_effective_popup_sandbox(&self, realm: u16) -> Option<crate::PopupSandbox> {
        crate::realms::effective_popup_sandbox(self, realm)
    }

    /// Returns the inherited sandbox flags for a popup opened from `realm`.
    pub fn realm_inherited_popup_sandbox(&self, realm: u16) -> Option<crate::PopupSandbox> {
        crate::realms::inherited_sandbox_for_popup(self, realm)
    }

    /// Returns whether `realm` permits opening auxiliary popup tabs.
    pub fn realm_allows_popup(&self, realm: u16) -> bool {
        crate::realms::sandbox_allows_popup(self, realm)
    }

    /// Delivers a host-routed cross-tab `postMessage` payload to this document's
    /// target window (`realm 0` for messages from opener, or the opening realm
    /// for replies from a popup), verifying `target_origin` before dispatching.
    pub fn deliver_popup_message(
        &mut self,
        source: crate::PopupSource,
        payload: &[u8],
        source_origin: String,
        target_origin: &str,
    ) -> bool {
        let Ok(snapshot) =
            crate::structured::Snapshot::from_packet(payload, crate::MAX_POPUP_MESSAGE_BYTES)
        else {
            return false;
        };
        let target_realm = match source {
            crate::PopupSource::Opener(..) | crate::PopupSource::ReboundPopup(_) => 0,
            crate::PopupSource::Popup(popup_id, reply_realm) => {
                let Some((realm, gen_id)) =
                    reply_realm.or_else(|| self.popup_realms.get(&popup_id).copied())
                else {
                    return false;
                };
                if !self.realms.is_active_identity(realm, gen_id) {
                    return false;
                }
                realm
            }
        };
        self.with_realm(target_realm, |rt| {
            let receiver_origin = if crate::realms::effective_popup_sandbox(rt, target_realm)
                .is_some_and(|sb| !sb.allow_same_origin)
            {
                String::from("null")
            } else {
                crate::frames::origin_string(rt)
            };
            let matches_origin = target_origin == "*"
                || (!target_origin.is_empty()
                    && target_origin != "null"
                    && receiver_origin == target_origin);
            if !matches_origin {
                return false;
            }
            let (kind, data) = if snapshot.allowed(rt) {
                ("message", snapshot.restore_with_ports(rt, &[]))
            } else {
                ("messageerror", JsVal::Null)
            };
            let source_val = match source {
                crate::PopupSource::Opener(tab_id, nav_gen, popup_id, sender_realm) => {
                    JsVal::Object(crate::web_apis::opener_reply_proxy(
                        rt,
                        tab_id,
                        nav_gen,
                        popup_id,
                        sender_realm,
                    ))
                }
                crate::PopupSource::Popup(popup_id, _) => {
                    let handle = rt
                        .popup_handles
                        .get(&popup_id)
                        .copied()
                        .filter(|&id| rt.heap.get(id.0).is_some_and(|o| o.alive))
                        .unwrap_or_else(|| {
                            crate::web_apis::rebind_popup_window_handle(rt, popup_id, target_realm)
                        });
                    JsVal::Object(handle)
                }
                crate::PopupSource::ReboundPopup(popup_id) => {
                    let handle = rt
                        .popup_handles
                        .get(&popup_id)
                        .copied()
                        .filter(|&id| rt.heap.get(id.0).is_some_and(|o| o.alive))
                        .unwrap_or_else(|| {
                            crate::web_apis::rebind_popup_window_handle(rt, popup_id, 0)
                        });
                    JsVal::Object(handle)
                }
            };
            let ev = crate::events::create(rt, kind, true);
            rt.set_prop_raw(ev, "source", source_val);
            rt.set_prop_raw(ev, "origin", JsVal::str(source_origin));
            rt.set_prop_raw(ev, "data", data);
            let ports_arr = rt.alloc_frozen_array(Vec::new());
            rt.set_prop_raw(ev, "ports", JsVal::Object(ports_arr));
            rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(true));
            rt.step_budget = rt.task_budget();
            crate::events::dispatch_dom(rt, None, ev);
            true
        })
    }

    /// Returns the effective serialized origin of `realm`, or `None` for opaque/sandboxed origins.
    pub fn realm_effective_origin(&mut self, realm: u16) -> Option<String> {
        crate::web_apis::effective_creator_origin(self, realm)
    }

    /// Resolves and navigates an existing connected `<iframe>` matching `name`
    /// reachable from `realm`. Returns `true` if a named iframe was found.
    pub fn navigate_named_iframe(
        &mut self,
        realm: u16,
        name: &str,
        url: ferrum_net::Url,
        referrer_policy: Option<ferrum_net::ReferrerPolicy>,
    ) -> bool {
        let Some(frame_nid) = crate::realms::find_named_iframe_from_realm(self, realm, name) else {
            return false;
        };
        let base_url = self
            .realms
            .document_base_url_for(realm, &self.document_base_url)
            .clone();
        let _ = crate::realms::navigate_iframe_node(
            self,
            frame_nid,
            url.to_string(),
            &base_url,
            false,
            self.fullscreen.transient(),
            referrer_policy,
        );
        true
    }

    /// Resolves the shape produced by appending `key` to `from`. Equivalent
    /// key chains share one shape, so the published layout (key -> slot) is
    /// created once and reused by every object taking the transition.
    #[inline]
    pub(crate) fn transition_shape(&mut self, from: u32, key: &str) -> u32 {
        if from == 0 || self.shape_count >= MAX_SHAPES {
            return 0;
        }
        let Some(parent) = self.shapes.get(from as usize) else {
            return 0;
        };
        if let Some(&next) = parent.transitions.get(key) {
            return next;
        }
        let next = self.next_shape_id;
        if next == u32::MAX {
            return 0;
        }
        let slot = parent.size;
        let mut layout = parent.layout.clone();
        let name = JsString::from(key);
        layout.insert(name.clone(), slot);
        self.next_shape_id += 1;
        self.shape_count += 1;
        self.shapes.push(Shape {
            parent: from,
            key: name,
            size: slot + 1,
            layout,
            transitions: fx_hash_map(),
        });
        if let Some(parent) = self.shapes.get_mut(from as usize) {
            parent.transitions.insert(JsString::from(key), next);
        }
        next
    }

    /// Slot index `key` occupies in every object of `shape`. The caller still
    /// verifies the stored key at the returned index before trusting the slot.
    #[inline]
    pub(crate) fn shape_slot(&self, shape: u32, key: &str) -> Option<u32> {
        self.shapes.get(shape as usize)?.layout.get(key).copied()
    }

    pub(crate) fn trace_dom_nodes(&self, kind: &ObjectKind, mut visit: impl FnMut(NodeId)) {
        match kind {
            ObjectKind::DomNode(node) | ObjectKind::DomStyle(node)
            | ObjectKind::DomClassList(node) | ObjectKind::DomForList(node)
            | ObjectKind::Dataset(node)
            | ObjectKind::NamedNodeMap(node) | ObjectKind::ValidityState(node)
            | ObjectKind::ResolvedStyle(node, _) => {
                visit(*node);
            }
            ObjectKind::Attribute(attr) => {
                if let Some(node) = attr.owner_element {
                    visit(node);
                }
                visit(attr.owner_doc);
            }
            ObjectKind::NodeCollection(collection) => collection.trace_nodes(visit),
            ObjectKind::DomRange(index) => {
                if let Some(range) = self.ranges.get(*index) {
                    visit(range.start_container);
                    visit(range.end_container);
                }
            }
            ObjectKind::Selection(index) => {
                if let Some(state) = self.selections.get(*index)
                    && let Some(range) = state.range_idx.and_then(|i| self.ranges.get(i))
                {
                    visit(range.start_container);
                    visit(range.end_container);
                }
            }
            ObjectKind::TreeWalker(index) => {
                if let Some(walker) = self.tree_walkers.get(*index) {
                    visit(walker.root);
                    visit(walker.current_node);
                }
            }
            ObjectKind::Effect(effect) => {
                if let Some(target) = effect.target() {
                    visit(target);
                }
            }
            ObjectKind::LayoutObserver(observer) => observer.trace_nodes(&mut visit),
            ObjectKind::CssRuleList(node)
            | ObjectKind::CssStyleSheet(node)
            | ObjectKind::Canvas2D(node)
            | ObjectKind::WebGL(node) => visit(*node),
            _ => {}
        }
    }

    /// Runs a complete Mark-and-Sweep Garbage Collection cycle when at top-level (`call_depth == 0`),
    /// reclaiming dead closures, temporary arrays, TypedArrays, and frames into reusable slot freelists.
    pub fn collect_garbage(&mut self) {
        self.collect_garbage_mode(false);
    }

    /// Override the `FERRUM_V2` execution-path switch for this runtime
    /// (differential testing and the coverage harness).
    #[cfg(test)]
    pub(crate) fn set_v2_mode(&mut self, on: bool) {
        self.v2_mode = on;
    }

    /// Snapshot of the v2 coverage counters (calls, flat calls, bridge
    /// calls, per-reason rejections) — used by the coverage example and the
    /// differential tooling.
    pub fn v2_coverage(&self) -> crate::v2::exec::V2Coverage {
        self.v2.coverage()
    }

    fn collect_garbage_mode(&mut self, automatic: bool) {
        if self.call_depth > 0 {
            // Root-set audit (T-006): active call environments are not
            // mark roots (call_scopes is untraced), the AST and quick
            // interpreters keep intermediate JsVals in Rust locals/`frame`
            // and native builtins hold unrooted ObjIds/borrows. A collection
            // here would sweep live values, so it stays forbidden until
            // precise stack maps or an explicit shadow root stack exist.
            return;
        }
        self.with_perf_stage(
            PerfStage::JsGc,
            |rt| {
                format!("GC ({} objs)", rt.heap.live_slots())
            },
            |rt| rt.collect_garbage_inner(automatic),
        );
    }

    fn collect_garbage_inner(&mut self, automatic: bool) {
        let gc_start = Instant::now();
        let sample = ferrum_media::trace_start().map(|_| (Instant::now(), self.gc_live_counts()));
        // Reuse the accumulator (and its FxHashSet of accounted string
        // pointers) across stop-the-world cycles so GC does not build a
        // fresh SipHash table every collection.
        let mut heap_acc = std::mem::take(&mut self.gc_heap_acc);
        heap_acc.reset();
        if !automatic {
            // Explicit collection retains its synchronous release guarantee.
            self.gc_reclaim = reclaim::Queue::default();
        }
        // Identifier cache entries hold raw JsVal snapshots; dropping them
        // avoids keeping freed/reused heap slots reachable across a sweep.
        self.ident_cache.clear();
        let mut obj_marked = std::mem::take(&mut self.gc_obj_marked);
        obj_marked.clear();
        obj_marked.resize(self.heap.len(), false);
        let mut env_marked = std::mem::take(&mut self.gc_env_marked);
        env_marked.clear();
        env_marked.resize(self.envs.len(), false);
        let mut obj_work = std::mem::take(&mut self.gc_obj_work);
        obj_work.clear();
        let mut env_work = std::mem::take(&mut self.gc_env_work);
        env_work.clear();
        // Values in a weak map stay alive iff their keys are reachable.
        // Resolve pending edges when a newly reached key leaves the worklist.
        let mut weak_values: FxHashMap<ObjId, Vec<ObjId>> = fx_hash_map();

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
        // A reference to any part of a detached tree makes the other
        // wrappers observable through navigation, ranges and static lists.
        // Visit each such tree only once, without rooting unrelated removals.
        // Every visited node is also recorded so the DOM arena can reclaim
        // detached subtrees that are not reachable from script or runtime
        // tables after the sweep.
        let mut detached = std::collections::HashSet::new();
        let mut dom_live: std::collections::HashSet<NodeId> = std::collections::HashSet::new();

        // 1. Mark all GC roots
        for root_o in [
            self.global_obj,
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.boolean_proto,self.regexp_ctor,self.regexp_proto,self.regexp_exec,self.regexp_iterator,
            self.symbol_proto,
            self.string_iterator_proto,
            self.array_iterator_proto,
            self.array_next,
            self.array_values,
            self.location,
            self.number_proto,
            self.bigint_proto,
            self.promise_proto,
            self.promise_ctor,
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
        for &root_o in self.gc_temp_roots.iter().chain(&self.kept_objects) {
            mark_obj(root_o, &mut obj_marked, &mut obj_work);
        }
        self.gc_gen.roots.trace(
            |obj| mark_obj(obj, &mut obj_marked, &mut obj_work),
            |env| mark_env(env, &mut env_marked, &mut env_work),
            |desc| self.v2.heap.mark(desc),
        );
        for frame in &self.active_calls {
            if let Some(fn_id) = frame.fn_obj {
                mark_obj(fn_id, &mut obj_marked, &mut obj_work);
            }
        }
        // v2 interpreter frames are roots: register files, string-const
        // caches and `this` hold V2Val words — object arena indices join
        // the object worklist, heap-table descriptors are marked so the v2
        // sweep below keeps them. The frames are empty unless a v2
        // activation is parked here (tests, or future re-entrant paths).
        {
            use crate::v2::value::V2Value;
            for frame in &self.v2.frames {
                mark_obj(frame.fn_obj, &mut obj_marked, &mut obj_work);
                mark_env(frame.closure, &mut env_marked, &mut env_work);
                for value in frame
                    .regs
                    .iter()
                    .chain(&frame.consts)
                    .chain(std::iter::once(&frame.this))
                {
                    if let Some((idx, _)) = value.as_object() {
                        mark_obj(ObjId::new(idx), &mut obj_marked, &mut obj_work);
                    }
                    if let Some(d) = value.as_heap_ref() {
                        self.v2.heap.mark(d);
                    }
                }
            }
        }
        mark_env(self.global_env, &mut env_marked, &mut env_work);

        self.template_objects.retain(|_,(key,id)| {
            if key.strong_count()==0 {return false;}
            mark_obj(*id,&mut obj_marked,&mut obj_work);
            true
        });
        for &proto in self.dom_interfaces.values() {
            mark_obj(proto, &mut obj_marked, &mut obj_work);
        }
        // Compiled inline handlers pin their closure and §8.1.7.1 scope
        // chain. The element is a weak owner: entries of torn-down realms or
        // disconnected trees are dropped with their objects instead of
        // pinning detached graphs until eviction.
        let doomed: Vec<crate::events::AttrHandlerKey> = self
            .events
            .attr_handlers
            .keys()
            .filter(|key| {
                if !self.realms.is_active_identity(key.realm, key.realm_generation) {
                    return true;
                }
                let root = self.doc.host_including_root(key.node);
                !(root == self.doc.root()
                    || self.realms.is_connected_doc(root)
                    || crate::frames::live::connected(self, key.node))
            })
            .cloned()
            .collect();
        for key in doomed {
            self.events.attr_handlers.remove(&key);
        }
        for entry in self.events.attr_handlers.values() {
            mark_obj(entry.f, &mut obj_marked, &mut obj_work);
        }
        if let Some(langs_obj) = self.navigator_languages_obj {
            mark_obj(langs_obj, &mut obj_marked, &mut obj_work);
        }
        self.modules.trace(
            |obj| mark_obj(obj, &mut obj_marked, &mut obj_work),
            |env| mark_env(env, &mut env_marked, &mut env_work),
        );
        for root in self.requests.roots().chain(self.image_tasks.roots()).chain(self.media.roots()).chain(self.fullscreen.completions.iter().map(|p|p.0)).chain(self.custom.roots()).chain(self.queries.roots(self)) {
            mark_obj(root, &mut obj_marked, &mut obj_work);
        }
        let mut realm_marked = vec![false; self.realms.slot_count()];
        if (self.realms.current as usize) < realm_marked.len() {
            realm_marked[self.realms.current as usize] = true;
        }
        // Mark all active (connected) realms, pending message endpoints, and
        // active body-stream consumer target realms.
        let mut mark_realm_ids: Vec<u16> = self.realms.active_realms().collect();
        mark_realm_ids.extend(self.realms.pending_message_realms());
        mark_realm_ids.extend(self.streams.consumer_realms());
        mark_realm_ids.extend(self.requests.json.realms());
        for realm in mark_realm_ids {
            let idx = realm as usize;
            if idx < realm_marked.len() && !realm_marked[idx] {
                realm_marked[idx] = true;
                self.realms.trace_realm(
                    realm,
                    |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                    |e| mark_env(e, &mut env_marked, &mut env_work),
                );
                self.modules.trace_realm(
                    realm,
                    |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                    |e| mark_env(e, &mut env_marked, &mut env_work),
                );
            }
        }
        // Connected trees own their wrappers, including template contents.
        // Detached subtrees need a live reference here or in the embedding VM.
        let mut has_detached = false;
        for (&nid, &w) in &self.dom_wrappers {
            let root = self.doc.host_including_root(nid);
            if root == self.doc.root()
                || self.realms.is_connected_doc(root)
                || crate::frames::live::connected(self, nid)
            {
                mark_obj(w, &mut obj_marked, &mut obj_work);
            } else {
                has_detached = true;
            }
        }
        if has_detached {
            crate::frames::live::trace_parent_nodes(self, |node| {
                trace_dom_tree(
                    &self.doc,
                    &self.dom_wrappers,
                    &mut detached,
                    &mut dom_live,
                    node,
                    |wrapper| mark_obj(wrapper, &mut obj_marked, &mut obj_work),
                );
            });
        }
        for &w in self.frames.proxies.values() {
            mark_obj(w, &mut obj_marked, &mut obj_work);
        }
        for &loc in self.frames.location_proxies.values() {
            mark_obj(loc, &mut obj_marked, &mut obj_work);
        }
        if let Some(fe) = self.frames.frame_element_proxy {
            mark_obj(fe, &mut obj_marked, &mut obj_work);
        }
        crate::frames::live::trace_functions(&mut self.frames, |id| {
            mark_obj(id, &mut obj_marked, &mut obj_work);
        });
        for r in self.frames.mirror_realms() {
            let idx = r as usize;
            if idx < realm_marked.len() && !realm_marked[idx] {
                realm_marked[idx] = true;
                self.realms.trace_realm(
                    r,
                    |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                    |e| mark_env(e, &mut env_marked, &mut env_work),
                );
            }
        }
        for read in &self.reads { mark_obj(read.id, &mut obj_marked, &mut obj_work); }
        for id in self.web_storage.roots() {mark_obj(id,&mut obj_marked,&mut obj_work);}
        self.trace_waiters(|id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.workers.trace(self, |id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.streams.roots(|id|mark_obj(id,&mut obj_marked,&mut obj_work));
        self.indexed.trace(self,|id|mark_obj(id,&mut obj_marked,&mut obj_work));
        self.channels.trace(self, |id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.realtime.trace(self, |id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.crypto_jobs.trace(|id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.web_audio.trace(|id| mark_obj(id, &mut obj_marked, &mut obj_work));
        self.video_codecs.trace(|id| mark_obj(id, &mut obj_marked, &mut obj_work));
        for id in self.gamepads.roots() {
            mark_obj(id, &mut obj_marked, &mut obj_work);
        }
        self.media_session.trace(|id| mark_obj(id, &mut obj_marked, &mut obj_work));
        for id in self.events.roots().chain(self.trusted.roots()) {
            mark_obj(id, &mut obj_marked, &mut obj_work);
        }
        for l in self
            .doc_listeners
            .values()
            .chain(self.win_listeners.values())
            .flatten()
        {
            mark_obj(l.callback, &mut obj_marked, &mut obj_work);
            if let Some(id) = l.signal {
                mark_obj(id, &mut obj_marked, &mut obj_work);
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
        for t in self.timers.values() {
            mark_obj(t.callback, &mut obj_marked, &mut obj_work);
        }
        for cb in self.raf_queue.values().copied().chain(self.scheduling.roots()) {
            mark_obj(cb, &mut obj_marked, &mut obj_work);
        }
        if let Some(o) = self.history.object { mark_obj(o, &mut obj_marked, &mut obj_work); }
        for id in self.timeline.roots().chain(self.view.observers.roots()).chain(self.animations.roots()){
            mark_obj(id,&mut obj_marked,&mut obj_work);
        }
        for index in self.doc.mutations.roots() {
            mark_obj(ObjId::new(index), &mut obj_marked, &mut obj_work);
        }
        self.doc.mutations.trace_nodes(|node| {
            trace_dom_tree(
                &self.doc,
                &self.dom_wrappers,
                &mut detached,
                &mut dom_live,
                node,
                |wrapper| mark_obj(wrapper, &mut obj_marked, &mut obj_work),
            );
        });
        for &proto in &self.error_prototypes {
            mark_obj(proto,&mut obj_marked,&mut obj_work);
        }
        for job in &self.microtasks {
            let mt=match job {
                Job::Promise(mt)=>mt,
                Job::Callback(f)=>{
                    mark_obj(*f,&mut obj_marked,&mut obj_work);
                    continue;
                },
                Job::CallbackValue(f, value)=>{
                    mark_obj(*f,&mut obj_marked,&mut obj_work);
                    if let JsVal::Object(a) = value {
                        mark_obj(*a,&mut obj_marked,&mut obj_work);
                    }
                    continue;
                },
                Job::Thenable{promise,then,receiver}=>{
                    for id in [promise,then,receiver] {
                        mark_obj(*id,&mut obj_marked,&mut obj_work);
                    }
                    continue;
                },
                Job::Mutations=>continue,
            };
            if let Some(h) = mt.handler {
                mark_obj(h, &mut obj_marked, &mut obj_work);
            }
            if let JsVal::Object(a) = mt.arg {
                mark_obj(a, &mut obj_marked, &mut obj_work);
            }
            for id in mt.target.roots() {mark_obj(id, &mut obj_marked, &mut obj_work);}
        }

        // Only a sparse subset of objects has edges outside the heap. Build
        // an index once instead of hashing every reached object in every table.
        const EXTERNAL:u8=1;
        const WEAK:u8=2;
        let mut edges = std::mem::take(&mut self.gc_edges);
        edges.clear();
        edges.resize(self.heap.len(), 0u8);
        for id in self.video_codecs.owners() {
            edges[id.0] |= EXTERNAL;
        }
        for id in self.events.owners().chain(self.trusted.owners()).chain(self.classes.owners()).chain(self.media.owners()).chain(self.web_audio.owners()).chain(self.gamepads.owners()).chain(self.media_session.owners()).chain(self.continuations.keys().copied()).chain(self.async_arrays.keys().copied()).chain(self.requests.targets.keys().copied()) {
            edges[id.0] |= EXTERNAL;
        }
        // Cached DOM views are observable through their owner even without
        // a separate reference in JS. Treat the owner as their weak key so
        // retaining element.children does not pin unrelated removed trees.
        for (&node, &view) in self.attribute_maps.iter()
            .chain(self.attributes.iter().map(|((n, _, _), v)| (n, v)))
            .chain(self.dom_collections.iter().map(|((n, _), v)| (n, v)))
        {
            let Some(&owner) = self.dom_wrappers.get(&node) else { continue };
            if obj_marked[owner.0] {
                mark_obj(view, &mut obj_marked, &mut obj_work);
            } else {
                edges[owner.0] |= WEAK;
                weak_values.entry(owner).or_default().push(view);
            }
        }
        // Trace DOM node listeners, canvas contexts, and stylesheets unconditionally
        // ONLY while their backing node belongs to the live main document or an active
        // child realm; for detached nodes (including discarded child documents), trace
        // them only if the target node's wrapper is reachable so dead child realms are
        // fully reclaimed by GC.
        let is_live_node = |nid: NodeId| {
            let root = self.doc.host_including_root(nid);
            root == self.doc.root()
                || self.realms.is_connected_doc(root)
                || crate::frames::live::connected(self, nid)
        };
        for (&(nid, _), listeners) in &self.node_listeners {
            if is_live_node(nid) {
                for l in listeners {
                    mark_obj(l.callback, &mut obj_marked, &mut obj_work);
                    if let Some(id) = l.signal {
                        mark_obj(id, &mut obj_marked, &mut obj_work);
                    }
                }
            } else if let Some(&owner) = self.dom_wrappers.get(&nid) {
                if obj_marked[owner.0] {
                    for l in listeners {
                        mark_obj(l.callback, &mut obj_marked, &mut obj_work);
                        if let Some(id) = l.signal {
                            mark_obj(id, &mut obj_marked, &mut obj_work);
                        }
                    }
                } else {
                    edges[owner.0] |= WEAK;
                    let slot = weak_values.entry(owner).or_default();
                    for l in listeners {
                        slot.push(l.callback);
                        if let Some(id) = l.signal {
                            slot.push(id);
                        }
                    }
                }
            }
        }
        for (&nid, &(ctx_id, _)) in &self.canvas_contexts {
            if is_live_node(nid) {
                mark_obj(ctx_id, &mut obj_marked, &mut obj_work);
            } else if let Some(&owner) = self.dom_wrappers.get(&nid) {
                if obj_marked[owner.0] {
                    mark_obj(ctx_id, &mut obj_marked, &mut obj_work);
                } else {
                    edges[owner.0] |= WEAK;
                    weak_values.entry(owner).or_default().push(ctx_id);
                }
            }
        }
        if !self.style_sheets.is_empty() {
            let mut adopted_live: std::collections::HashSet<NodeId> = self
                .doc
                .all_adopted_stylesheets()
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            for doc_root in self.realms.active_child_doc_roots() {
                for (id, _) in self.doc.adopted_stylesheets_in(doc_root) {
                    adopted_live.insert(id);
                }
            }
            for (&nid, &sheet_id) in &self.style_sheets {
                if is_live_node(nid) || adopted_live.contains(&nid) {
                    mark_obj(sheet_id, &mut obj_marked, &mut obj_work);
                } else if let Some(&owner) = self.dom_wrappers.get(&nid) {
                    if obj_marked[owner.0] {
                        mark_obj(sheet_id, &mut obj_marked, &mut obj_work);
                    } else {
                        edges[owner.0] |= WEAK;
                        weak_values.entry(owner).or_default().push(sheet_id);
                    }
                }
            }
        }

        for &handle in self.popup_handles.values() {
            mark_obj(handle, &mut obj_marked, &mut obj_work);
        }
        for &(handle, _, _) in self.rejected_close_handles.values() {
            mark_obj(handle, &mut obj_marked, &mut obj_work);
        }
        for &handle in self.opener_reply_handles.values() {
            mark_obj(handle, &mut obj_marked, &mut obj_work);
        }

        // 2. Transitive closure over object graph & lexical environments
        let mut marked_objs = 0usize;
        while !obj_work.is_empty() || !env_work.is_empty() {
            while let Some(oid) = obj_work.pop() {
                marked_objs += 1;
                if edges[oid.0] & WEAK != 0 && let Some(values) = weak_values.remove(&oid) {
                    for v in values {
                        mark_obj(v, &mut obj_marked, &mut obj_work);
                    }
                }
                let obj = &self.heap[oid.0];
                perf::account_object_header(obj, &mut heap_acc);
                if !matches!(obj.kind, ObjectKind::Array(_)) {
                    perf::account_kind_extra(&obj.kind, &mut heap_acc);
                }
                let obj_realm = obj.realm as usize;
                if obj_realm < realm_marked.len() && !realm_marked[obj_realm] {
                    realm_marked[obj_realm] = true;
                    self.realms.trace_realm(
                        obj_realm as u16,
                        |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                        |e| mark_env(e, &mut env_marked, &mut env_work),
                    );
                    self.modules.trace_realm(
                        obj_realm as u16,
                        |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                        |e| mark_env(e, &mut env_marked, &mut env_work),
                    );
                }
                if edges[oid.0] & EXTERNAL != 0 {
                    self.classes.trace(oid,|obj|mark_obj(obj,&mut obj_marked,&mut obj_work));
                    if let Some(task) = self.async_arrays.get(&oid) {
                        task.trace(|o| mark_obj(o, &mut obj_marked, &mut obj_work));
                    }
                    if let Some(task) = self.continuations.get(&oid) {
                        task.trace(
                            |o| mark_obj(o, &mut obj_marked, &mut obj_work),
                            |e| mark_env(e, &mut env_marked, &mut env_work),
                        );
                    }
                    if let Some(handlers)=self.requests.targets.get(&oid){
                        for child in handlers.values(){mark_obj(*child,&mut obj_marked,&mut obj_work)}
                    }
                    if let Some(x)=self.requests.xhr.get(&oid){
                        for child in x.edges(){mark_obj(child,&mut obj_marked,&mut obj_work)}
                    }
                    for child in self.events.edges(oid).chain(self.trusted.edges(oid)).chain(self.media.edges(oid)).chain(self.media_session.edges(oid)).chain(self.web_audio.edges(oid)).chain(self.gamepads.edges(oid)) {
                        mark_obj(child, &mut obj_marked, &mut obj_work);
                    }
                    for child in self.video_codecs.edges(oid) {
                        mark_obj(child, &mut obj_marked, &mut obj_work);
                    }
                }
                if let Some(p) = obj.proto() {
                    mark_obj(p, &mut obj_marked, &mut obj_work);
                }
                obj.props.for_each_entry(|key, slot| {
                    heap_acc.add_string(key);
                    perf::account_value(&slot.value, &mut heap_acc);
                    if let JsVal::Object(v) = slot.value {
                        mark_obj(v, &mut obj_marked, &mut obj_work);
                    }
                    if slot.accessor {
                        if let Some(g) = slot.getter() {
                            mark_obj(g, &mut obj_marked, &mut obj_work);
                        }
                        if let Some(s) = slot.setter() {
                            mark_obj(s, &mut obj_marked, &mut obj_work);
                        }
                    }
                });
                if matches!(obj.kind,ObjectKind::Stream){
                    self.streams.edges(oid,|id|mark_obj(id,&mut obj_marked,&mut obj_work));
                }
                if matches!(obj.kind,ObjectKind::Indexed){
                    self.indexed.edges(oid,|id|mark_obj(id,&mut obj_marked,&mut obj_work));
                }
                let backing = match &obj.kind {
                    ObjectKind::TypedArray { view, .. } | ObjectKind::DataView { view } => Some(view.buffer.key()),
                    ObjectKind::WasmMemory(mem) => mem.local_data().map(|d| Rc::as_ptr(&d).cast()),
                    _ => None,
                };
                if let Some(&id) = backing.and_then(|b| self.buffer_objects.get(&b)) {
                    mark_obj(id, &mut obj_marked, &mut obj_work);
                }
                if let ObjectKind::WasmMemory(_) = &obj.kind
                    && let Some(&(sab, _)) = self.wasm_shared_buffers.get(&oid)
                {
                    mark_obj(sab, &mut obj_marked, &mut obj_work);
                }
                self.trace_dom_nodes(&obj.kind, |node| {
                    trace_dom_tree(
                        &self.doc,
                        &self.dom_wrappers,
                        &mut detached,
                        &mut dom_live,
                        node,
                        |wrapper| mark_obj(wrapper, &mut obj_marked, &mut obj_work),
                    );
                });
                match &obj.kind {
                    ObjectKind::DerivedThis(d)=>{
                        for id in [Some(d.owner),Some(d.target),d.receiver,d.instance].into_iter().flatten(){
                            mark_obj(id,&mut obj_marked,&mut obj_work);
                        }
                    }
                    ObjectKind::ClassScope(env) | ObjectKind::Arguments { owner: Some(env), .. } => {
                        mark_env(*env, &mut env_marked, &mut env_work)
                    }
                    ObjectKind::Generator(state)=>state.trace(|id|mark_obj(id,&mut obj_marked,&mut obj_work)),
                    ObjectKind::PerformanceObserver(o) => {
                        mark_obj(o.callback,&mut obj_marked,&mut obj_work);
                        for entry in &o.pending {mark_obj(entry.id,&mut obj_marked,&mut obj_work);}
                    }
                    ObjectKind::PerformanceList(entries) => {
                        for entry in entries {mark_obj(entry.id,&mut obj_marked,&mut obj_work);}
                    }
                    ObjectKind::LayoutObserver(o) => mark_obj(o.callback,&mut obj_marked,&mut obj_work),
                    ObjectKind::IntersectionObserverEntry(e) => {
                        for val in [
                            &e.root_bounds,
                            &e.bounding_client_rect,
                            &e.intersection_rect,
                            &e.target,
                        ] {
                            if let JsVal::Object(v) = *val {
                                mark_obj(v, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    ObjectKind::MutationObserver(callback) => mark_obj(*callback, &mut obj_marked, &mut obj_work),
                    ObjectKind::Body(body) => {
                        for o in body.roots() { mark_obj(o, &mut obj_marked, &mut obj_work); }
                    }
                    ObjectKind::WebUrl(url) => mark_obj(url.params, &mut obj_marked, &mut obj_work),
                    ObjectKind::Resources(state)=>state.trace(|id|mark_obj(id,&mut obj_marked,&mut obj_work)),
                    ObjectKind::Iterator(state)=>state.trace(|id|mark_obj(id,&mut obj_marked,&mut obj_work)),
                    ObjectKind::ArrayIterator{source:Some(source),..} | ObjectKind::PairIter { source, .. } => mark_obj(*source, &mut obj_marked, &mut obj_work),
                    ObjectKind::Pairs(p) => {
                        for id in p.roots() { mark_obj(id, &mut obj_marked, &mut obj_work); }
                    }
                    ObjectKind::Array(items) => {
                        heap_acc.array_bytes = heap_acc
                            .array_bytes
                            .saturating_add(items.heap_bytes() as u64);
                        if let ArrayPayload::Values(values) = items {
                            for item in values {
                                perf::account_value(item, &mut heap_acc);
                                if let JsVal::Object(v) = *item {
                                    mark_obj(v, &mut obj_marked, &mut obj_work);
                                }
                            }
                        }
                    }
                    ObjectKind::MessagePort(crate::channels::PortState::Entangled(guard)) => {
                        if let Some(peer) = self.channels.local_peer(guard) {
                            mark_obj(peer, &mut obj_marked, &mut obj_work);
                        }
                    }
                    ObjectKind::KeyIter { source: Some(id), .. } | ObjectKind::Crypto(Some(id)) => mark_obj(*id, &mut obj_marked, &mut obj_work),
                    ObjectKind::CryptoKey { algorithm, usages, .. } => {
                        mark_obj(*algorithm, &mut obj_marked, &mut obj_work);
                        mark_obj(*usages, &mut obj_marked, &mut obj_work);
                    }
                    ObjectKind::Animation(a) => {
                        for id in a.roots(){ mark_obj(id,&mut obj_marked,&mut obj_work); }
                    }
                    ObjectKind::Effect(e) => {
                        if let Some(id)=e.owner(){ mark_obj(id,&mut obj_marked,&mut obj_work); }
                    }
                    ObjectKind::Registry(reg) => {
                        for id in reg.roots() {
                            mark_obj(id, &mut obj_marked, &mut obj_work);
                        }
                    }
                    ObjectKind::WeakMap(entries) => {
                        for (k, v) in entries.iter() {
                            if let JsVal::Object(value) = *v {
                                if let JsVal::Object(key) = *k && !obj_marked[key.0] {
                                    edges[key.0] |= WEAK;
                                    weak_values.entry(key).or_default().push(value);
                                } else {
                                    mark_obj(value, &mut obj_marked, &mut obj_work);
                                }
                            }
                        }
                    }
                    ObjectKind::Map(entries) | ObjectKind::Set(entries) => {
                        for (k, v) in entries.iter() {
                            if let JsVal::Object(ko) = *k {
                                mark_obj(ko, &mut obj_marked, &mut obj_work);
                            }
                            if let JsVal::Object(vo) = *v {
                                mark_obj(vo, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    ObjectKind::RegExpIterator(iter)=>{if let Some(id)=iter.matcher{mark_obj(id,&mut obj_marked,&mut obj_work);}}
                    ObjectKind::Proxy { target, handler } => {
                        mark_obj(*target, &mut obj_marked, &mut obj_work);
                        mark_obj(*handler, &mut obj_marked, &mut obj_work);
                    }
                    ObjectKind::Promise(promise) => {
                        match &promise.state {
                            PromiseState::Fulfilled(JsVal::Object(v))
                            | PromiseState::Rejected(JsVal::Object(v)) => {
                                mark_obj(*v, &mut obj_marked, &mut obj_work);
                            }
                            _ => {}
                        }
                        for r in &promise.reactions {
                            if let Some(f) = r.on_fulfilled {
                                mark_obj(f, &mut obj_marked, &mut obj_work);
                            }
                            if let Some(f) = r.on_rejected {
                                mark_obj(f, &mut obj_marked, &mut obj_work);
                            }
                            for id in r.target.roots() {mark_obj(id, &mut obj_marked, &mut obj_work);}
                        }
                    }
                    ObjectKind::Function(JsFunction::User {
                        closure,
                        extra,
                        ..
                    }) => {
                        mark_env(*closure, &mut env_marked, &mut env_work);
                        if let Some(extra) = extra {
                            if let Some(JsVal::Object(t)) = extra.lexical_this {
                                mark_obj(t, &mut obj_marked, &mut obj_work);
                            }
                            if let Some(sc) = extra.home {
                                mark_obj(sc, &mut obj_marked, &mut obj_work);
                            }
                        }
                    }
                    ObjectKind::Intl(service) => {
                        if let Some(bound)=service.bound.get(){mark_obj(bound,&mut obj_marked,&mut obj_work);}
                    }
                    ObjectKind::Function(JsFunction::WasmExport(w)) =>
                        mark_obj(w.instance, &mut obj_marked, &mut obj_work),
                    ObjectKind::WasmInstance(_) | ObjectKind::WasmTable(_) |
                    ObjectKind::WasmGlobal(_) | ObjectKind::WasmExtern(_) |
                    ObjectKind::WasmGcRef { .. } |
                    ObjectKind::WasmTag(_) | ObjectKind::WasmException(_) => {
                        wasm::trace_with_js_exns(
                            &obj.kind,
                            &self.wasm_js_exceptions,
                            &self.wasm_gc_wrappers,
                            |id| {
                                mark_obj(id, &mut obj_marked, &mut obj_work);
                            },
                        );
                    }
                    ObjectKind::Function(JsFunction::Bound(b)) => {
                        mark_obj(b.target, &mut obj_marked, &mut obj_work);
                        if let JsVal::Object(t) = b.bound_this {
                            mark_obj(t, &mut obj_marked, &mut obj_work);
                        }
                        for a in &b.bound_args {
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
                heap_acc.env_bytes = heap_acc
                    .env_bytes
                    .saturating_add(env.bindings.accounted_bytes() as u64);
                if let Some(p) = env.parent {
                    mark_env(p, &mut env_marked, &mut env_work);
                }
                if let Some(id)=env.resources {
                    mark_obj(id,&mut obj_marked,&mut obj_work);
                }
                env.bindings.for_each_entry(|key, entry| {
                    heap_acc.add_string(key);
                    perf::account_value(&entry.val, &mut heap_acc);
                    if let JsVal::Object(v) = entry.val {
                        mark_obj(v, &mut obj_marked, &mut obj_work);
                    }
                });
            }
        }

        // 3. Sweep unmarked slots into reusable freelists & release memory
        self.buffer_objects.retain(|_, id| obj_marked[id.0]);
        self.buffer_limits.retain(|id,_| obj_marked[id.0]);
        self.wasm_shared_buffers.retain(|id, _| obj_marked[id.0]);
        self.wasm_gc_wrappers
            .retain(|_, (weak, id)| weak.strong_count() > 0 && obj_marked[id.0]);
        self.wasm_js_exceptions.retain(|_, (weak, val)| {
            weak.strong_count() > 0
                && match val {
                    JsVal::Object(id) => obj_marked[id.0],
                    _ => true,
                }
        });
        self.continuations.retain(|id, _| obj_marked[id.0]);
        self.async_arrays.retain(|id, _| obj_marked[id.0]);
        self.requests.xhr.retain(|id, _| obj_marked[id.0]);
        self.requests.targets.retain(|id,_|obj_marked[id.0]);
        self.dom_wrappers.retain(|_, id| obj_marked[id.0]);
        self.canvas_contexts.retain(|_, (id, _)| obj_marked[id.0]);
        self.style_sheets.retain(|_, id| obj_marked[id.0]);
        crate::frames::live::sweep_functions(&mut self.frames, &obj_marked);
        self.attributes.retain(|_, id| obj_marked[id.0]);
        self.attribute_maps.retain(|_, id| obj_marked[id.0]);
        self.dom_collections.retain(|_, id| obj_marked[id.0]);
        self.node_listeners.retain(|(nid, _), listeners| {
            crate::web_apis::is_connected_to_main_doc(&self.doc, *nid)
                || self.realms.is_connected_node(&self.doc, *nid)
                || self.dom_wrappers.get(nid).is_some_and(|id| obj_marked[id.0])
                || listeners
                    .iter()
                    .any(|listener| obj_marked.get(listener.callback.0) == Some(&true))
        });
        self.events.rebuild_listened_nodes(&self.node_listeners);
        self.custom.sweep_realms(&realm_marked);
        self.modules.sweep_realms(&realm_marked);
        let mut dropped_realm_docs = Vec::new();
        self.realms.sweep(
            &realm_marked,
            &mut self.doc,
            &mut self.open_doc_buffers,
            &mut dropped_realm_docs,
        );
        // Release selections (and owned range slots) of discarded realms
        // before the range sweep so their document roots are not pinned.
        for doc_root in dropped_realm_docs {
            crate::selection::discard_document(self, doc_root);
        }
        crate::selection::sweep(self, &obj_marked, &dom_live);
        self.events.sweep(&obj_marked);
        self.trusted.sweep(&obj_marked);
        self.classes.sweep(&obj_marked);
        self.workers.sweep(&obj_marked);
        self.indexed.sweep(&obj_marked);
        self.streams.sweep(&obj_marked);
        self.channels.sweep(&obj_marked);
        self.realtime.sweep(&obj_marked);
        self.media.sweep(&obj_marked);
        self.web_audio.sweep(&obj_marked);
        self.video_codecs.sweep(&obj_marked);
        self.gamepads.sweep(&obj_marked);
        self.media_session.sweep(&obj_marked);
        self.queries.sweep(&obj_marked);
        self.cleanups.clear();
        self.collect_live_dom_nodes(&mut dom_live);
        let freed_dom = self.doc.reclaim_unreachable(&dom_live);
        if !freed_dom.is_empty() {
            self.forget_freed_dom_nodes(&freed_dom);
        }
        let dead_objs = self.heap.live_slots().saturating_sub(marked_objs);
        let defer_buffers = automatic && self.gc_reclaim.prepare(dead_objs);
        // Count live cells per chunk and identify wholly dead pages. Large
        // automatic collections queue those pages for incremental release
        // instead of running millions of destructors inside the GC pause.
        let chunk_count = self.heap.chunk_count();
        let mut chunk_live = vec![0u16; chunk_count];
        let mut dead_chunks = 0usize;
        let mut last_live_slot = 0usize;
        for cid in 0..chunk_count {
            if self.heap.chunk(cid).is_none() {
                continue;
            }
            let base = cid << CHUNK_SHIFT;
            let mut live = 0u16;
            for (offset, &marked) in obj_marked[base..base + CHUNK_SIZE].iter().enumerate() {
                if marked {
                    live += 1;
                    last_live_slot = base + offset;
                }
            }
            chunk_live[cid] = live;
            if live == 0 {
                dead_chunks += 1;
            }
        }
        let new_heap_len = if marked_objs == 0 { 0 } else { last_live_slot + 1 };
        self.heap.begin_sweep();
        const DEFER_CHUNK_MIN: usize = 64;
        let defer_chunks = automatic && dead_chunks > DEFER_CHUNK_MIN;
        let mut live_objs = 0usize;
        let mut swept_slots = 0usize;
        let mut recycled_slots = 0usize;
        let mut retained_free_prop_bytes = 0u64;
        for cid in 0..chunk_count {
            if chunk_live[cid] == 0 {
                if let Some(chunk) = self.heap.take_dead_chunk(cid) {
                    if defer_chunks {
                        self.gc_reclaim.enqueue_chunk(chunk);
                    }
                }
                continue;
            }
            let base = cid << CHUNK_SHIFT;
            let Some(chunk) = self.heap.chunk_mut(cid) else { continue };
            let old_used = chunk.used_count as usize;
            swept_slots += old_used;
            let mut new_used = [0u64; CHUNK_SIZE / 64];
            let mut live_count = 0u16;
            for (wi, &word) in chunk.used.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let off = (wi << 6) + bit;
                    let index = base + off;
                    if obj_marked[index] {
                        new_used[wi] |= 1u64 << bit;
                        live_count += 1;
                        live_objs += 1;
                        if weak::sweep(&mut chunk.slots[off].kind, &obj_marked) {
                            self.cleanups.push_back(ObjId::new(index));
                        }
                    } else {
                        let keep_buf = recycled_slots < RETAINED_FREE_SLOTS;
                        recycled_slots += 1;
                        if chunk.slots[off].alive {
                            if defer_buffers {
                                self.gc_reclaim.detach(&mut chunk.slots[off], keep_buf);
                            }
                            chunk.slots[off].recycle(keep_buf);
                        } else {
                            chunk.slots[off].props.reset_for_pool(keep_buf, 8);
                        }
                        if keep_buf {
                            retained_free_prop_bytes = retained_free_prop_bytes
                                .saturating_add(chunk.slots[off].props.accounted_bytes() as u64);
                        }
                    }
                }
            }
            chunk.used = new_used;
            chunk.used_count = live_count;
            self.heap.note_swept_chunk(cid, old_used, live_count as usize);
        }
        debug_assert_eq!(live_objs, marked_objs, "sweep live count diverged from mark");
        self.heap.trim_trailing_empty();
        if defer_buffers || defer_chunks {
            self.gc_reclaim.release_if_empty();
        }

        self.free_envs.clear();
        let new_env_len = env_marked
            .iter()
            .rposition(|&m| m)
            .map_or(0, |last| last + 1);
        let mut live_envs = 0usize;
        for (i, &marked) in env_marked[..new_env_len].iter().enumerate() {
            if !marked {
                let keep_buf = self.free_envs.len() < RETAINED_ENV_SLOTS;
                let env = &mut self.envs[i];
                env.live = false;
                env.resources = None;
                env.parent = None;
                env.bindings.reset_for_pool(keep_buf, ENV_BUFFER_CAP);
                self.free_envs.push(i);
            } else {
                live_envs += 1;
            }
        }
        self.free_envs.reverse();
        if new_env_len < self.envs.len() {
            self.envs.truncate(new_env_len);
            self.retained_scopes.truncate(new_env_len);
        }
        Self::shrink_arena(&mut self.envs, 4096);
        Self::shrink_arena(&mut self.retained_scopes, 4096);
        Self::shrink_arena(&mut self.free_envs, 4096);

        // v2 descriptor table: everything a live v2 frame marked survives;
        // unreachable strings/symbols/bigints free their slots for reuse.
        self.v2.sweep_heap();

        // Update generational metadata, survivor ages, tenuring, and card table.
        self.gc_gen.finish_major(&obj_marked, new_heap_len);

        obj_marked.truncate(new_heap_len);
        Self::shrink_scratch(&mut obj_marked, new_heap_len, 4096);
        env_marked.truncate(new_env_len);
        Self::shrink_scratch(&mut env_marked, new_env_len, 4096);
        edges.truncate(new_heap_len);
        Self::shrink_scratch(&mut edges, new_heap_len, 4096);
        Self::shrink_scratch(&mut obj_work, new_heap_len / 4, 4096);
        Self::shrink_scratch(&mut env_work, new_env_len / 4, 4096);

        let pause_us = gc_start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        self.retained_free_prop_bytes = retained_free_prop_bytes;
        heap_acc.shrink_seen_strings();
        let scratch_bytes = heap_acc.retained_bytes();
        let last_memory = self.finish_heap_memory_stats(
            self.heap.stats(),
            live_objs,
            live_envs,
            &mut heap_acc,
            retained_free_prop_bytes,
            scratch_bytes,
        );
        self.gc_heap_acc = heap_acc;
        self.invalidate_heap_stats_cache();
        // A collection publishes fresh own-heap numbers; ask workers for
        // their post-GC snapshot too so the next accounting read converges.
        self.workers.request_heap_refresh();
        self.gc_stats = GcStats {
            collections: self.gc_stats.collections + 1,
            last_pause_us: pause_us,
            max_pause_us: self.gc_stats.max_pause_us.max(pause_us),
            last_live_objects: live_objs,
            last_live_envs: live_envs,
            last_swept_slots: swept_slots,
            last_dropped_chunks: if defer_chunks { 0 } else { dead_chunks },
            last_deferred_chunks: if defer_chunks { dead_chunks } else { 0 },
            last_deferred_buffers: self.gc_reclaim.pending_buffers(),
            last_memory,
        };
        self.allocs_since_gc = 0;
        self.gc_last_live = live_objs + live_envs;
        self.gc_last_time = Some(Instant::now());
        self.gc_obj_marked = obj_marked;
        self.gc_env_marked = env_marked;
        self.gc_edges = edges;
        self.gc_obj_work = obj_work;
        self.gc_env_work = env_work;
        if let Some((start, (objects, envs))) = sample {
            ferrum_media::trace(format_args!(
                "event=js_gc js_ms={:.3} duration_us={} before_objects={objects} before_envs={envs} after_objects={live_objs} after_envs={live_envs} heap_capacity={} swept_slots={} dropped_chunks={} deferred_chunks={} heap_pages={} heap_bytes={} prop_bytes={} string_bytes={} array_bytes={} deferred_bytes={}",
                self.now_ms(),
                start.elapsed().as_micros(),
                self.heap.capacity(),
                self.gc_stats.last_swept_slots,
                self.gc_stats.last_dropped_chunks,
                self.gc_stats.last_deferred_chunks,
                last_memory.heap_pages,
                last_memory.total_bytes,
                last_memory.prop_bytes,
                last_memory.string_bytes,
                last_memory.array_bytes,
                last_memory.deferred_bytes
            ));
        }
    }

    /// Collects DOM node references held by runtime tables after the JS heap
    /// sweep. Detached subtrees containing any of these nodes stay alive.
    pub(crate) fn collect_live_dom_nodes(&self, live: &mut std::collections::HashSet<NodeId>) {
        live.extend(self.dom_wrappers.keys().copied());
        live.extend(self.node_listeners.keys().map(|(node, _)| *node));
        live.extend(self.attribute_maps.keys().copied());
        live.extend(self.attributes.keys().map(|(node, _, _)| *node));
        live.extend(self.dom_collections.keys().map(|(node, _)| *node));
        live.extend(self.canvas_contexts.keys().copied());
        live.extend(self.style_sheets.keys().copied());
        live.extend(self.canvas2d_map.keys().copied());
        live.extend(self.webgl_map.keys().copied());
        for state in &self.node_iterators {
            live.insert(state.root);
            live.insert(state.reference_node);
        }
        for state in &self.tree_walkers {
            live.insert(state.root);
            live.insert(state.current_node);
        }
        for state in &self.ranges {
            if state.released {
                continue;
            }
            live.insert(state.start_container);
            live.insert(state.end_container);
        }
        for state in &self.selections {
            if let Some(doc_root) = state.doc_root
                && crate::selection::doc_root_is_live(self, doc_root, live)
            {
                live.insert(doc_root);
            }
        }
        for &doc_root in &self.pending_selectionchange {
            if crate::selection::doc_root_is_live(self, doc_root, live) {
                live.insert(doc_root);
            }
        }
        self.doc.mutations.trace_nodes(|node| {
            live.insert(node);
        });
        self.animations.pinned_nodes(live);
        self.media.pinned_nodes(live);
        self.image_tasks.pinned_nodes(live);
        self.fullscreen.pinned_nodes(live);
        self.trusted.pinned_nodes(live);
        self.frames.pinned_nodes(live);
        self.realms.pinned_nodes(live);
        live.extend(self.events.pointer_capture.capture.values().copied());
        live.extend(self.events.pointer_capture.pending.values().copied());
        live.extend(self.events.pending_scroll.iter().filter_map(|(_, node)| *node));
        live.extend(self.events.pending_select.iter().map(|(_, node)| *node));
        live.extend(self.events.pending_toggle.iter().map(|(_, node, ..)| *node));
        live.extend(self.events.listened_nodes.iter().copied());
        live.extend(self.events.attr_handlers.keys().map(|key| key.node));
        if let Some(node) = self.focused_node {
            live.insert(node);
        }
        if let Some(node) = self.current_script {
            live.insert(node);
        }
        live.extend(self.submitting.iter().copied());
        live.extend(self.form_data_stack.iter().copied());
        live.extend(self.created_scripts.iter().copied());
        live.extend(self.force_async_scripts.iter().copied());
        for (&node, &doc) in &self.script_parser_docs {
            live.insert(node);
            live.insert(doc);
        }
        for (&node, &doc) in &self.script_prep_docs {
            live.insert(node);
            live.insert(doc);
        }
        for (&node, &doc) in &self.doc_current_scripts {
            live.insert(node);
            live.insert(doc);
        }
        live.extend(self.design_mode_docs.keys().copied());
        for (&frame, &doc) in &self.iframe_docs {
            live.insert(frame);
            live.insert(doc);
        }
        live.extend(self.loaded_frame_urls.keys().copied());
        for (&node, &cursor) in &self.write_cursors {
            live.insert(node);
            live.insert(cursor);
        }
        live.extend(self.open_doc_buffers.keys().copied());
        for stream in self.open_doc_buffers.values() {
            live.extend(stream.written.iter().copied());
        }
        live.extend(self.pending_scripts.iter().map(|script| script.node));
        for script in &self.written_scripts {
            match script {
                PendingWrittenScript::External { node, .. }
                | PendingWrittenScript::Inline { node, .. } => live.insert(*node),
            };
        }
        self.modules.pinned_nodes(live);
        // Observer-referenced nodes were already traced during the mark phase:
        // `trace_dom_nodes` visits every marked `LayoutObserver`'s targets,
        // pending entries and intersection root, and `trace_dom_tree` records
        // their detached trees in `dom_live`. Tracing active observers again
        // here would also pin nodes of an observer that the mark phase proved
        // unreachable.
    }

    /// Clears per-node caches and runtime tables for slots freed by the DOM
    /// arena collection.
    fn forget_freed_dom_nodes(&mut self, freed: &[NodeId]) {
        let set: std::collections::HashSet<NodeId> = freed.iter().copied().collect();
        self.dom_wrappers.retain(|node, _| !set.contains(node));
        self.node_listeners.retain(|(node, _), _| !set.contains(node));
        self.events.rebuild_listened_nodes(&self.node_listeners);
        self.attribute_maps.retain(|node, _| !set.contains(node));
        self.attributes.retain(|(node, _, _), _| !set.contains(node));
        self.dom_collections.retain(|(node, _), _| !set.contains(node));
        self.canvas_contexts.retain(|node, _| !set.contains(node));
        self.style_sheets.retain(|node, _| !set.contains(node));
        self.canvas2d_map.retain(|node, _| !set.contains(node));
        self.webgl_map.retain(|node, _| !set.contains(node));
        self.node_bounds.retain(|node, _| !set.contains(node));
        self.dom_queries.clear();
        self.view.forget_nodes(&set);
        self.animations.forget_nodes(&set);
        self.media.forget_nodes(&set);
        self.image_tasks.forget_nodes(&set);
        self.fullscreen.forget_nodes(&set);
        self.trusted.forget_nodes(&set);
        self.frames.forget_nodes(&set);
        self.realms.forget_nodes(&set);
        self.custom.forget_nodes(&set);
        self.events.pointer_capture.capture.retain(|_, node| !set.contains(node));
        self.events.pointer_capture.pending.retain(|_, node| !set.contains(node));
        self.events
            .pending_scroll
            .retain(|(_, node)| node.is_none_or(|node| !set.contains(&node)));
        self.events
            .pending_select
            .retain(|(_, node)| !set.contains(node));
        self.events
            .pending_toggle
            .retain(|(_, node, ..)| !set.contains(node));
        self.pending_selectionchange
            .retain(|doc_root| !set.contains(doc_root));
        self.events.listened_nodes.retain(|node| !set.contains(node));
        self.events
            .attr_handlers
            .retain(|key, _| !set.contains(&key.node));
        if self.focused_node.is_some_and(|node| set.contains(&node)) {
            self.focused_node = None;
        }
        if self.current_script.is_some_and(|node| set.contains(&node)) {
            self.current_script = None;
        }
        self.submitting.retain(|node| !set.contains(node));
        self.form_data_stack.retain(|node| !set.contains(node));
        self.created_scripts.retain(|node| !set.contains(node));
        self.invalidated_scripts.retain(|node| !set.contains(node));
        self.parser_blocking_scripts.retain(|node| !set.contains(node));
        self.force_async_scripts.retain(|node| !set.contains(node));
        self.script_parser_docs
            .retain(|node, doc| !set.contains(node) && !set.contains(doc));
        self.script_prep_docs
            .retain(|node, doc| !set.contains(node) && !set.contains(doc));
        self.doc_current_scripts
            .retain(|node, doc| !set.contains(node) && !set.contains(doc));
        self.design_mode_docs.retain(|node, _| !set.contains(node));
        self.iframe_docs
            .retain(|frame, doc| !set.contains(frame) && !set.contains(doc));
        self.loaded_frame_urls.retain(|node, _| !set.contains(node));
        self.write_cursors
            .retain(|node, cursor| !set.contains(node) && !set.contains(cursor));
        self.open_doc_buffers.retain(|node, _| !set.contains(node));
        self.doc_open_generations.retain(|node, _| !set.contains(node));
        self.pending_scripts.retain(|script| !set.contains(&script.node));
        self.written_scripts.retain(|script| match script {
            PendingWrittenScript::External { node, .. }
            | PendingWrittenScript::Inline { node, .. } => !set.contains(node),
        });
        self.modules.forget_nodes(&set);
    }

    fn shrink_arena<T>(buf: &mut Vec<T>, min_cap: usize) {
        let floor = buf.len().max(min_cap);
        if buf.capacity() > floor.saturating_mul(2) {
            let target = floor.saturating_add(floor / 4);
            buf.shrink_to(target);
        }
    }

    fn shrink_scratch<T>(buf: &mut Vec<T>, live_len: usize, min_cap: usize) {
        let floor = live_len.max(min_cap);
        if buf.capacity() > floor.saturating_mul(2) {
            let target = floor.saturating_add(floor / 4);
            buf.shrink_to(target);
        }
    }

    pub fn maybe_collect_garbage(&mut self) {
        // A full cycle scans the entire heap. Amortize it on script-heavy
        // pages (e.g. YouTube playback) while keeping the threshold small for
        // lightweight documents, and avoid back-to-back GC pause storms.
        if self.call_depth != 0 {
            // See collect_garbage_mode: no provably safe collection point
            // with active JS frames exists (root-set audit, T-006).
            return;
        }
        // Defer routine stop-the-world GC pauses during an active scroll frame
        // so wheel flicks never hitch for 30-50 ms; still collect under heavy
        // allocation pressure (`>= 524_288`) and immediately on the next idle tick.
        if self.scroll_deadline.is_some() && self.allocs_since_gc < 524_288 {
            return;
        }
        let (objects, envs) = self.gc_live_counts();
        let live = objects + envs;
        let threshold = (live / 2).clamp(2048, 524_288);
        if self.allocs_since_gc < threshold {
            return;
        }
        let burst_limit = self.gc_last_live.clamp(65_536, 524_288);
        if let Some(last) = self.gc_last_time
            && last.elapsed().as_millis() < 250
            && self.allocs_since_gc < burst_limit
        {
            return;
        }
        self.collect_garbage_mode(true);
    }

    pub fn set_prop_raw(&mut self, obj: ObjId, key: &str, val: JsVal) {
        self.write_data(obj, key, val, true)
    }

    /// Append a brand-new own data property with a known shape transition

    // An explicitly assigned .prototype on an arrow or a native method
    // is an ordinary property. Only predefined function prototypes have
    // the special non-configurable descriptor.
    fn write_data(&mut self, obj:ObjId, key:&str, val:JsVal, builtin:bool){
        self.gc_gen.record_obj_write(obj, &val);
        if self.heap[obj.0].dom_proto {
            self.dom_version = self.dom_version.wrapping_add(1);
        }
        // Shaped stores resolve both overwrite and append through the layout
        // table; the stored key is verified before any slot is touched.
        let shape = self.heap[obj.0].shape_id();
        if shape != 0 {
            match self.shape_slot(shape, key) {
                Some(idx) => {
                    let o = &mut self.heap[obj.0];
                    if let Some((k, slot)) = o.props.small_at_mut(idx as usize)
                        && &**k == key
                        && !slot.accessor
                    {
                        slot.value = val;
                        return;
                    }
                    // Accessor slot or layout mismatch: put() below handles
                    // them exactly like the original get_mut-then-put flow.
                }
                None => {
                    let o = &self.heap[obj.0];
                    if !o.deferred_prototype && o.deferred_keys == 0 {
                        let next_shape = self.transition_shape(shape, key);
                        self.heap[obj.0].put_unique_data_shaped(key, val, next_shape);
                        return;
                    }
                }
            }
        } else if let Some(slot) = self.heap[obj.0].props.get_mut(key) {
            // Unshaped stores keep the original scan-overwrite: falling
            // through to put() would reset the existing descriptor.
            if !slot.accessor {
                slot.value = val;
                return;
            }
        }
        let o = &mut self.heap[obj.0];
        let mut slot = PropSlot::data(val);
        if key == "prototype" && (builtin || o.deferred_prototype) && matches!(o.kind, ObjectKind::Function(_)) {
            slot.enumerable = false;
            slot.configurable = false;
        }
        o.put(key, slot);
    }

    pub(crate) fn set_hidden(&mut self, obj: ObjId, key: &str, value: JsVal) {
        self.gc_gen.record_obj_write(obj, &value);
        let mut slot = PropSlot::data(value);
        slot.enumerable = false;
        self.heap[obj.0].put(key, slot);
    }

    pub(crate) fn get_hidden(&self, obj: ObjId, key: &str) -> Option<JsVal> {
        self.heap[obj.0].props.get(key).map(|s| s.value.clone())
    }

    pub(crate) fn native_getter(&mut self, proto: ObjId, key: &str, name: &'static str, f: NativeFn) {
        let getter = self.alloc_native_fn(name, f);
        self.heap[getter.0].constructible = false;
        self.heap[proto.0].accessor(key, getter, true, false);
    }

    pub fn set_native_method(&mut self, obj: ObjId, name: &'static str, func: NativeFn) {
        let fn_id = self.alloc_native_fn(name, func);
        self.heap[fn_id.0].constructible = false;
        self.set_hidden(obj, name, JsVal::Object(fn_id));
    }

    pub fn set_global(&mut self, name: &str, val: JsVal) {
        let g = self.global_obj;
        self.gc_gen.record_env_write(self.global_env, &val);
        self.set_prop_raw(g, name, val.clone());
        self.envs[self.global_env.0].bindings.insert(
            JsString::from(name),
            EnvEntry {
                val,
                is_const: false,
                uninitialized:false, lexical:false, deletable:false,
                readonly_silent: false,
            },
        );
    }

    pub(crate) fn intl_legacy_define(&mut self,id:ObjId,key:&str,value:JsVal)->Result<(),JsVal>{
        let desc=descriptor::Descriptor {value:Some(value), writable:Some(false),enumerable:Some(false),configurable:Some(false),..Default::default()};
        if self.checked_define(id,key,&desc)? {Ok(())}else{Err(self.throw_str("TypeError: incompatible legacy Intl receiver"))}
    }
    pub(crate) fn bind_intl(&mut self, obj:ObjId, length:u8, func:NativeFn)->ObjId{
        let id=self.alloc_native_fn("",func);
        self.heap[id.0].constructible=false;
        promise::closure(self,id,obj,Vec::new(),length)
    }
    pub fn set_global_fn(&mut self, name: &'static str, func: NativeFn) {
        let id = self.alloc_native_fn(name, func);
        self.heap[id.0].constructible=false;
        self.set_global(name, JsVal::Object(id));
    }

    pub fn throw_str(&mut self, msg: impl Into<String>) -> JsVal {
        let s = msg.into();
        if ferrum_media::trace_start().is_some() {
            // Keep diagnostic output independent of script-controlled error
            // strings. This counts VM exceptions including those caught by JS.
            let category = match s.split(':').next() {
                Some(name @ ("TypeError" | "RangeError" | "SyntaxError" | "ReferenceError"
                    | "URIError" | "EvalError" | "InvalidStateError" | "QuotaExceededError"
                    | "NotSupportedError" | "AbortError" | "NetworkError")) => name,
                _ => "other",
            };
            ferrum_media::trace(format_args!(
                "event=js_throw js_ms={:.3} kind={category}", self.now_ms()
            ));
        }
        crate::errors::exception(self, &s)
    }

    /// Convert a property key with the object's own coercion methods. In
    /// particular, distinct objects with custom toString must not alias in
    /// lookup tables. Keep cyclic array conversion bounded.
    pub(crate) fn primitive(&mut self, value: &JsVal, hint: &str) -> Result<JsVal, JsVal> {
        let JsVal::Object(oid) = value else { return Ok(value.clone()); };
        if self.converting.contains(oid) { return Ok(JsVal::str("")); }
        if self.converting.len() >= 96 || ferrum_platform::stack_is_low() {
            return Err(self.throw_str("RangeError: nested value conversion"));
        }
        self.converting.push(*oid);
        let result = self.primitive_inner(*oid, hint);
        self.converting.pop();
        result
    }

    fn primitive_inner(&mut self, oid: ObjId, hint: &str) -> Result<JsVal, JsVal> {
        let value = JsVal::Object(oid);
        let string_first = hint == "string";
        let methods = if string_first { ["@@toPrimitive", "toString", "valueOf"] }
            else { ["@@toPrimitive", "valueOf", "toString"] };
        for key in methods {
            let method=match self.get_prop(&value,key)?{
                JsVal::Object(f) if self.is_callable(f)=>f,
                JsVal::Null|JsVal::Undefined=>continue,
                _ if key=="@@toPrimitive"=>return Err(self.throw_str("TypeError: Symbol.toPrimitive must be callable")),
                _=>continue
            };
            let args = [JsVal::str(hint)];
            let v = self.call_function(method, value.clone(), if key == "@@toPrimitive" { &args } else { &[] })?;
            if !matches!(v, JsVal::Object(_)) { return Ok(v); }
            if key == "@@toPrimitive" { break; }
        }
        Err(self.throw_str("TypeError: cannot convert object to primitive"))
    }

    /// Computed keys perform ToPrimitive with the string hint and must
    /// propagate errors. The common string and index cases need no heap
    /// allocation, even on the path through a proxy or accessor.
    fn property_key(&mut self, value: JsVal) -> Result<JsString, JsVal> {
        let key = if matches!(value, JsVal::Object(_)) {
            self.primitive(&value, "string")?
        } else {
            value
        };
        Ok(match key {
            JsVal::Str(s) => symbols::encode_name(s),
            JsVal::Symbol(s) => JsString::from(s.as_ref()),
            JsVal::Number(n) if n == (n as u32) as f64 => JsString::index(n as u32),
            JsVal::Null => JsString::from("null"),
            JsVal::Undefined => JsString::from("undefined"),
            JsVal::Bool(b) => JsString::from(if b { "true" } else { "false" }),
            _ => JsString::from(self.default_string(&key)),
        })
    }

    fn nullish_property_error(&mut self, target: &JsVal, index: &JsVal, write: bool) -> JsVal {
        let kind = if matches!(target, JsVal::Null) { "null" } else { "undefined" };
        let key = match index {
            JsVal::Str(s) => Some(s.to_string()),
            JsVal::Number(n) => Some(format_js_number(*n)),
            JsVal::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
            JsVal::Null => Some("null".to_string()),
            JsVal::Undefined => Some("undefined".to_string()),
            JsVal::BigInt(n) => Some(n.to_string()),
            JsVal::Symbol(s) => Some(symbols::display(s).to_string()),
            JsVal::Object(_) => None,
        };
        let action = if write { "set" } else { "read" };
        let hole = if write { "setting" } else { "reading" };
        let msg = match key {
            Some(k) => format!("TypeError: Cannot {action} properties of {kind} ({hole} '{k}')"),
            None => format!("TypeError: Cannot {action} properties of {kind}"),
        };
        self.throw_str(msg)
    }

    pub(crate) fn reference_key(&mut self, target:&JsVal, index:JsVal, write: bool) -> Result<JsString, JsVal> {
        if target.is_nullish() {
            return Err(self.nullish_property_error(target, &index, write));
        }
        self.property_key(index)
    }

    pub(crate) fn get_computed(&mut self, target:&JsVal, index:JsVal) -> Result<JsVal, JsVal> {
        if let JsVal::Number(n) = index {
            let small=n as u32;
            if small as f64 == n && small != u32::MAX {
                let i=small as usize;
                match target {
                    JsVal::Object(id) => {
                        let o=&self.heap[id.0];
                        match &o.kind {
                            ObjectKind::Array(items) if o.props.is_empty() && i<items.len()
                                && o.array_holes().binary_search(&i).is_err() =>
                                    return Ok(items.get(i).unwrap()),
                            ObjectKind::TypedArray {kind,view} => {
                                return Ok(view.buffer.indexed(*kind,view.byte_offset,view.byte_length,i));
                            }
                            ObjectKind::NodeCollection(c) if o.props.is_empty() => {
                                if let Some(node) = c.node_at(&self.doc, i) {
                                    return Ok(crate::web_apis::wrap_dom_node(self, node));
                                }
                            }
                            _=>{}
                        }
                    }
                    JsVal::Str(s) => if let Some(u)=self.string_index.unit(s,i) {
                        return Ok(JsVal::Str(JsString::unit(u)));
                    },
                    _=>{}
                }
            }
        }
        let key=self.reference_key(target,index,false)?;
        self.get_prop(target,&key)
    }

    pub(crate) fn checked_text(&mut self,val:&JsVal)->Result<JsString,JsVal>{
        strings::as_text(self,val)
    }

    pub fn val_to_string(&mut self, val: &JsVal) -> String {
        if matches!(val, JsVal::Object(_)) {
            match self.primitive(val, "string") {
                Ok(v) => self.default_string(&v),
                Err(_) => "[object Object]".into(),
            }
        } else {
            self.default_string(val)
        }
    }

    fn default_string(&mut self, val: &JsVal) -> String {
        match val {
            JsVal::Undefined => String::from("undefined"),
            JsVal::Null => String::from("null"),
            JsVal::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            JsVal::Number(n) => format_js_number(*n),
            JsVal::BigInt(n) => n.to_string(),
            JsVal::Str(s) => s.to_string(),
            JsVal::Symbol(s) => symbols::display(s).to_string(),
            JsVal::Object(id)
                if id.0 != 0
                    && (*id == self.location || self.realms.realm_for_location(*id).is_some()) =>
            {
                let loc_realm = self
                    .realms
                    .realm_for_location(*id)
                    .unwrap_or(self.realms.current);
                if let Some(doc_url) = self.realms.doc_url_for(loc_realm) {
                    doc_url.to_owned()
                } else {
                    self.base_url.to_string()
                }
            }
            JsVal::Object(id) => match &self.heap[id.0].kind {
                ObjectKind::Date(ms) => crate::date::local_string(*ms),
                ObjectKind::NodeCollection(c) if c.is_all() => "[object HTMLAllCollection]".into(),
                ObjectKind::Geometry(g) => g.text(),
                ObjectKind::Body(body) => format!("[object {}]", body.name()),
                ObjectKind::Blob(blob) => format!("[object {}]", blob.kind()),
                ObjectKind::Pairs(p) => format!("[object {}]", p.kind.name()),
                ObjectKind::Crypto(_) => "[object Crypto]".into(),
                ObjectKind::SubtleCrypto => "[object SubtleCrypto]".into(),
                ObjectKind::CryptoKey { .. } => "[object CryptoKey]".into(),
                ObjectKind::DomNode(nid) if self.doc.as_element(*nid)
                    .is_some_and(|e| matches!(e.tag_name.as_str(), "a" | "area")) => {
                    self.doc.get_attribute(*nid, "href").map(|href|
                        self.node_base_url(*nid).join(&href).map(|u| u.to_string()).unwrap_or(href)
                    ).unwrap_or_default()
                }
                ObjectKind::Array(items) => {
                    let cloned = items.clone();
                    let parts: Vec<String> = cloned
                        .iter()
                        .map(|x| {
                            if x.is_nullish() {
                                String::new()
                            } else {
                                self.val_to_string(&x)
                            }
                        })
                        .collect();
                    parts.join(",")
                }
                ObjectKind::Function(JsFunction::User { ast, .. }) if ast.source.is_some() => {
                    ast.source.as_ref().unwrap().as_str().to_owned()
                }
                ObjectKind::Function(JsFunction::Forward(mode)) => {
                    format!("function {}() {{ [native code] }}",mode.name())
                }
                ObjectKind::Function(JsFunction::Native { name, .. }) => {
                    // Internal symbol keys and accessor labels are not
                    // IdentifierNames. The native-function grammar permits
                    // an anonymous representation in that case.
                    let label = if name.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic() || matches!(c,b'_'|b'$'))
                        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c,b'_'|b'$'|b' ')) {
                        name
                    } else { "" };
                    format!("function {label}() {{ [native code] }}")
                }
                ObjectKind::Function(_) => String::from("function () { [native code] }"),
                ObjectKind::Error(err) if err.dom.is_some() => err.dom.as_ref().unwrap().text(),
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
            JsVal::Symbol(s) => symbols::display(s).to_string(),
            JsVal::Object(id) => match &self.heap[id.0].kind {
                ObjectKind::Array(items) => {
                    let head: Vec<JsVal> = items.iter().take(16).collect();
                    let parts: Vec<String> = head
                        .iter()
                        .map(|v| self.format_console_val(v, depth + 1))
                        .collect();
                    format!("[{}]", parts.join(", "))
                }
                ObjectKind::TypedArray { kind, view } => {
                    let kind = *kind;
                    let view = view.clone();
                    let length = self.view_bytes(&view).unwrap_or(0) / kind.bytes_per_element();
                    let byte_offset = view.byte_offset;
                    let b = view.buffer.borrow();
                    let sample: Vec<String> = (0..length.min(8))
                        .map(|i| kind.element_text(&b, byte_offset, i))
                        .collect();
                    format!("{kind:?}({length}) [{}]", sample.join(", "))
                }
                ObjectKind::DomNode(nid) => {
                    let nid = *nid;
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
                ObjectKind::Error(err) if err.dom.is_some() => err.dom.as_ref().unwrap().text(),
                ObjectKind::Ordinary => {
                    if let Some(msg) = self.heap[id.0].props.get("message").map(|s| s.value.clone())
                        && let Some(nm) = self.heap[id.0].props.get("name").map(|s| s.value.clone())
                    {
                        return format!("{}: {}", self.val_to_string(&nm), self.val_to_string(&msg));
                    }
                    let keys: Vec<(JsString, JsVal)> = self.heap[id.0]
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

    pub fn set_ready_state(&mut self, state: &str) {
        self.perf.compile_client.ready_state(state);
        match state {
            "interactive"=>self.navigation_event("domInteractive"),
            "complete"=>self.navigation_event("domComplete"),
            _=>{}
        }
        let doc = crate::web_apis::wrap_dom_node(self, self.doc.root());
        if let JsVal::Object(id) = doc {
            self.set_prop_raw(id, "readyState", JsVal::str(state));
            if state != "loading" {
                let root = self.doc.root();
                crate::dispatch_dom_event(self, Some(root), crate::DomEventInit {
                    event_type: "readystatechange".into(),
                    ..Default::default()
                });
            }
        }
    }

    /// Fires the cancelable `ErrorEvent` of HTML "report an exception" at the
    /// global object. Returns `true` when a listener canceled it (handled).
    /// While already in error reporting mode the event is not dispatched.
    fn report_window_error(&mut self, message: &str, error: Option<JsVal>) -> bool {
        if self.reporting_error {
            return false;
        }
        let has_onerror = self.heap[self.global_obj.0]
            .props
            .get("onerror")
            .is_some_and(|s| s.accessor || !s.value.is_nullish());
        let has_listener = if self.realms.current == 0 {
            self.win_listeners.get("error").is_some_and(|v| !v.is_empty())
        } else {
            self.events.observes(self.global_obj, "error")
        };
        if !has_listener && !has_onerror {
            return false;
        }
        self.reporting_error = true;
        let saved_budget = self.step_budget;
        self.step_budget = self.task_budget();
        let ev = crate::events::create_as(self, "ErrorEvent", "error", true);
        let filename = self
            .current_script
            .and_then(|nid| self.doc.get_attribute(nid, "src"))
            .and_then(|src| self.document_base_url.join(&src).ok())
            .unwrap_or_else(|| self.base_url.clone())
            .to_string();
        self.set_prop_raw(ev, "message", JsVal::str(message));
        self.set_prop_raw(ev, "filename", JsVal::str(filename));
        self.set_prop_raw(ev, "lineno", JsVal::Number(0.0));
        self.set_prop_raw(ev, "colno", JsVal::Number(0.0));
        self.set_prop_raw(ev, "cancelable", JsVal::Bool(true));
        self.set_prop_raw(ev, "error", error.unwrap_or(JsVal::Null));
        let canceled = crate::events::dispatch_dom(self, None, ev);
        self.step_budget = saved_budget;
        self.reporting_error = false;
        canceled
    }

    /// WHATWG HTML "report an exception" for `self.reportError(e)`: fires a
    /// cancelable `ErrorEvent` at the global and, unless a listener canceled
    /// it, reports the error to the console. In a dedicated worker an
    /// unhandled error is then fired at the owning `Worker` object.
    pub(crate) fn report_exception(&mut self, error: JsVal) {
        if crate::interrupt::requested() {
            return;
        }
        let msg = self.format_console_val(&error, 0);
        let text = format!("Uncaught {msg}");
        if self.report_window_error(&text, Some(error)) {
            return;
        }
        if !crate::workers::propagate_error(self, &text) {
            self.push_console_entry(ConsoleEntry {
                level: LogLevel::Error,
                text,
            });
        }
    }

    fn log_script_compile_error(&mut self, e: &str) {
        let normalized = crate::parser::format_compile_error(e);
        let text = format!("Uncaught {normalized}");
        self.push_console_entry(ConsoleEntry {
            level: LogLevel::Error,
            text: text.clone(),
        });
        let err_val = self.throw_str(normalized.into_owned());
        self.report_window_error(&text, Some(err_val));
    }

    pub(crate) fn current_default_script_url(&self) -> String {
        if let Some(url) = self
            .current_script
            .and_then(|nid| self.doc.get_attribute(nid, "src"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .and_then(|src| self.document_base_url.join(&src).ok())
        {
            return url.to_string();
        }
        if self.workers.dedicated() {
            return self.document_base_url.to_string();
        }
        if self.realms.current != 0
            && let Some(doc_url) = self.realms.current_doc_url().filter(|s| !s.is_empty())
        {
            return doc_url.to_owned();
        }
        self.base_url.to_string()
    }

    #[inline]
    pub(crate) fn set_frame_pos(&mut self, pos: u32) {
        if pos == NO_POS {
            return;
        }
        let calls = &mut self.active_calls;
        if let Some(frame) = calls.last_mut()
            && frame.positioned
        {
            frame.pos = pos;
            return;
        }
        let prior = calls.len().saturating_sub(1);
        if let Some(frame) = calls[..prior].iter_mut().rev().find(|f| f.positioned) {
            frame.pos = pos;
        }
    }

    pub fn eval_script(&mut self, source: &str) -> Result<JsVal, String> {
        self.eval_script_with_url(source, None)
    }

    pub fn eval_script_with_url(
        &mut self,
        source: &str,
        source_url: Option<&str>,
    ) -> Result<JsVal, String> {
        // Pointer-keyed identifier caches must not retain entries for ASTs
        // that are about to be dropped and whose addresses can be reused.
        self.ident_cache.clear();
        let fallback_url;
        let effective_url = match source_url.filter(|s| !s.is_empty()) {
            Some(u) => Some(u),
            None => {
                fallback_url = self.current_default_script_url();
                (!fallback_url.is_empty()).then_some(fallback_url.as_str())
            }
        };
        let (stmts, origin, ast_bytes) =
            match parse_script_with_origin_and_size(source, effective_url, self.ast_budget) {
            Ok(s) => s,
            Err(e) => {
                self.log_script_compile_error(&e);
                return Err(e);
            }
        };
        self.eval_pre_parsed(PreParsedScript {
            stmts,
            origin,
            ast_bytes: ast_bytes.saturating_add(source.len()),
        })
    }

    /// Compile an inline HTML `on*` event handler with WHATWG HTML §8.1.7.1
    /// lexical scope objects (`document`, optional `form`, optional `element`)
    /// layered over `self.global_env` via `with` object environments.
    pub(crate) fn compile_event_handler(
        &mut self,
        code: &str,
        scopes: &[JsVal],
    ) -> Option<JsVal> {
        self.ident_cache.clear();
        let src = format!("(function(event) {{ {code}\n}})");
        let default_url = self.current_default_script_url();
        let (stmts, _) = match parse_script_with_budget(&src, Some(&default_url), self.ast_budget) {
            Ok(s) => s,
            Err(e) => {
                self.log_script_compile_error(&e);
                return None;
            }
        };
        if self.call_depth == 0 {
            self.install_budget(self.task_budget());
        }
        let mut env = self.global_env;
        for scope in scopes {
            match self.with_env(env, scope.clone()) {
                Ok(next) => env = next,
                Err(_) => return None,
            }
        }
        let res = self.exec_stmt_list(&stmts, env, JsVal::Object(self.global_obj));
        match res {
            Ok(StmtFlow::Normal(v) | StmtFlow::Return(v)) => Some(v),
            Ok(_) => None,
            Err(thrown) => {
                let msg = self.format_console_val(&thrown, 0);
                if !crate::interrupt::requested() {
                    let text = format!("Uncaught {msg}");
                    self.push_console_entry(ConsoleEntry {
                        level: LogLevel::Error,
                        text: text.clone(),
                    });
                    self.report_window_error(&text, Some(thrown));
                }
                None
            }
        }
    }

    /// Evaluates a background pre-parsed script with the default script step budget,
    /// logging uncaught runtime errors to `self.console` identically to `eval_script`.
    pub fn eval_pre_parsed(&mut self, script: PreParsedScript) -> Result<JsVal, String> {
        let position = self.current_script
            .and_then(|id| self.doc.script_positions.get(&id).copied())
            .unwrap_or((1, 1));
        self.eval_classic(script, Some(position))
    }

    /// A classic script's visibility follows the fetch result, including
    /// redirect taint. The element's src and crossorigin can change later.
    pub fn eval_external_script(
        &mut self,
        parsed: Result<PreParsedScript, String>,
        muted: bool,
    ) -> Result<JsVal, String> {
        self.ident_cache.clear();
        match parsed {
            Ok(script) => self.eval_classic(script, (!muted).then_some((1, 1))),
            Err(e) => {
                self.log_script_compile_error(&e);
                Err(e)
            }
        }
    }

    fn eval_classic(
        &mut self,
        script: PreParsedScript,
        position: Option<(u32, u32)>,
    ) -> Result<JsVal, String> {
        if script.origin.resolved_url().is_none() {
            let default_url = self.current_default_script_url();
            script.origin.set_default_url(&default_url);
        }
        if let Some((line, column)) = position {
            self.bind_profile_source(&script.origin, line, column);
        }
        // A classic script runs for as long as any task would: a smaller
        // budget only made the abort irreversible earlier, because the
        // exhausted counter failed inside catch blocks as well.
        self.eval_parsed_with_origin(&script.stmts, Some(script.origin), self.task_budget())
            .map_err(|thrown| {
                let msg = self.format_console_val(&thrown, 0);
                if !crate::interrupt::requested() {
                    let text = format!("Uncaught {msg}");
                    self.push_console_entry(ConsoleEntry {
                        level: LogLevel::Error,
                        text: text.clone(),
                    });
                    self.report_window_error(&text, Some(thrown));
                }
                msg
            })
    }

    /// Evaluates the `Result` produced by [`crate::pre_parse_script`], logging either
    /// a pre-parse `SyntaxError` or a runtime error identically to `eval_script`.
    pub fn eval_pre_parsed_result(
        &mut self,
        script: Result<PreParsedScript, String>,
    ) -> Result<JsVal, String> {
        match script {
            Ok(parsed) => self.eval_pre_parsed(parsed),
            Err(e) => {
                self.log_script_compile_error(&e);
                Err(e)
            }
        }
    }

    /// Evaluate an already parsed script. Preserve the actual exception
    /// value so an embedder can distinguish a thrown object from its text.
    /// Nested evaluations share the caller's remaining instruction budget.
    pub fn eval_parsed(&mut self, stmts: &[JsStmt], budget: usize) -> Result<JsVal, JsVal> {
        self.run_parsed(stmts, None, budget.min(self.task_budget()))
    }

    pub(crate) fn eval_parsed_with_origin(
        &mut self,
        stmts: &[JsStmt],
        origin: Option<Arc<ScriptOrigin>>,
        budget: usize,
    ) -> Result<JsVal, JsVal> {
        self.run_parsed(stmts, origin, budget.min(self.task_budget()))
    }

    /// Isolated exhaustive Test262 sweeps. Compiled for the test worker
    /// only. Scripts running inside pages always use eval_parsed.
    #[cfg(feature = "conformance")]
    pub fn eval_conformance_case(&mut self, stmts: &[JsStmt], budget: usize) -> Result<JsVal, JsVal> {
        self.run_parsed(stmts, None, budget.min(250_000_000))
    }

    fn run_parsed(
        &mut self,
        stmts: &[JsStmt],
        origin: Option<Arc<ScriptOrigin>>,
        budget: usize,
    ) -> Result<JsVal, JsVal> {
        if self.call_depth == 0 {
            self.with_perf_stage(
                PerfStage::JsEval,
                Self::current_script_perf_detail,
                |rt| rt.with_canvas_batch(|rt| rt.run_parsed_inner(stmts, origin, budget)),
            )
        } else {
            self.with_canvas_batch(|rt| rt.run_parsed_inner(stmts, origin, budget))
        }
    }

    fn run_parsed_inner(
        &mut self,
        stmts: &[JsStmt],
        origin: Option<Arc<ScriptOrigin>>,
        budget: usize,
    ) -> Result<JsVal, JsVal> {
        self.ident_cache.clear();
        if self.call_depth == 0 {
            self.install_budget(budget);
        }
        self.check_global_declarations(stmts)?;
        let global_env = self.global_env;
        let strict=matches!(stmts.first(),Some(JsStmt::Strict));
        let previous=std::mem::replace(&mut self.envs[global_env.0].strict, strict);
        if !strict {
            self.mark_annex_b_functions(stmts, false, None);
        }
        if let Err(error) = self.hoist_declarations(stmts, global_env) {
            self.envs[global_env.0].strict = previous;
            return Err(error);
        }
        let pushed_top = if let Some(orig) = origin {
            self.active_calls.push(CallFrame {
                fn_obj: None,
                label: None,
                origin: Some(orig),
                pos: 0,
                is_constructor: false,
                positioned: true,
            });
            true
        } else {
            false
        };
        let res = {
            // Top-level script code belongs to the AST tier unless a called
            // function pushes its own tier above it.
            let _tier = quick::coverage::TierGuard::interpreted();
            self.exec_stmt_list(stmts, global_env, JsVal::Object(self.global_obj))
                .map(|flow| match flow {
                    StmtFlow::Normal(v) | StmtFlow::Return(v) => v,
                    _ => JsVal::Undefined,
                })
        };
        if pushed_top {
            self.active_calls.pop();
        }
        self.envs[global_env.0].strict=previous;
        if self.call_depth == 0 {
            let rooted = match &res {
                Ok(JsVal::Object(id)) | Err(JsVal::Object(id)) => {
                    self.gc_temp_roots.push(*id);
                    true
                }
                _ => false,
            };
            if self.script_checkpoint_unbounded() {
                let previous = self.checkpoint_unbounded;
                self.checkpoint_unbounded = true;
                self.drain_microtasks_reclaiming();
                self.checkpoint_unbounded = previous;
            } else {
                self.drain_microtasks_reclaiming();
            }
            if rooted {
                self.gc_temp_roots.pop();
            }
        }
        // The caller may drop this script's AST as soon as we return.
        self.ident_cache.clear();
        res
    }

    /// Ticks due `setTimeout`/`setInterval` timers and `requestAnimationFrame` callbacks.
    /// Returns `true` if any JS callback ran during this tick.
    pub fn tick_timers_and_raf(&mut self) -> bool {
        self.with_canvas_batch(Self::tick_timers_and_raf_inner)
    }

    /// Executes `f` under a bounded scroll-frame deadline (`budget_ms`) so
    /// nested microtask checkpoints and observer drains yield cleanly instead
    /// of overrunning the 16.67 ms 60 FPS budget.
    pub fn with_scroll_budget<R>(&mut self, budget_ms: f64, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.scroll_deadline;
        let next = self.now_ms() + budget_ms;
        self.scroll_deadline = Some(prev.map_or(next, |p| p.min(next)));
        let res = f(self);
        self.scroll_deadline = prev;
        res
    }

    /// Lightweight frame tick for active scroll gestures: keeps coalesced
    /// `scroll` events, CSS/WAAPI animations, budgeted `requestAnimationFrame`
    /// callbacks, budgeted `IntersectionObserver`/`ResizeObserver` notifications,
    /// media queries, playing media/audio, and a strictly bounded `<= 2ms` timer
    /// slice running without executing unbounded hydration or idle work.
    pub fn tick_scroll_frame(&mut self) -> bool {
        self.with_canvas_batch(|rt| rt.tick_scroll_frame_inner(false))
    }

    /// Paint the new scroll position without starting request handlers
    /// or timers. Still report intersections at every presented position.
    pub fn tick_scroll_presentation(&mut self) -> bool {
        self.with_canvas_batch(|rt| rt.tick_scroll_frame_inner(true))
    }

    /// Drains pending microtasks (including linked same-origin peers) without
    /// dispatching macrotasks such as timers or `requestAnimationFrame`.
    pub fn tick_microtasks_only(&mut self) -> bool {
        self.with_canvas_batch(|rt| {
            if crate::interrupt::requested() {
                return false;
            }
            rt.begin_task();
            let ran_any = rt.agent_checkpoint_pending() || rt.has_pending_microtasks();
            if ran_any {
                rt.drain_microtasks_reclaiming();
                if !crate::interrupt::requested() {
                    rt.maybe_collect_garbage();
                }
            }
            ran_any
        })
    }

    fn tick_scroll_frame_inner(&mut self, presentation_only: bool) -> bool {
        if crate::interrupt::requested() {
            return false;
        }
        let now = self.now_ms();
        let frame_cap = now + 4.0;
        let prev_deadline = self.scroll_deadline;
        self.scroll_deadline = Some(prev_deadline.map_or(frame_cap, |p| p.min(frame_cap)));
        let frame_deadline = self.frame_deadline(now);
        let prev_turn_deadline = self.turn_deadline.replace(frame_deadline);
        let ran = self.tick_scroll_frame_body(presentation_only, now, frame_cap, prev_deadline);
        self.scroll_deadline = prev_deadline;
        self.turn_deadline = prev_turn_deadline;
        ran
    }

    fn tick_scroll_frame_body(
        &mut self,
        presentation_only: bool,
        now: f64,
        frame_cap: f64,
        prev_deadline: Option<f64>,
    ) -> bool {
        self.begin_task();
        self.view.begin_tick();
        self.requests.begin_delivery_window();
        let previous_gc = self.gc_last_time;
        let mut ran_any = self.agent_checkpoint_pending()
            || !self.microtasks.is_empty()
            || self.doc.mutations.busy();
        if self.agent_checkpoint_pending() {
            self.drain_microtasks_reclaiming();
        }
        if !self.agent_checkpoint_pending() && !crate::interrupt::requested() {
            macro_rules! dispatch {
                ($source:expr) => {{
                    if crate::interrupt::requested() {
                        self.scroll_deadline = prev_deadline;
                        return ran_any;
                    }
                    ran_any |= $source;
                    if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                        self.scroll_deadline = prev_deadline;
                        return true;
                    }
                }};
            }
            // Sampled intersections belong to the previous frame. The
            // presentation-only path must never run a lazy loader here.
            if !presentation_only {
                dispatch!(crate::observers::deliver_after_frame(self));
            }
            // 1. Coalesced `select`/`scroll` events and active video/audio presentation first.
            dispatch!(self.flush_select_events());
            dispatch!(self.flush_toggle_events());
            dispatch!(self.flush_scroll_events());
            if !crate::interrupt::yield_requested() {
                dispatch!(crate::web_apis::codecs::tick(self));
            }
            if self.has_playing_media() && !crate::interrupt::yield_requested() {
                dispatch!(crate::media::tick(self));
                dispatch!(crate::web_apis::audio::tick(self));
            }
            // 2. Visible CSS/WAAPI animations, budgeted rAF, and budgeted observers.
            //    Give both rAF and IntersectionObserver/ResizeObserver a bounded
            //    guaranteed-progress slice (`0.5..=2.0ms`) so a slow rAF callback can
            //    never indefinitely starve observer-driven lazy loading during scroll.
            if self.page_visible && !crate::interrupt::yield_requested() {
                dispatch!(crate::animations::tick(self, self.now_ms()));
                if !crate::interrupt::yield_requested() {
                    let raf_budget = (frame_cap - self.now_ms()).clamp(0.5, 2.0);
                    dispatch!(self.run_frame_with_budget(now, Some(raf_budget)));
                }
            }
            if !crate::interrupt::yield_requested() {
                let obs_budget = (frame_cap - self.now_ms()).clamp(0.5, 2.0);
                dispatch!(crate::observers::tick_with_budget(self, Some(obs_budget)));
            }
            dispatch!(crate::media_query::tick(self));
            if self.doc.pending_reactions() && !crate::interrupt::yield_requested() {
                if crate::interrupt::requested() {
                    self.scroll_deadline = prev_deadline;
                    return ran_any;
                }
                crate::components::flush(self);
                ran_any = true;
                if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                    self.scroll_deadline = prev_deadline;
                    return true;
                }
            }
            if (!self.fullscreen.active_stack.is_empty() || !self.doc.fullscreen.is_empty())
                && !crate::interrupt::yield_requested()
            {
                dispatch!(crate::fullscreen::tick(self));
            }
            if self.events.has_signals() && !crate::interrupt::yield_requested() {
                dispatch!(crate::events::tick(self, now));
            }
            // 3. Strictly bounded async I/O & host queues (workers, realtime,
            //    IndexedDB, fetch/XHR, modules, FileReader, Storage, WebCrypto,
            //    Atomics.waitAsync, channels, timers) so scroll-driven content
            //    never starves during sustained scrolling while keeping frame
            //    work tightly capped.
            if !presentation_only && self.requests.json.busy() {
                dispatch!(async_json::tick(self));
            }
            if self.workers.busy() && !crate::interrupt::yield_requested() {
                let worker_deadline = (self.now_ms() + 1.5).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::workers::tick_budgeted(self, worker_deadline, 8));
            }
            if self.realtime.busy() && !crate::interrupt::yield_requested() {
                let rt_deadline = (self.now_ms() + 1.5).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::realtime::tick_budgeted(self, rt_deadline, 8));
            }
            if self.indexed.busy() && !crate::interrupt::yield_requested() {
                let idb_deadline = (self.now_ms() + 1.5).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::indexed::tick_budgeted(self, idb_deadline, 8));
            }
            if !self.reads.is_empty() && !crate::interrupt::yield_requested() {
                let fr_deadline = (self.now_ms() + 1.0).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::file_reader::tick_budgeted(self, fr_deadline, 4));
            }
            if self.waiters_ready() && !crate::interrupt::yield_requested() {
                dispatch!(self.tick_waiters());
            }
            if self.crypto_jobs.busy() && !crate::interrupt::yield_requested() {
                let crypto_deadline = (self.now_ms() + 1.0).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::webcrypto::tick_budgeted(self, crypto_deadline, 4));
            }
            if self.web_storage.has_pending_or_remote() && !crate::interrupt::yield_requested() {
                let st_deadline = (self.now_ms() + 1.0).min(frame_cap.max(self.now_ms() + 0.5));
                dispatch!(crate::storage::tick_budgeted(self, st_deadline, 4));
            }
            if self.modules.busy() && !crate::interrupt::yield_requested() {
                let mod_deadline = (self.now_ms() + 1.5).min(frame_cap.max(self.now_ms() + 0.5));
                let prev_inner = self.scroll_deadline;
                self.scroll_deadline = Some(mod_deadline);
                let mod_ran = self.tick_modules();
                self.scroll_deadline = prev_inner;
                ran_any |= mod_ran;
                if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                    self.scroll_deadline = prev_deadline;
                    return true;
                }
            }
            if !presentation_only && self.requests.busy() && !crate::interrupt::yield_requested() {
                let bg_deadline = (self.now_ms() + 1.5).min(frame_cap.max(self.now_ms() + 0.5));
                let prev_inner = self.scroll_deadline;
                self.scroll_deadline = Some(bg_deadline);
                let req_ran = crate::requests::drain(self);
                self.scroll_deadline = prev_inner;
                ran_any |= req_ran;
                if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                    self.scroll_deadline = prev_deadline;
                    return true;
                }
            }
            if !presentation_only && !crate::interrupt::yield_requested() {
                // Repeatedly expensive rAF/observer callbacks must not
                // indefinitely starve a lazy loader's continuation. Keep
                // presentation-only frames free of these callbacks.
                let start = self.now_ms();
                let room = start + 1.0 < frame_cap || self.has_playing_media()
                    || self.channels.busy();
                let deadline = (start + 1.5).min(frame_cap.max(start + 0.5));
                if room {
                    dispatch!(crate::channels::tick(self, deadline));
                }
                if self.timers.is_empty() {
                    self.scheduling.timer_wait_since = None;
                } else if !crate::interrupt::yield_requested() {
                    let since = self.scheduling.timer_wait_since.get_or_insert(start);
                    let starved = start - *since >= 100.;
                    if starved || (room && self.now_ms() < deadline) {
                        self.scheduling.timer_wait_since = None;
                        dispatch!(self.run_timers_bounded(now, deadline, 1, starved));
                    }
                }
            }
        }
        self.scroll_deadline = prev_deadline;
        if ran_any {
            if !self.agent_checkpoint_pending() && !crate::interrupt::requested() {
                self.drain_microtasks_reclaiming();
            }
            if !crate::interrupt::requested() && self.allocs_since_gc >= 524_288 {
                self.maybe_collect_garbage();
            }
        }
        // Deliver queued `selectionchange` tasks only after the tick's
        // microtask checkpoint, so Promise jobs and mutation observers started
        // by the same user action run before the event, and at most once per
        // tick: changes made by a listener queue a task for the next tick.
        if !presentation_only {
            ran_any |= self.deliver_selectionchange();
        }
        if !presentation_only && self.gc_reclaim.busy()
            && previous_gc == self.gc_last_time && self.now_ms() < frame_cap
        {
            self.reclaim_slice(true);
        }
        ran_any
    }

    /// Delivers one queued `selectionchange` task for this tick: drains any
    /// microtasks queued by the preceding work so they run first, delivers at
    /// most one document, then lets its listener's own microtasks settle before
    /// the tick returns. Later ticks handle remaining documents and any changes
    /// the listener made to the same document.
    ///
    /// With no queued document this returns before draining anything, so a
    /// tick that did not schedule `selectionchange` never spends an extra
    /// microtask slice after the tick's regular checkpoint.
    ///
    /// No extra `yield_requested`/deadline check is needed after
    /// `dispatch_task`: at most one document is delivered per tick, so if the
    /// listener's microtasks exhaust the bounded checkpoint, `ran_any` is true
    /// and the next tick delivers the remaining queued documents.
    fn deliver_selectionchange(&mut self) -> bool {
        if crate::interrupt::requested() || crate::interrupt::yield_requested() {
            return false;
        }
        if !self.has_pending_selectionchange() {
            return false;
        }
        if self.agent_checkpoint_pending() || self.has_pending_microtasks() {
            self.drain_microtasks_reclaiming();
            if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                return false;
            }
        }
        if !crate::selection::dispatch_task(self) {
            return false;
        }
        if !self.agent_checkpoint_pending() && !crate::interrupt::requested() {
            self.drain_microtasks_reclaiming();
        }
        true
    }

    fn tick_timers_and_raf_inner(&mut self) -> bool {
        if crate::interrupt::requested() {
            return false;
        }
        self.begin_task();
        self.view.begin_tick();
        self.requests.begin_delivery_window();
        let now = self.now_ms();
        let previous_gc = self.gc_last_time;
        let frame_deadline = self.frame_deadline(now);
        let prev_turn_deadline = self.turn_deadline.replace(frame_deadline);
        // A bounded checkpoint can yield to the host for input or painting,
        // but later tasks must not overtake its remaining Promise jobs across
        // this runtime or any linked same-origin frames in the agent.
        let mut ran_any = self.agent_checkpoint_pending();
        if ran_any {
            self.drain_microtasks_reclaiming();
        }
        if !self.agent_checkpoint_pending() && !crate::interrupt::requested() {
            ran_any |= self.dispatch_ready_tasks(now, frame_deadline);
        }
        if ran_any {
            if !self.agent_checkpoint_pending() && !crate::interrupt::requested() {
                self.drain_microtasks_reclaiming();
            }
            if !crate::interrupt::requested() {
                self.maybe_collect_garbage();
            }
        }
        ran_any |= self.deliver_selectionchange();
        // Drain retired buffers outside the original GC pause; wholly dead
        // arena pages are large and must keep draining even across GC ticks.
        if previous_gc == self.gc_last_time || self.gc_reclaim.has_pending_chunks() {
            self.reclaim_slice(false);
        }
        self.turn_deadline = prev_turn_deadline;
        ran_any
    }

    fn dispatch_ready_tasks(&mut self, now: f64, frame_deadline: f64) -> bool {
        if crate::interrupt::requested() {
            return false;
        }
        let visual_before = self.doc.visual_generation;
        let mut ran_any = !self.microtasks.is_empty() || self.doc.mutations.busy();
        macro_rules! dispatch {
            ($source:expr) => {{
                if crate::interrupt::requested() {
                    return ran_any;
                }
                ran_any |= $source;
                if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                    return true;
                }
                if self.allocs_since_gc >= 65_536 {
                    self.maybe_collect_garbage();
                }
            }};
        }
        // `selectionchange` is delivered once after this tick's microtask
        // checkpoint in `deliver_selectionchange`, never before it.
        dispatch!(crate::observers::deliver_after_frame(self));
        dispatch!(crate::realms::tick(self));
        dispatch!(crate::web_apis::gamepad::tick(self));
        dispatch!(crate::web_apis::drain_completed_frame_loads(self));
        if self.doc.pending_reactions() {
            if crate::interrupt::requested() {
                return ran_any;
            }
            crate::components::flush(self);
            ran_any = true;
            if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                return true;
            }
            if self.allocs_since_gc >= 65_536 {
                self.maybe_collect_garbage();
            }
        }
        dispatch!(crate::fullscreen::tick(self));
        dispatch!(crate::media_query::tick(self));
        dispatch!(crate::events::tick(self, now));
        dispatch!(async_json::tick(self));
        if self.page_visible && self.has_playing_media() && self.requests.busy() {
            // Bound a burst of completed requests just like a scrolling
            // frame. Finish the current callback and its checkpoint before
            // yielding the remaining deliveries to a later turn.
            let slice = (frame_deadline - self.now_ms()).clamp(0.5, 3.);
            dispatch!(self.with_scroll_budget(slice, crate::requests::drain));
        } else {
            dispatch!(crate::requests::drain(self));
        }
        dispatch!(self.tick_modules());

        self.drain_microtasks_reclaiming();
        if self.agent_checkpoint_pending() || crate::interrupt::requested() {
            return true;
        }
        dispatch!(crate::file_reader::tick(self));
        dispatch!(self.tick_waiters());
        dispatch!(crate::workers::tick(self));
        dispatch!(crate::channels::tick(self, frame_deadline));
        if crate::interrupt::yield_requested() {
            return ran_any;
        }
        dispatch!(crate::storage::tick(self));
        dispatch!(crate::indexed::tick(self));
        dispatch!(crate::realtime::tick(self));
        dispatch!(crate::media::tick(self));
        dispatch!(crate::web_apis::audio::tick(self));
        dispatch!(crate::webcrypto::tick(self));
        dispatch!(crate::web_apis::codecs::tick(self));
        if crate::interrupt::yield_requested() {
            return ran_any;
        }
        // A select task queued before a timer is due is delivered first.
        dispatch!(self.flush_select_events());
        dispatch!(self.run_timers(now, frame_deadline));
        if crate::interrupt::yield_requested() {
            return ran_any;
        }
        dispatch!(self.flush_select_events());
        dispatch!(self.flush_toggle_events());
        dispatch!(self.flush_scroll_events());
        if self.page_visible {
            dispatch!(crate::animations::tick(self, self.now_ms()));
            if !crate::interrupt::yield_requested() {
                // A visible frame shares its budget between timers, rAF and
                // rendering even when video is not playing.
                let slice = (frame_deadline - self.now_ms()).clamp(0.5, 4.);
                dispatch!(self.run_frame_with_budget(now, Some(slice)));
            }
        }
        if crate::interrupt::yield_requested() {
            return ran_any;
        }
        dispatch!(crate::observers::tick(self));
        dispatch!(crate::performance::tick(self));
        dispatch!(self.run_cleanups());
        if self.page_visible
            && self.scheduling.yield_for_paint(
                self.doc.visual_generation != visual_before,
                self.now_ms() - now,
            )
        {
            return true;
        }
        if !crate::interrupt::yield_requested() {
            dispatch!(self.run_idle(now, frame_deadline));
        }
        if !crate::interrupt::requested() && !crate::interrupt::yield_requested() {
            ran_any |= timers::pump_ready_tasks(self, now, frame_deadline);
        }
        ran_any
    }

    pub fn lookup_blob_bytes(&self, url: &ferrum_net::Url) -> Option<Vec<u8>> {
        crate::media::lookup_blob(self, &url.to_string()).map(|b| b.bytes().to_vec())
    }

    pub fn has_pending_requests(&self) -> bool {
        self.requests.busy() || self.requests.json.busy() || self.modules.busy() || self.streams.consuming()
    }

    pub fn has_busy_workers(&self) -> bool {
        self.workers.busy()
    }

    pub fn has_live_realtime(&self) -> bool {
        self.realtime.busy()
    }

    pub fn has_pending_async_work(&self) -> bool {
        self.has_pending_requests()
            || self.has_pending_image_events()
            || self.workers.busy()
            || self.realtime.busy()
            || self.indexed.busy()
            || !self.reads.is_empty()
            || self.crypto_jobs.busy()
            || self.waiters_ready()
    }

    /// Earliest pending JS timer or explicitly requested device event poll.
    pub fn next_timer_delay(&self) -> Option<std::time::Duration> {
        let poll = crate::web_apis::gamepad::next_poll(self);
        let min_fire_at = self
            .timers
            .values()
            .map(|t| t.fire_at_ms)
            .chain(poll)
            .min_by(f64::total_cmp)?;
        let rem_ms = min_fire_at - self.now_ms();
        if !rem_ms.is_finite() || rem_ms <= 0.0 {
            Some(std::time::Duration::ZERO)
        } else {
            let secs = (rem_ms / 1000.0).min(86_400.0 * 365.0);
            Some(std::time::Duration::from_secs_f64(secs))
        }
    }

    /// Background work that makes a document unsafe to park in the
    /// back/forward page cache. Timers, rAF callbacks and running animations
    /// are deliberately allowed here: the host freezes them by parking the
    /// runtime and shifting its monotonic clock on restore.
    pub fn bfcache_blocked_by_background_work(&self) -> bool {
        self.web_storage.busy()
            || self.timeline.busy()
            || self.realms.any_timeline_busy()
            || self.events.busy()
            || self.scheduling.busy()
            || self.gc_reclaim.busy()
            || !self.cleanups.is_empty()
            || self.view.observers.pending()
            || self.queries.pending(self)
            || self.realms.busy()
            || self.doc.mutations.busy()
            || self.doc.pending_reactions()
            || !self.frames.pending_child_ops.is_empty()
    }

    fn has_non_timer_active_work(&self) -> bool {
        !self.reads.is_empty()
            || !self.pending_selectionchange.is_empty()
            || self.has_pending_select_events()
            || self.has_pending_toggle_events()
            || self.gc_reclaim.busy()
            || !self.cleanups.is_empty()
            || self.scheduling.busy()
            || self.animations.busy()
            || self.waiters_ready()
            || self.workers.busy()
            || self.channels.busy()
            || !self.written_scripts.is_empty()
            || (self.frames.host_managed
                && (!self.frames.outbox.is_empty()
                    || !self.frames.nav_outbox.is_empty()
                    || !self.frames.focus_outbox.is_empty()
                    || !self.frames.name_updates.is_empty()))
            || self.indexed.busy()
            || self.web_storage.busy()
            || self.realtime.busy()
            || self.media.busy()
            || self.web_audio.busy()
            || self.video_codecs.busy()
            || self.crypto_jobs.busy()
            || !self.raf_queue.is_empty()
            || self.pending_frame_count > 0
            || self.timeline.busy()
            || self.realms.any_timeline_busy()
            || self.view.observers.pending()
            || self.has_pending_image_events()
            || self.queries.pending(self)
            || self.events.busy()
            || self.realms.busy()
            || self.has_pending_requests()
            || self.checkpoint_pending
            || !self.microtasks.is_empty()
            || self.doc.mutations.busy()
            || self.doc.pending_reactions()
            || self.pending_navigation.is_some()
            || self.pending_reload
            || self.pending_form.is_some()
            || self.history.has_pending()
            || !self.frames.pending_child_ops.is_empty()
    }

    /// Returns `true` when the runtime has active work that needs interactive
    /// ticking (pending `fetch()`/`XHR`/module requests, animations, rAF,
    /// media, observers, child realms, microtasks, or timers due within
    /// `imminent_window`).
    pub fn has_fast_active_work(&self, imminent_window: std::time::Duration) -> bool {
        self.has_non_timer_active_work()
            || self.next_timer_delay().is_some_and(|d| d <= imminent_window)
    }

    /// Sets the initial host-controlled `prefers-reduced-motion` preference
    /// before document scripts execute and disables direct OS polling.
    pub fn initialize_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
        self.reduced_motion_managed = true;
    }

    /// Updates the host-controlled `prefers-reduced-motion` preference (from
    /// browser settings / `View` IPC) and disables direct OS polling. Returns
    /// `true` if the effective preference changed.
    pub fn set_reduced_motion(&mut self, reduced: bool) -> bool {
        self.reduced_motion_managed = true;
        if self.reduced_motion == reduced {
            return false;
        }
        self.reduced_motion = reduced;
        self.view.invalidate();
        self.dom_mutated = true;
        true
    }

    pub fn has_active_animations(&self) -> bool {
        self.has_non_timer_active_work() || !self.timers.is_empty()
    }

    fn flush_mutations(&mut self) {
        if self.doc.mutations.schedule() { self.microtasks.push_back(Job::Mutations); }
    }

    /// Schedules a `selectionchange` task for `doc_root` (Selection API:
    /// one queued task per document, coalescing later changes in the same
    /// task). Tasks are delivered by the host task loop, not as microtasks.
    pub(crate) fn queue_selectionchange(&mut self, doc_root: NodeId) {
        if !self.pending_selectionchange.contains(&doc_root) {
            self.pending_selectionchange.push(doc_root);
        }
    }

    fn enqueue_microtask(&mut self, task: Microtask) {
        self.flush_mutations();
        self.microtasks.push_back(Job::Promise(task));
    }

    pub(crate) fn enqueue_callback_microtask(&mut self, callback: ObjId) {
        self.flush_mutations();
        self.microtasks.push_back(Job::Callback(callback));
    }

    /// Queues a task-like microtask that invokes `callback` with one value
    /// (used by `DataTransferItem.getAsString` and similar Web IDL callbacks).
    pub(crate) fn enqueue_callback_value(&mut self, callback: ObjId, value: JsVal) {
        self.flush_mutations();
        self.microtasks.push_back(Job::CallbackValue(callback, value));
    }

    /// Top-level native tasks get independent limits. DOM events dispatched
    /// from script, including during a checkpoint, share the caller's limit.
    pub(crate) fn task_budget(&self) -> usize {
        if self.workers.dedicated() {
            WORKER_TASK_STEP_BUDGET
        } else {
            TASK_STEP_BUDGET
        }
    }

    /// Install a fresh top-level budget and re-arm the one-time catch grace.
    pub(crate) fn install_budget(&mut self, budget: usize) {
        self.step_budget = budget;
        self.granted_catch_grace = false;
    }

    /// A budget-exhaustion `RangeError` must still let cleanup run: the
    /// first catch or finally entered afterwards receives one bounded
    /// fresh budget. Interrupted scripts never get a grant, and the grant
    /// is never renewed, so endless `try { infinite() } catch {}` loops
    /// still terminate when the grace runs out.
    pub(crate) fn grant_catch_grace(&mut self) {
        if !self.granted_catch_grace
            && self.step_budget == 0
            && !crate::interrupt::requested()
        {
            self.granted_catch_grace = true;
            self.step_budget = CATCH_GRACE_STEP_BUDGET;
        }
    }

    pub(crate) fn begin_task(&mut self) {
        if self.call_depth == 0 && !self.draining {
            self.install_budget(self.task_budget());
        }
    }

    pub fn drain_microtasks(&mut self) {
        let limit = self.task_budget();
        self.checkpoint_inner(limit, false);
    }

    /// Are microtask jobs, mutation records or child-frame microtasks still
    /// pending? Embedder drains that must settle a script to idle use this
    /// between bounded `drain_microtasks` checkpoints.
    pub fn has_pending_jobs(&self) -> bool {
        !self.microtasks.is_empty()
            || self.doc.mutations.busy()
            || crate::frames::live::any_child_microtasks_pending(self)
    }

    /// `true` while a `selectionchange` task is queued for any document.
    pub fn has_pending_selectionchange(&self) -> bool {
        !self.pending_selectionchange.is_empty()
    }

    /// Drains pending microtasks at a verified top-level boundary where no
    /// caller holds unrooted `ObjId`s on the Rust stack, allowing bounded
    /// mark-and-sweep GC between microtask jobs when allocations surge.
    pub(crate) fn drain_microtasks_reclaiming(&mut self) {
        let limit = self.task_budget();
        self.checkpoint_inner(limit, true);
    }

    #[cfg(test)]
    fn checkpoint(&mut self, limit: usize) {
        self.checkpoint_inner(limit, false);
    }

    pub fn has_pending_microtasks(&self) -> bool {
        self.checkpoint_pending || !self.microtasks.is_empty() || self.doc.mutations.busy()
    }

    #[inline]
    pub(crate) fn is_checkpoint_idle(&self) -> bool {
        self.call_depth == 0 && !self.draining
    }

    #[inline]
    pub(crate) fn mark_pending_microtasks(&mut self) {
        if !self.microtasks.is_empty() || self.doc.mutations.busy() {
            self.checkpoint_pending = true;
        }
    }

    pub(crate) fn agent_checkpoint_pending(&self) -> bool {
        self.checkpoint_pending
            || crate::frames::live::any_child_microtasks_pending(self)
            || crate::frames::parent_microtasks_pending(self)
    }

    pub fn has_pending_microtask_checkpoint(&self) -> bool {
        self.agent_checkpoint_pending()
    }

    /// Pending microtask work this runtime can still drain itself: its own
    /// queue, mutations and linked same-origin children. Parent frames are
    /// excluded — their reactions wait for the host checkpoint (see
    /// `frames::call_parent`) and must neither block nor be drained here.
    pub fn has_drainable_microtask_checkpoint(&self) -> bool {
        self.checkpoint_pending
            || !self.microtasks.is_empty()
            || self.doc.mutations.busy()
            || crate::frames::live::any_child_microtasks_pending(self)
    }

    /// Top-level script evaluation historically drained its microtask
    /// checkpoint without a wall-time slice whenever the visible page had no
    /// rendering demand (loading, rAF, animations, media, scroll suppression).
    /// Preserve that for embedder/script completion while frame ticks, timer
    /// turns and idle callbacks still slice at the frame deadline.
    fn script_checkpoint_unbounded(&self) -> bool {
        !self.page_visible
            || !(self.page_loading
                || !self.raf_queue.is_empty()
                || self.animations.busy()
                || self.suppress_idle
                || self.has_playing_media())
    }

    fn checkpoint_inner(&mut self, limit: usize, allow_gc: bool) {
        let mut remaining = limit;
        let mut jobs_left = 4096usize;
        let mut ran_any = false;
        let has_work = !self.microtasks.is_empty()
            || self.doc.mutations.busy()
            || crate::frames::live::any_child_microtasks_pending(self);
        // Host frame turns set `turn_deadline`, so every checkpoint in the
        // turn shares the remaining frame budget with timers, rAF, observers
        // and idle work. Synchronous top-level script evaluation keeps its
        // unbounded checkpoint when the page has no rendering demand.
        let mut time_budget_ms = if self.checkpoint_unbounded {
            f64::INFINITY
        } else if has_work {
            self.frame_budget_ms()
        } else {
            f64::INFINITY
        };
        self.checkpoint_budgeted(
            limit,
            &mut remaining,
            &mut jobs_left,
            &mut time_budget_ms,
            &mut ran_any,
            allow_gc,
        );
    }

    pub(crate) fn checkpoint_budgeted(
        &mut self,
        limit: usize,
        remaining: &mut usize,
        jobs_left: &mut usize,
        time_budget_ms: &mut f64,
        ran_any: &mut bool,
        allow_gc: bool,
    ) {
        // A new job must not inherit an exhausted counter. Bound the total
        // work between checkpoints too, without popping an unstarted job.
        if self.call_depth != 0 || self.draining {
            return;
        }
        let has_work = !self.microtasks.is_empty()
            || self.doc.mutations.busy()
            || crate::frames::live::any_child_microtasks_pending(self);
        if has_work {
            self.with_perf_stage(
                PerfStage::JsMicrotasksObs,
                |_| String::from("Microtasks / MutationObserver"),
                |rt| {
                    rt.checkpoint_budgeted_inner(
                        limit,
                        remaining,
                        jobs_left,
                        time_budget_ms,
                        ran_any,
                        allow_gc,
                    );
                },
            );
        } else {
            self.checkpoint_budgeted_inner(
                limit,
                remaining,
                jobs_left,
                time_budget_ms,
                ran_any,
                allow_gc,
            );
        }
    }

    fn checkpoint_budgeted_inner(
        &mut self,
        limit: usize,
        remaining: &mut usize,
        jobs_left: &mut usize,
        time_budget_ms: &mut f64,
        ran_any: &mut bool,
        allow_gc: bool,
    ) {
        self.draining = true;
        let outer = self.step_budget;
        if !self.checkpoint_unbounded
            && (!self.microtasks.is_empty() || self.doc.mutations.busy())
        {
            *time_budget_ms = time_budget_ms.min(self.frame_budget_ms());
        }
        let start_now = self.now_ms();
        let mut last_now = start_now;
        while *jobs_left > 0 {
            self.flush_mutations();
            if *remaining == 0
                || crate::interrupt::requested()
                || (*ran_any && *time_budget_ms <= 0.0)
                || (*ran_any
                    && crate::interrupt::yield_requested()
                    && self.now_ms() >= start_now + 4.0)
            {
                break;
            }
            // Install the counter without re-arming the catch grace: an
            // idle drain (empty queue) must not clear a grant made inside
            // a callback. Real jobs re-arm it below.
            self.step_budget = limit;
            match self.microtasks.pop_front() {
                Some(Job::Promise(task)) => {
                    *jobs_left -= 1;
                    *ran_any = true;
                    // Only a real job re-arms the catch grace: an idle
                    // drain must not clear a grant made inside a callback.
                    self.granted_catch_grace = false;
                    self.run_reaction(task);
                }
                Some(Job::Thenable {
                    promise,
                    then,
                    receiver,
                }) => {
                    *jobs_left -= 1;
                    *ran_any = true;
                    self.granted_catch_grace = false;
                    self.run_executor(promise, then, JsVal::Object(receiver));
                }
                Some(Job::Callback(callback)) => {
                    *jobs_left -= 1;
                    *ran_any = true;
                    self.granted_catch_grace = false;
                    if let Err(e) = self.call_function(callback, JsVal::Undefined, &[]) {
                        self.report_job_exception(e);
                    }
                }
                Some(Job::CallbackValue(callback, value)) => {
                    *jobs_left -= 1;
                    *ran_any = true;
                    self.granted_catch_grace = false;
                    if let Err(e) = self.call_function(callback, JsVal::Undefined, &[value]) {
                        self.report_job_exception(e);
                    }
                }
                Some(Job::Mutations) => {
                    *jobs_left -= 1;
                    *ran_any = true;
                    self.granted_catch_grace = false;
                    let slot_snapshot = self.doc.has_shadow_trees().then(|| {
                        crate::components::shadow::snapshot_assignments(self)
                    });
                    crate::mutations::notify(self);
                    // Chrome 159 (probe 11): slotchange for slots signaled
                    // before observer callbacks is delivered right after the
                    // MutationObserver callbacks and before promises those
                    // callbacks queued. Changes made inside a callback wait
                    // for the next notification instead.
                    if let Some(snapshot) = slot_snapshot
                        && crate::components::shadow::notify_snapshot(self, snapshot)
                    {
                        *jobs_left = jobs_left.saturating_sub(1);
                    }
                }
                None => {
                    // A slotchange listener can enqueue promises or cause
                    // more distribution changes. Never recurse into a second
                    // checkpoint while dispatching the current one. The
                    // listeners dispatch synchronously, so their catch
                    // grace is re-armed before the call, like every other
                    // dispatched job; without shadow trees nothing runs
                    // here and an outstanding grant stays.
                    if self.doc.has_shadow_trees() {
                        self.granted_catch_grace = false;
                    }
                    if self.doc.has_shadow_trees() && crate::components::shadow::notify(self) {
                        *jobs_left -= 1;
                        *ran_any = true;
                    } else if crate::frames::live::drain_child_microtasks(
                        self,
                        limit,
                        remaining,
                        jobs_left,
                        time_budget_ms,
                        ran_any,
                    ) {
                        last_now = self.now_ms();
                        continue;
                    } else {
                        break;
                    }
                }
            }
            let now = self.now_ms();
            if time_budget_ms.is_finite() {
                *time_budget_ms -= (now - last_now).max(0.0);
            }
            last_now = now;
            *remaining = remaining.saturating_sub(limit.saturating_sub(self.step_budget));
            if allow_gc && self.call_depth == 0 && self.allocs_since_gc >= 16_384 {
                self.maybe_collect_garbage();
            }
        }
        self.step_budget = outer;
        self.draining = false;
        // The last job in a slice may have scheduled a mutation observer.
        self.flush_mutations();
        self.checkpoint_pending = !self.microtasks.is_empty();
        if !self.checkpoint_pending {
            self.indexed.deactivate();
            self.kept_objects.clear();
            Self::shrink_arena(&mut self.kept_objects, 64);
        }
    }

    pub fn create_promise(&mut self, state: PromiseState) -> ObjId {
        self.alloc_obj(
            Some(self.promise_proto),
            ObjectKind::Promise(Box::new(PromiseData {
                state,
                reactions: Vec::new(),
            })),
        )
    }

    pub(crate) fn attach_reaction(&mut self, pid: ObjId, on_ful: Option<ObjId>, on_rej: Option<ObjId>, target: ReactionTarget) {
        if let ObjectKind::Promise(promise) = &mut self.heap[pid.0].kind {
            match promise.state.clone() {
                PromiseState::Pending => {
                    promise.reactions.push(PromiseReaction {
                        on_fulfilled: on_ful,
                        on_rejected: on_rej,
                        target,
                    });
                }
                PromiseState::Fulfilled(v) => {
                    self.enqueue_microtask(Microtask {
                        handler: on_ful,
                        arg: v,
                        is_reject: false,
                        target,
                    });
                }
                PromiseState::Rejected(e) => {
                    self.enqueue_microtask(Microtask {
                        handler: on_rej,
                        arg: e,
                        is_reject: true,
                        target,
                    });
                }
            }
        }
    }

    pub fn settle_promise(&mut self, promise_id: ObjId, val: JsVal, reject: bool) {
        if !matches!(&self.heap[promise_id.0].kind, ObjectKind::Promise(p) if matches!(p.state, PromiseState::Pending)) {
            return;
        }
        if !reject && let JsVal::Object(inner) = val {
            if inner == promise_id {
                let err = self.throw_str("TypeError: a promise cannot resolve to itself");
                self.settle_promise(promise_id, err, true);
                return;
            }
            if self.assimilate_thenable(promise_id, inner) { return; }
        }

        let reactions = if let ObjectKind::Promise(promise) =
            &mut self.heap[promise_id.0].kind
        {
            if !matches!(promise.state, PromiseState::Pending) {
                return;
            }
            promise.state = if reject {
                PromiseState::Rejected(val.clone())
            } else {
                PromiseState::Fulfilled(val.clone())
            };
            std::mem::take(&mut promise.reactions)
        } else {
            return;
        };

        for r in reactions {
            let handler = if reject { r.on_rejected } else { r.on_fulfilled };
            self.enqueue_microtask(Microtask {
                handler,
                arg: val.clone(),
                is_reject: reject,
                target: r.target,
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
        if target == self.global_env && kind == VarKind::Var {
            let permanent = env == self.global_env && !self.heap[self.global_obj.0].props.contains_key(name);
            self.set_prop_raw(self.global_obj, name, val.clone());
            if permanent && let Some(slot) = self.heap[self.global_obj.0].props.get_mut(name) {
                slot.configurable=false;
            }
        }
        let is_const = kind == VarKind::Const || kind.resource();
        let lexical = kind != VarKind::Var;
        let bindings = &mut self.envs[target.0].bindings;
        if let Some(entry) = bindings.get_mut(name) {
            entry.val = val;
            entry.is_const = is_const;
            entry.uninitialized = false;
            entry.lexical = lexical;
            entry.readonly_silent = false;
        } else {
            bindings.insert(
                JsString::from(name),
                EnvEntry {
                    val,
                    is_const,
                    uninitialized: false,
                    lexical,
                    deletable: false,
                    readonly_silent: false,
                },
            );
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
                    if vk.resource() {
                        let id = disposal::scope(self,env);
                        disposal::add(self,id,val.clone(),vk==VarKind::AwaitUsing)?;
                    }
                    self.define_var(env, name, val, vk);
                } else {
                    self.assign_ident(env, name, val)?;
                }
            }
            BindingPattern::Target(_) => {
                let target = self.destination(env,pat,kind,this_val)?;
                self.put_destination(env,target,val,kind,this_val)?;
            }
            BindingPattern::Array(elems, rest) => {
                self.bind_array(env,elems,rest.as_deref(),&val,kind,this_val)?;
            }
            BindingPattern::Object(fields, rest) => {
                if val.is_nullish(){
                    return Err(self.throw_str("TypeError: cannot destructure null or undefined"));
                }
                let mut used_keys: Vec<String> = Vec::with_capacity(fields.len());
                for (key, sub_pat, def_opt) in fields {
                    let k_str = match key {
                        PropKey::Static(s) => symbols::escape(s).into_owned(),
                        PropKey::Computed(ke) => {
                            let kv = self.eval_expr(ke, env, this_val)?;
                            self.property_key(kv)?.as_ref().to_owned()
                        }
                    };
                    if rest.is_some() {used_keys.push(k_str.clone());}
                    let target=self.destination(env,sub_pat,kind,this_val)?;
                    let mut fv = self.get_prop(&val, &k_str)?;
                    if matches!(fv, JsVal::Undefined)
                        && let Some(def_e) = def_opt
                    {
                        fv = self.binding_init(def_e,sub_pat,env,this_val)?;
                    }
                    self.put_destination(env, target, fv, kind, this_val)?;
                }
                if let Some(rest_name) = rest {
                    let target=self.destination(env,rest_name,kind,this_val)?;
                    let rest_obj = self.alloc_plain_obj();
                    self.copy_data_properties(rest_obj, &val, Some(&|key| {
                        used_keys.iter().any(|used| used == key)
                    }))?;
                    self.put_destination(env, target, JsVal::Object(rest_obj), kind, this_val)?;
                }
            }
        }
        Ok(())
    }

    fn global_cache_entry(&self, name: &str) -> IdentCacheEntry {
        let env_idx = self.envs[self.global_env.0]
            .bindings
            .small_index(name)
            .filter(|i| *i < NO_CACHE_INDEX as usize)
            .map_or(NO_CACHE_INDEX, |i| i as u16);
        let prop_idx = self.heap[self.global_obj.0]
            .props
            .small_index(name)
            .filter(|i| *i < NO_CACHE_INDEX as usize)
            .map_or(NO_CACHE_INDEX, |i| i as u16);
        IdentCacheEntry::Global(JsString::from(name), env_idx, prop_idx)
    }

    pub(crate) fn lookup_ident(&mut self, env: EnvId, name: &str) -> Result<JsVal, JsVal> {
        self.lookup_receiver_impl(env,name,&mut None,false,None)
    }

    /// Whether a global-object property may be cached in `GlobalIc`/`Prop`.
    /// Synthetic realm properties and named frame lookups must keep their
    /// normal path; child realms use those.
    #[inline]
    fn global_prop_cacheable(&self, name: &str) -> bool {
        matches!(self.heap[self.global_obj.0].kind, ObjectKind::Ordinary)
            && !self.realms.has_children()
            && name != classes::NEW_TARGET
            && !matches!(
                name,
                "location"
                    | "undefined"
                    | "import"
                    | "innerWidth"
                    | "innerHeight"
                    | "outerWidth"
                    | "outerHeight"
                    | "screenX"
                    | "screenLeft"
                    | "screenY"
                    | "screenTop"
                    | "scrollX"
                    | "pageXOffset"
                    | "scrollY"
                    | "pageYOffset"
            )
            && !(!name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
    }

    #[inline]
    pub(crate) fn global_ic_get(&self, ic: &GlobalIc, name: &str) -> Option<JsVal> {
        let packed = ic.load();
        if packed == 0
            || (packed >> 48) as u16 != self.runtime_id
            || ((packed >> 32) & 0xFFFF) as u16 != self.realms.current
            || self.realms.has_children()
            || !matches!(self.heap[self.global_obj.0].kind, ObjectKind::Ordinary)
        {
            return None;
        }
        let slot = ((packed & 0xFFFF) as usize).checked_sub(1)?;
        let (key, entry) = self.heap[self.global_obj.0].props.small_at(slot)?;
        if &**key == name && !entry.accessor {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn global_ic_store(&mut self, ic: &GlobalIc, name: &str) {
        if !self.global_prop_cacheable(name) {
            return;
        }
        let props = &self.heap[self.global_obj.0].props;
        let Some(idx) = props.small_index(name) else { return };
        if idx >= u16::MAX as usize {
            return;
        }
        let Some((key, entry)) = props.small_at(idx) else { return };
        if &**key == name && !entry.accessor {
            ic.store(self.runtime_id, self.realms.current, idx as u16);
        }
    }

    /// Global fallback after every lexical scope on the chain has been checked
    /// and missed (no `with`, module alias or TDZ hit).
    pub(crate) fn lookup_ident_missed_env(
        &mut self,
        name: &str,
        typeof_probe: bool,
    ) -> Result<JsVal, JsVal> {
        if name == "undefined" || name == classes::NEW_TARGET {
            return Ok(JsVal::Undefined);
        }
        if name == "import" {
            return Ok(self.classic_import());
        }
        let g = JsVal::Object(self.global_obj);
        if self.has_prop_on_chain(self.global_obj, name) {
            return self.get_prop(&g, name);
        }
        if let Some(nid) = self.dom_queries.document_id(&self.doc, name) {
            return Ok(crate::web_apis::wrap_dom_node(self, nid));
        }
        if typeof_probe {
            return Ok(JsVal::Undefined);
        }
        Err(self.throw_str(format!("ReferenceError: {name} is not defined")))
    }

    #[inline]
    fn prop_cache_env_ok(&self, env: EnvId, hops: u8, name: &str) -> bool {
        let mut cur = Some(env);
        for _ in 0..hops {
            let Some(id) = cur else { return false };
            let scope = &self.envs[id.0];
            if scope.with_object
                || scope.with_active
                || scope.bindings.contains_key(name)
                || self.modules.alias(id, name)
            {
                return false;
            }
            cur = scope.parent;
        }
        true
    }

    /// Cache the own data property of the global object for an AST site.
    #[inline]
    fn ident_cache_global_prop(&mut self, key: usize, name: &str, hops: u8) {
        if !self.global_prop_cacheable(name) {
            return;
        }
        let props = &self.heap[self.global_obj.0].props;
        let Some(idx) = props.small_index(name) else { return };
        if idx >= u16::MAX as usize {
            return;
        }
        let Some((slot_key, slot)) = props.small_at(idx) else { return };
        if &**slot_key == name && !slot.accessor {
            self.ident_cache
                .insert(key, IdentCacheEntry::Prop(JsString::from(name), idx as u16, hops));
        }
    }
    #[inline]
    fn lookup_ident_cached(&mut self, key: usize, env: EnvId, name: &IdentExpr) -> Result<JsVal, JsVal> {
        let scope = &self.envs[env.0];
        let local = name.slot.load(Ordering::Relaxed);
        if local != u32::MAX && !scope.with_active
            && let Some((k, entry)) = scope.bindings.small_at(local as usize)
            && &**k == name.as_str() && !entry.uninitialized
        {
            return Ok(entry.val.clone());
        }
        self.lookup_ident_shared(key, env, name)
    }

    fn lookup_ident_shared(&mut self, key: usize, env: EnvId, site: &IdentExpr) -> Result<JsVal, JsVal> {
        let name = site.as_str();
        if !self.envs[env.0].with_active
            && let Some(entry) = self.ident_cache.get(key)
        {
            match entry {
                IdentCacheEntry::Global(cached_name, env_idx, _) => {
                    if &**cached_name == name {
                        let bindings = &self.envs[self.global_env.0].bindings;
                        if *env_idx != NO_CACHE_INDEX
                            && let Some((key, entry)) = bindings.small_at(*env_idx as usize)
                            && &**key == name
                            && !entry.uninitialized
                        {
                            return Ok(entry.val.clone());
                        }
                        if let Some(entry) = bindings.get(name)
                            && !entry.uninitialized
                        {
                            return Ok(entry.val.clone());
                        }
                    }
                }
                IdentCacheEntry::Local(hops, idx) => {
                    let (hops, idx) = (*hops, *idx);
                    let mut eid = env;
                    let mut ok = true;
                    for _ in 0..hops {
                        let e = &self.envs[eid.0];
                        if e.with_object { ok = false; break; }
                        match e.parent { Some(p) => eid = p, None => { ok = false; break; } }
                    }
                    if ok && !self.envs[eid.0].with_object {
                        if let Some((k, entry)) = self.envs[eid.0].bindings.small_at(idx as usize)
                            && &**k == name && !entry.uninitialized
                        {
                            return Ok(entry.val.clone());
                        }
                    }
                }
                IdentCacheEntry::Prop(cached_name, slot, hops) => {
                    if &**cached_name == name
                        && !self.realms.has_children()
                        && self.prop_cache_env_ok(env, *hops, name)
                        && let Some((k, entry)) =
                            self.heap[self.global_obj.0].props.small_at(*slot as usize)
                        && &**k == name
                        && !entry.accessor
                    {
                        return Ok(entry.value.clone());
                    }
                }
            }
        }
        let result = self.lookup_receiver_impl(env, name, &mut None, false, Some(key));
        if let Some(IdentCacheEntry::Local(0, idx)) = self.ident_cache.get(key) {
            site.slot.store(*idx as u32, Ordering::Relaxed);
        }
        result
    }

    fn lookup_receiver(&mut self,env:EnvId,name:&str,receiver:&mut Option<ObjId>,typeof_probe:bool)->Result<JsVal,JsVal>{
        self.lookup_receiver_impl(env,name,receiver,typeof_probe,None)
    }
    fn lookup_receiver_impl(&mut self,env:EnvId,name:&str,receiver:&mut Option<ObjId>,typeof_probe:bool,cache_key:Option<usize>)->Result<JsVal,JsVal>{
        let mut cur = Some(env);
        let mut hops: u16 = 0;
        let mut saw_with = false;
        while let Some(eid) = cur {
            if self.envs[eid.0].with_object {
                saw_with = true;
                if let Some(id)=self.with_binding(eid,name)?{
                    *receiver=Some(id);
                    if !self.has_property(id,name)? {
                        if self.envs[env.0].strict{return Err(self.throw_str("ReferenceError: missing with binding"))}
                        return Ok(JsVal::Undefined)
                    }
                    return self.get_prop(&JsVal::Object(id),name);
                }
            }
            if let Some((idx,entry)) = self.envs[eid.0].bindings.get_with_index(name) {
                if entry.uninitialized{return Err(self.throw_str("ReferenceError: binding is not initialized"));}
                let val = entry.val.clone();
                if let Some(key)=cache_key && !saw_with {
                    if eid == self.global_env {
                        let entry = self.global_cache_entry(name);
                        self.ident_cache.insert(key, entry);
                    } else if let Some(idx)=idx
                        && hops <= u8::MAX as u16 && idx <= u16::MAX as usize
                    {
                        self.ident_cache.insert(key, IdentCacheEntry::Local(hops as u8, idx as u16));
                    }
                }
                return Ok(val);
            }
            if self.modules.alias(eid, name) && let Some(v) = self.import_value(eid, name) {
                return v;
            }
            cur = self.envs[eid.0].parent;
            hops = hops.saturating_add(1);
        }
        if name == "undefined" || name==classes::NEW_TARGET {return Ok(JsVal::Undefined);}
        if name == "import" { return Ok(self.classic_import()); }
        // Fallback to global object properties (`window.*`, DOM element IDs per HTML5 spec!)
        let g = JsVal::Object(self.global_obj);
        if self.has_prop_on_chain(self.global_obj, name) {
            let result = self.get_prop(&g, name);
            if result.is_ok()
                && let Some(key) = cache_key
                && !saw_with
                && !self.envs[env.0].with_active
                && hops <= u8::MAX as u16
            {
                self.ident_cache_global_prop(key, name, hops as u8);
            }
            return result;
        }
        if let Some(nid) = self.dom_queries.document_id(&self.doc, name) {
            return Ok(crate::web_apis::wrap_dom_node(self, nid));
        }
        if typeof_probe{return Ok(JsVal::Undefined)}
        Err(self.throw_str(format!("ReferenceError: {name} is not defined")))
    }

    fn assign_ident(&mut self, env: EnvId, name: &str, val: JsVal) -> Result<(), JsVal> {
        self.assign_resolved(env,name,val,self.envs[env.0].strict)
    }

    /// Identifier reference resolved before evaluating the right-hand side of
    /// an assignment (ResolveBinding). The base stays fixed even if the RHS
    /// adds, deletes or shadows names, and unresolvable strict references still
    /// throw in PutValue after the RHS has run.
    fn resolve_ident_assign(
        &mut self,
        env: EnvId,
        name: &str,
        cache_key: Option<usize>,
    ) -> Result<IdentAssign, JsVal> {
        if !self.envs[env.0].with_active
            && let Some(key) = cache_key
        {
            match self.ident_cache.get(key) {
                Some(IdentCacheEntry::Local(hops, idx)) => {
                    let (hops, idx) = (*hops, *idx);
                    let mut eid = env;
                    let mut ok = true;
                    for _ in 0..hops {
                        let e = &self.envs[eid.0];
                        if e.with_object { ok = false; break; }
                        match e.parent { Some(p) => eid = p, None => { ok = false; break; } }
                    }
                    if ok && !self.envs[eid.0].with_object
                        && let Some((k, entry)) = self.envs[eid.0].bindings.small_at(idx as usize)
                        && &**k == name && !entry.uninitialized
                    {
                        return Ok(IdentAssign::Binding {
                            env: eid,
                            idx: Some(idx as usize),
                            hops: hops as u16,
                            cached: true,
                        });
                    }
                }
                Some(IdentCacheEntry::Global(cached_name, env_idx, _))
                    if &**cached_name == name && *env_idx != NO_CACHE_INDEX =>
                {
                    let env_idx = *env_idx as usize;
                    if let Some((k, entry)) = self.envs[self.global_env.0].bindings.small_at(env_idx)
                        && &**k == name && !entry.uninitialized
                    {
                        return Ok(IdentAssign::Binding {
                            env: self.global_env,
                            idx: Some(env_idx),
                            hops: 0,
                            cached: true,
                        });
                    }
                }
                Some(IdentCacheEntry::Prop(cached_name, slot, hops)) => {
                    if &**cached_name == name
                        && !self.realms.has_children()
                        && self.prop_cache_env_ok(env, *hops, name)
                        && let Some((k, _)) =
                            self.heap[self.global_obj.0].props.small_at(*slot as usize)
                        && &**k == name
                    {
                        return Ok(IdentAssign::Global);
                    }
                }
                _ => {}
            }
        }
        let mut cur = Some(env);
        let mut hops: u16 = 0;
        while let Some(eid) = cur {
            if self.envs[eid.0].with_object
                && let Some(id) = self.with_binding(eid, name)?
            {
                return Ok(IdentAssign::With(id));
            }
            if self.modules.alias(eid, name) {
                return Ok(IdentAssign::Import(eid));
            }
            if let Some((idx, _)) = self.envs[eid.0].bindings.get_with_index(name) {
                return Ok(IdentAssign::Binding { env: eid, idx, hops, cached: false });
            }
            cur = self.envs[eid.0].parent;
            hops = hops.saturating_add(1);
        }
        if self.has_prop_on_chain(self.global_obj, name) {
            Ok(IdentAssign::Global)
        } else {
            Ok(IdentAssign::Unresolvable)
        }
    }

    fn write_ident_assign(
        &mut self,
        env: EnvId,
        name: &str,
        target: IdentAssign,
        val: JsVal,
        strict: bool,
        cache_key: Option<usize>,
    ) -> Result<(), JsVal> {
        match target {
            IdentAssign::With(obj) => {
                if !self.has_property(obj, name)? && strict {
                    return Err(self.throw_str("ReferenceError: missing with binding"));
                }
                self.write_property(&JsVal::Object(obj), name, val, true, strict)
            }
            IdentAssign::Import(_) => {
                Err(self.throw_str(format!("TypeError: Assignment to import '{name}'")))
            }
            IdentAssign::Global => {
                // A getter or the RHS can remove a configurable global after
                // ResolveBinding. A strict write must not recreate it.
                if strict && !self.has_prop_on_chain(self.global_obj, name) {
                    return Err(self.throw_str(format!("ReferenceError: {name} is not defined")));
                }
                self.write_property(&JsVal::Object(self.global_obj), name, val, true, strict)
            }
            IdentAssign::Unresolvable => {
                if strict {
                    Err(self.throw_str(format!("ReferenceError: {name} is not defined")))
                } else {
                    self.write_property(&JsVal::Object(self.global_obj), name, val, true, false)
                }
            }
            IdentAssign::Binding { env: binding_env, idx, hops, cached } => {
                let (slot, uninitialized, lexical, readonly_silent, is_const) = if let Some(i) = idx
                    && let Some((k, entry)) = self.envs[binding_env.0].bindings.small_at(i)
                    && &**k == name
                {
                    (Some(i), entry.uninitialized, entry.lexical, entry.readonly_silent, entry.is_const)
                } else if let Some((i, entry)) = self.envs[binding_env.0].bindings.get_with_index(name) {
                    (i, entry.uninitialized, entry.lexical, entry.readonly_silent, entry.is_const)
                } else {
                    // The binding vanished after reference resolution; fall back
                    // to a fresh lookup rather than touching a stale slot.
                    return self.assign_resolved_cached(env, name, val, strict, cache_key);
                };
                if uninitialized {
                    return Err(self.throw_str("ReferenceError: binding is not initialized"));
                }
                if binding_env == self.global_env && !lexical {
                    let cached_global = if name != "location"
                        && !self.envs[env.0].with_active
                        && let Some(key) = cache_key
                    {
                        match self.ident_cache.get(key) {
                            Some(IdentCacheEntry::Global(cached_name, env_idx, prop_idx))
                                if &**cached_name == name =>
                            {
                                Some((*env_idx, *prop_idx))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some((env_idx, prop_idx)) = cached_global
                        && let Some(result) =
                            self.assign_global_cached(name, &val, strict, env_idx, prop_idx)
                    {
                        return result;
                    }
                    let result = self.write_property(&JsVal::Object(self.global_obj), name, val, true, strict);
                    if result.is_ok()
                        && !cached
                        && let Some(key) = cache_key
                        && !self.envs[env.0].with_active
                    {
                        let entry = self.global_cache_entry(name);
                        self.ident_cache.insert(key, entry);
                    }
                    return result;
                }
                if readonly_silent && !strict {
                    return Ok(());
                }
                if is_const {
                    return Err(self.throw_str(format!("TypeError: Assignment to constant '{name}'")));
                }
                if let Some(i) = slot {
                    if let Some((_, entry)) = self.envs[binding_env.0].bindings.small_at_mut(i) {
                        entry.val = val;
                    }
                } else if let Some(entry) = self.envs[binding_env.0].bindings.get_mut(name) {
                    entry.val = val;
                }
                if !cached
                    && let Some(key) = cache_key
                    && !self.envs[env.0].with_active
                {
                    if binding_env == self.global_env {
                        let entry = self.global_cache_entry(name);
                        self.ident_cache.insert(key, entry);
                    } else if let Some(i) = slot
                        && hops <= u8::MAX as u16
                        && i <= u16::MAX as usize
                    {
                        self.ident_cache.insert(key, IdentCacheEntry::Local(hops as u8, i as u16));
                    }
                }
                Ok(())
            }
        }
    }
    fn assign_ident_cached(&mut self, key: usize, env: EnvId, name: &str, val: JsVal) -> Result<(), JsVal> {
        self.assign_resolved_cached(env,name,val,self.envs[env.0].strict,Some(key))
    }
    fn assign_resolved(&mut self,env:EnvId,name:&str,val:JsVal,strict:bool)->Result<(),JsVal>{
        self.assign_resolved_cached(env,name,val,strict,None)
    }
    fn assign_global_cached(
        &mut self,
        name: &str,
        val: &JsVal,
        strict: bool,
        env_idx: u16,
        prop_idx: u16,
    ) -> Option<Result<(), JsVal>> {
        if env_idx == NO_CACHE_INDEX
            || prop_idx == NO_CACHE_INDEX
            || name == "location"
            || name.starts_with("on")
            || crate::events::is_event(self, self.global_obj)
            || !matches!(self.heap[self.global_obj.0].kind, ObjectKind::Ordinary)
        {
            return None;
        }
        let (lexical, readonly_silent, is_const) = {
            let (key, entry) = self.envs[self.global_env.0]
                .bindings
                .small_at(env_idx as usize)?;
            if &**key != name || entry.uninitialized {
                return None;
            }
            (entry.lexical, entry.readonly_silent, entry.is_const)
        };
        if lexical {
            if readonly_silent && !strict {
                return Some(Ok(()));
            }
            if is_const {
                return Some(Err(self.throw_str(format!(
                    "TypeError: Assignment to constant '{name}'"
                ))));
            }
            if let Some((_, entry)) = self.envs[self.global_env.0]
                .bindings
                .small_at_mut(env_idx as usize)
            {
                entry.val = val.clone();
            }
            return Some(Ok(()));
        }
        if prop_idx == NO_CACHE_INDEX {
            return None;
        }
        let writable = match self.heap[self.global_obj.0].props.small_at(prop_idx as usize) {
            Some((key, slot)) => &**key == name && !slot.accessor && slot.writable,
            None => false,
        };
        if !writable {
            return None;
        }
        if let Some((_, slot)) = self.heap[self.global_obj.0]
            .props
            .small_at_mut(prop_idx as usize)
        {
            slot.value = val.clone();
        }
        if let Some((_, entry)) = self.envs[self.global_env.0]
            .bindings
            .small_at_mut(env_idx as usize)
        {
            entry.val = val.clone();
        }
        Some(Ok(()))
    }

    fn assign_resolved_cached(&mut self,env:EnvId,name:&str,val:JsVal,strict:bool,cache_key:Option<usize>)->Result<(),JsVal>{
        if !self.envs[env.0].with_active
            && let Some(key)=cache_key
            && let Some((env_idx, prop_idx)) = match self.ident_cache.get(key) {
                Some(IdentCacheEntry::Global(cached_name, env_idx, prop_idx))
                    if &**cached_name == name => Some((*env_idx, *prop_idx)),
                _ => None,
            }
            && let Some(result) = self.assign_global_cached(name, &val, strict, env_idx, prop_idx)
        {
            return result;
        }
        if !self.envs[env.0].with_active
            && let Some(key)=cache_key
            && let Some(IdentCacheEntry::Local(hops, idx)) = self.ident_cache.get(key)
        {
            let (hops, idx) = (*hops, *idx);
            let mut eid = env;
            let mut ok = true;
            for _ in 0..hops {
                let e = &self.envs[eid.0];
                if e.with_object { ok = false; break; }
                match e.parent { Some(p) => eid = p, None => { ok = false; break; } }
            }
            if ok && !self.envs[eid.0].with_object
                && let Some((k, entry)) = self.envs[eid.0].bindings.small_at_mut(idx as usize)
                && &**k == name && !entry.uninitialized
            {
                if entry.readonly_silent && !strict { return Ok(()); }
                if entry.is_const {
                    return Err(self.throw_str(format!("TypeError: Assignment to constant '{name}'")));
                }
                entry.val = val;
                return Ok(());
            }
        }
        let mut cur = Some(env);
        let mut hops: u16 = 0;
        let mut saw_with = false;
        while let Some(eid) = cur {
            if self.envs[eid.0].with_object {
                saw_with = true;
                if let Some(id)=self.with_binding(eid,name)?{
                    return self.set_prop(&JsVal::Object(id),name,val);
                }
            }
            if self.modules.alias(eid, name) {
                return Err(self.throw_str(format!("TypeError: Assignment to import '{name}'")));
            }
            if let Some((idx, entry)) = self.envs[eid.0].bindings.get_with_index(name) {
                if entry.uninitialized{return Err(self.throw_str("ReferenceError: binding is not initialized"));}
                if eid == self.global_env && !entry.lexical {
                    let result = self.write_property(&JsVal::Object(self.global_obj), name, val, true, strict);
                    if result.is_ok() && let Some(key)=cache_key && !saw_with {
                        let entry = self.global_cache_entry(name);
                        self.ident_cache.insert(key, entry);
                    }
                    return result;
                }
                if entry.readonly_silent && !strict {
                    // Per ECMA-262 §13, assigning to a named FunctionExpression identifier in sloppy mode is a silent no-op.
                    return Ok(());
                }
                if entry.is_const {
                    return Err(self.throw_str(format!("TypeError: Assignment to constant '{name}'")));
                }
                if let Some(i)=idx {
                    if let Some((_,e)) = self.envs[eid.0].bindings.small_at_mut(i) { e.val = val; }
                } else if let Some(e) = self.envs[eid.0].bindings.get_mut(name) {
                    e.val = val;
                }
                if let Some(key)=cache_key && !saw_with {
                    if eid == self.global_env {
                        let entry = self.global_cache_entry(name);
                        self.ident_cache.insert(key, entry);
                    } else if let Some(i)=idx && hops <= u8::MAX as u16 && i <= u16::MAX as usize {
                        self.ident_cache.insert(key, IdentCacheEntry::Local(hops as u8, i as u16));
                    }
                }
                return Ok(());
            }
            cur = self.envs[eid.0].parent;
            hops = hops.saturating_add(1);
        }
        if strict&&!self.has_prop_on_chain(self.global_obj,name){
            return Err(self.throw_str(format!("ReferenceError: {name} is not defined")));
        }
        // A global object binding may have been redefined as an accessor or
        // made read-only since the declaration was evaluated.
        self.write_property(&JsVal::Object(self.global_obj), name, val, true, strict)
    }

    fn bind_arguments(&mut self, ast: &FunctionAst, call_env: EnvId, effective_this: &JsVal, args: &[JsVal]) -> Result<(), JsVal> {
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
                    effective_this,
                )?;
                break;
            }
            let mut arg_val = args.get(i).cloned().unwrap_or(JsVal::Undefined);
            if matches!(arg_val, JsVal::Undefined)
                && let Some(def_expr) = &param.default
            {
                arg_val = self.binding_init(def_expr,&param.pattern,call_env,effective_this)?;
            }
            self.bind_pattern(
                call_env,
                &param.pattern,
                arg_val,
                Some(VarKind::Var),
                effective_this,
            )?;
        }
        Ok(())
    }

    fn hoist_declarations(&mut self, stmts: &[JsStmt], env: EnvId) -> Result<(), JsVal> {
        self.lexical_declarations(stmts,env);
        self.declare_list(stmts,env,true)
    }
    fn hoist_for_call(&mut self, ast: &FunctionAst, env: EnvId) -> Result<(), JsVal> {
        if !ast.has_declarations {
            return Ok(());
        }
        if let Some(plan) = ast.hoist_plan.get_or_init(|| collect_hoist_plan(ast)) {
            let bindings = &mut self.envs[env.0].bindings;
            // An arguments object, home object or new.target can introduce
            // extra bindings. Only append directly to the known layout.
            let append_only = bindings.is_empty()
                || (plan.disjoint_params && bindings.len() == ast.params.len());
            bindings.reserve_small(
                bindings.len() + plan.lexicals.len() + plan.vars.len() + plan.funcs.len(),
            );
            for name in &plan.lexicals {
                let entry = EnvEntry {
                    val: JsVal::Undefined,
                    is_const: false,
                    readonly_silent: false,
                    uninitialized: true,
                    lexical: true,
                    deletable: false,
                };
                if append_only {
                    bindings.insert_unique_shaped(name.clone(), entry, 0);
                } else {
                    bindings.insert(name.clone(), entry);
                }
            }
            for name in &plan.vars {
                if append_only || !bindings.contains_key(name.as_ref()) {
                    bindings.insert_unique_shaped(
                        name.clone(),
                        EnvEntry {
                            val: JsVal::Undefined,
                            is_const: false,
                            readonly_silent: false,
                            uninitialized: false,
                            lexical: false,
                            deletable: false,
                        },
                        0,
                    );
                }
            }
            for (name, fn_ast) in &plan.funcs {
                let fn_val = self.instantiate_user_fn(Arc::clone(fn_ast), env, None, None);
                if name.as_ref() == "*default*"
                    && let JsVal::Object(id) = fn_val
                {
                    self.name_function(id, "default", MethodKind::Method);
                }
                self.define_var(env, name.as_ref(), fn_val, VarKind::Var);
            }
        } else {
            if !ast.strict {
                self.mark_annex_b_functions(&ast.body, false, Some(ast));
            }
            self.hoist_declarations(&ast.body, env)?;
        }
        Ok(())
    }
    fn declare_list(&mut self, stmts: &[JsStmt], env: EnvId, direct: bool) -> Result<(), JsVal> {
        // Iterative worklist prevents stack overflows on 10,000-deep `if / else if` chains.
        let mut stack: Vec<(&JsStmt, bool)> = Vec::with_capacity(stmts.len());
        for st in stmts.iter().rev() {
            stack.push((st, direct));
        }
        while let Some((st, is_direct)) = stack.pop() {
            match st {
                JsStmt::FuncDecl(ast) => {
                    if let Some(name) = &ast.name {
                        if is_direct {
                            let fn_val = self.instantiate_user_fn(Arc::clone(ast), env, None, None);
                            if name == "*default*"
                                && let JsVal::Object(id) = fn_val
                            {
                                self.name_function(id, "default", MethodKind::Method);
                            }
                            // A Script must replace a configurable property
                            // with a writable, enumerable, permanent binding.
                            if env == self.global_env {
                                self.create_global_function_binding(name, fn_val, false)?;
                            } else {
                                self.define_var(env, name, fn_val, VarKind::Var);
                            }
                        } else if self.annex_b_is_eligible(ast) {
                            self.hoist_annex_b_binding(env, name);
                        }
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
                JsStmt::Block(inner) => {
                    for s in inner.iter().rev() {
                        stack.push((s, false));
                    }
                }
                JsStmt::Labeled(_, inner) => {
                    stack.push((inner, false));
                }
                JsStmt::With(w) => {
                    stack.push((&w.1, false));
                }
                JsStmt::If(if_stmt) => {
                    if let Some(eb) = &if_stmt.else_branch {
                        stack.push((eb, false));
                    }
                    stack.push((&if_stmt.then_branch, false));
                }
                JsStmt::While(w) => {
                    stack.push((&w.body, false));
                }
                JsStmt::DoWhile(d) => {
                    stack.push((&d.body, false));
                }
                JsStmt::For(f) => {
                    stack.push((&f.body, false));
                    if let Some(init_s) = &f.init {
                        stack.push((init_s, false));
                    }
                }
                JsStmt::ForInOf(f) => {
                    if f.var_kind == Some(VarKind::Var) {
                        self.hoist_var_pattern(&f.pattern, env);
                    }
                    stack.push((&f.body, false));
                }
                JsStmt::Switch(sw) => {
                    for (_, case_stmts) in sw.cases.iter().rev() {
                        for s in case_stmts.iter().rev() {
                            stack.push((s, false));
                        }
                    }
                }
                JsStmt::Try(tr) => {
                    if let Some(fb) = &tr.finally_block {
                        for s in fb.iter().rev() {
                            stack.push((s, false));
                        }
                    }
                    if let Some(cb) = &tr.catch_block {
                        for s in cb.iter().rev() {
                            stack.push((s, false));
                        }
                    }
                    for s in tr.try_block.iter().rev() {
                        stack.push((s, false));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn hoist_var_pattern(&mut self, pat: &BindingPattern, env: EnvId) {
        match pat {
            BindingPattern::Ident(name) => {
                if !self.envs[env.0].bindings.contains_key(name)
                    && !(env == self.global_env && self.heap[self.global_obj.0].props.contains_key(name)) {
                    self.define_var(env, name, JsVal::Undefined, VarKind::Var);
                }
            }
            BindingPattern::Target(_) => {}
            BindingPattern::Array(elems, rest) => {
                for slot in elems.iter().flatten() {
                    self.hoist_var_pattern(&slot.0, env);
                }
                if let Some(r) = rest {
                    self.hoist_var_pattern(r,env);
                }
            }
            BindingPattern::Object(fields, rest) => {
                for (_, sub, _) in fields {
                    self.hoist_var_pattern(sub, env);
                }
                if let Some(r) = rest {
                    self.hoist_var_pattern(r,env);
                }
            }
        }
    }

    pub fn instantiate_user_fn(
        &mut self,
        ast: Arc<FunctionAst>,
        closure: EnvId,
        lexical_this: Option<JsVal>,
        home: Option<ObjId>,
    ) -> JsVal {
        self.retain_scope(closure);
        let has_prototype = !ast.is_arrow && (ast.is_generator || !ast.is_async && !ast.is_method);
        let fn_id = self.alloc_obj(
            Some(coroutine::generator::function_proto(self,&ast)),
            ObjectKind::Function(JsFunction::user(ast, closure, lexical_this, home)),
        );
        if has_prototype {
            self.heap[fn_id.0].reserve_prototype();
        }
        JsVal::Object(fn_id)
    }

    fn materialize_prototype(&mut self, id: ObjId) {
        if self.heap[id.0].deferred_prototype {
            let owner_realm = self.heap[id.0].realm;
            let proto = self.with_realm(owner_realm, |rt| match &rt.heap[id.0].kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) if ast.is_generator => {
                    let parent = coroutine::generator::iterator_proto(rt, ast.is_async);
                    rt.alloc_obj(Some(parent), ObjectKind::Ordinary)
                }
                _ => {
                    let obj = rt.alloc_plain_obj();
                    rt.set_hidden(obj, "constructor", JsVal::Object(id));
                    obj
                }
            });
            self.set_prop_raw(id, "prototype", JsVal::Object(proto));
        }
    }

    // --- Property Get / Set / Call ---

    fn viewport_value(&self, obj_id: ObjId, key: &str) -> Option<JsVal> {
        let obj_realm = self.realms.realm_for_global(obj_id);
        let vp = match obj_realm {
            Some(r) if r != self.realms.current => self
                .realms
                .viewport_size_for(r)
                .unwrap_or(self.viewport_size),
            _ => self.viewport_size,
        };
        let scroll = match obj_realm {
            Some(r) => self.realms.scroll_pos_for(r, self.scroll_pos),
            None => self.scroll_pos,
        };
        let n = match key {
            "innerWidth" => vp.0,
            "innerHeight" => vp.1,
            "outerWidth" => vp.0 + 16.0,
            "outerHeight" => vp.1 + 95.0,
            "screenX" | "screenLeft" => 50.0,
            "screenY" | "screenTop" => 30.0,
            "scrollX" | "pageXOffset" => scroll.0,
            "scrollY" | "pageYOffset" => scroll.1,
            _ => return None,
        };
        Some(JsVal::Number(n as f64))
    }

    fn has_prop_on_chain(&self, mut obj: ObjId, key: &str) -> bool {
        let mut depth = 0;
        loop {
            if self.own_slot(obj, key).is_some() {
                return true;
            }
            depth += 1;
            if depth > 16 {
                return false;
            }
            let Some(p) = self.heap[obj.0].proto() else {
                return false;
            };
            obj = p;
        }
    }

    // Frameworks commonly patch native prototypes and call the original
    // Web IDL accessor themselves. Looking only for own getters silently
    // bypasses overrides on Element subclasses and patched ShadowRoots.
    #[inline]
    fn dom_descriptor(&self, object: ObjId, key: &str) -> Option<&PropSlot> {
        self.dom_lookup(object, key).0
    }

    // A missing expando is common when a framework walks a subtree to
    // clean up per-node data. A complete ordinary chain has already been
    // searched; proxy and exotic prototypes still need ordinary [[Get]].
    #[inline]
    fn dom_lookup(&self, mut object: ObjId, key: &str) -> (Option<&PropSlot>, bool) {
        let mut ordinary = true;
        for _ in 0..64 {
            let obj = &self.heap[object.0];
            if let Some(slot) = obj.props.get(key) {
                return (Some(slot), false);
            }
            ordinary &= matches!(obj.kind, ObjectKind::Ordinary | ObjectKind::DomNode(_));
            let Some(next) = obj.proto() else {
                return (None, ordinary);
            };
            object = next;
        }
        (None, false)
    }

    #[inline]
    fn proto_ic_fetch(&self, proto: ObjId, tag: u8, key: &str, ic: &MemberIc) -> Option<JsVal> {
        let packed = ic.load_proto();
        if (packed >> 32) as u8 == tag && ((packed >> 16) & 0xFFFF) as u16 == self.runtime_id {
            let idx = (packed & 0xFFFF) as usize;
            if let Some((k, slot)) = self.heap[proto.0].props.small_at(idx)
                && &**k == key && !slot.accessor
            {
                return Some(slot.value.clone());
            }
        }
        None
    }
    #[inline]
    fn proto_ic_store(&self, proto: ObjId, tag: u8, key: &str, ic: &MemberIc) {
        if let Some(idx) = self.heap[proto.0].props.small_index(key)
            && idx <= u16::MAX as usize
            && let Some((k, slot)) = self.heap[proto.0].props.small_at(idx)
            && &**k == key && !slot.accessor
        {
            ic.store_proto(tag, self.runtime_id, idx as u16);
        }
    }

    #[inline]
    pub(crate) fn get_member_ic(
        &mut self,
        target: &JsVal,
        key: &str,
        ic: &MemberIc,
    ) -> Result<JsVal, JsVal> {
        {
            match target {
                JsVal::Str(s) => {
                    if key == "length" {
                        return Ok(JsVal::Number(self.string_index.len(s) as f64));
                    }
                    if let Some(v) = self.proto_ic_fetch(self.string_proto, 1, key, ic) {
                        return Ok(v);
                    }
                    let res = self.lookup_proto_prop(self.string_proto, target.clone(), key)?;
                    self.proto_ic_store(self.string_proto, 1, key, ic);
                    return Ok(res);
                }
                JsVal::Number(_) => {
                    if let Some(v) = self.proto_ic_fetch(self.number_proto, 2, key, ic) {
                        return Ok(v);
                    }
                    let res = self.lookup_proto_prop(self.number_proto, target.clone(), key)?;
                    self.proto_ic_store(self.number_proto, 2, key, ic);
                    return Ok(res);
                }
                JsVal::Bool(_) => {
                    if let Some(v) = self.proto_ic_fetch(self.boolean_proto, 3, key, ic) {
                        return Ok(v);
                    }
                    let res = self.lookup_proto_prop(self.boolean_proto, target.clone(), key)?;
                    self.proto_ic_store(self.boolean_proto, 3, key, ic);
                    return Ok(res);
                }
                JsVal::Symbol(_) => {
                    if let Some(v) = self.proto_ic_fetch(self.symbol_proto, 4, key, ic) {
                        return Ok(v);
                    }
                    let res = self.lookup_proto_prop(self.symbol_proto, target.clone(), key)?;
                    self.proto_ic_store(self.symbol_proto, 4, key, ic);
                    return Ok(res);
                }
                JsVal::BigInt(_) => {
                    if let Some(v) = self.proto_ic_fetch(self.bigint_proto, 5, key, ic) {
                        return Ok(v);
                    }
                    let res = self.lookup_proto_prop(self.bigint_proto, target.clone(), key)?;
                    self.proto_ic_store(self.bigint_proto, 5, key, ic);
                    return Ok(res);
                }
                JsVal::Object(oid) => {
                    let oid = *oid;
                    let o = &self.heap[oid.0];
                    if matches!(o.kind, ObjectKind::Array(_)) {
                        if key == "length" {
                            if let ObjectKind::Array(items) = &o.kind {
                                return Ok(JsVal::Number(items.len().max(o.sparse_len() as usize) as f64));
                            }
                        }
                        if !o.props.contains_key(key) && o.proto() == Some(self.array_proto) {
                            if let Some(v) = self.proto_ic_fetch(self.array_proto, 6, key, ic) {
                                return Ok(v);
                            }
                            let res = self.get_prop(target, key)?;
                            if !self.heap[oid.0].props.contains_key(key) {
                                self.proto_ic_store(self.array_proto, 6, key, ic);
                            }
                            return Ok(res);
                        }
                        return self.get_prop(target, key);
                    }
                    if matches!(o.kind, ObjectKind::DomNode(_))
                        && !o.props.contains_key(key)
                        && let Some(proto_id) = o.proto()
                        && let Ok(proto_u32) = u32::try_from(proto_id.0)
                    {
                        if let Some((rid, tag, obj_index)) = ic.load_dom()
                            && rid == self.runtime_id
                            && ic.load_version() == self.dom_version
                            && ic.load_dom_proto() == proto_u32
                            && let Some(obj) = self.heap.get(obj_index as usize)
                        {
                            if tag == 0xFE
                                && matches!(obj.kind, ObjectKind::Function(_))
                            {
                                return self.call_getter(
                                    ObjId::new(obj_index as usize),
                                    target.clone(),
                                );
                            }
                            if tag == 0xFD {
                                return Ok(JsVal::Object(ObjId::new(obj_index as usize)));
                            }
                        }
                        if let Some(slot) = self.dom_descriptor(oid, key) {
                            if let Some(getter) = slot.getter() {
                                if let Ok(index) = u32::try_from(getter.0) {
                                    ic.store_dom_proto(proto_u32);
                                    ic.store_version(self.dom_version);
                                    ic.store_dom(self.runtime_id, 0xFE, index);
                                }
                                return self.call_getter(getter, target.clone());
                            }
                            if !slot.accessor
                                && let JsVal::Object(value) = slot.value
                                && !value.is_html_dda()
                                && matches!(self.heap[value.0].kind, ObjectKind::Function(_))
                                && let Ok(index) = u32::try_from(value.0)
                            {
                                ic.store_dom_proto(proto_u32);
                                ic.store_version(self.dom_version);
                                ic.store_dom(self.runtime_id, 0xFD, index);
                                return Ok(slot.value.clone());
                            }
                        }
                    }
                    if self.ordinary_properties(oid) {
                        // A field often keeps its position across related
                        // shapes, including unshaped dictionaries. Treat the
                        // slot index only as a hint. Verify today's key and
                        // descriptor before reading today's value. Two stable
                        // shapes can alternate without evicting each other.
                        let primary = ic.load();
                        if (primary >> 16) as u16 == self.runtime_id
                            && let Some((k, slot)) = o.props.small_at(primary as u16 as usize)
                            && &**k == key
                            && !slot.accessor
                        {
                            return Ok(slot.value.clone());
                        }
                        let alt = ic.load_alt();
                        if (alt >> 16) as u16 == self.runtime_id
                            && let Some((k, slot)) = o.props.small_at(alt as u16 as usize)
                            && &**k == key
                            && !slot.accessor
                        {
                            return Ok(slot.value.clone());
                        }
                        // Shaped stores resolve the key through the shared
                        // layout table (one hash probe) instead of a scan.
                        let shape = o.props.shape();
                        if shape != 0 {
                            match self.shape_slot(shape, key) {
                                Some(idx) => {
                                    if let Some((k, slot)) = o.props.small_at(idx as usize)
                                        && &**k == key
                                        && !slot.accessor
                                    {
                                        if let Some(i) = u16::try_from(idx).ok() {
                                            // Keep the primary entry for its
                                            // shape; park a second shape in
                                            // the alternate slot.
                                            if primary != 0
                                                && (primary >> 16) as u16 == self.runtime_id
                                                && (primary >> 32) as u32 != shape
                                            {
                                                ic.store_alt(shape, self.runtime_id, i);
                                            } else {
                                                ic.store(shape, self.runtime_id, i);
                                            }
                                        }
                                        return Ok(slot.value.clone());
                                    }
                                    // Accessors take the full dispatcher below;
                                    // a layout mismatch falls back to the scan.
                                }
                                None => {
                                    return match o.proto() {
                                        Some(proto) => {
                                            self.lookup_proto_prop(proto, target.clone(), key)
                                        }
                                        None => Ok(JsVal::Undefined),
                                    };
                                }
                            }
                        }
                        if let Some((index, slot)) = o.props.get_with_index(key) {
                            if !slot.accessor {
                                if let Some(i) = index.and_then(|i| u16::try_from(i).ok()) {
                                    let shape = o.shape_id();
                                    if primary != 0
                                        && (primary >> 16) as u16 == self.runtime_id
                                        && shape != 0
                                        && (primary >> 32) as u32 != shape
                                    {
                                        ic.store_alt(shape, self.runtime_id, i);
                                    } else {
                                        ic.store(shape, self.runtime_id, i);
                                    }
                                }
                                return Ok(slot.value.clone());
                            }
                        } else {
                            return match o.proto() {
                                Some(proto) => self.lookup_proto_prop(proto, target.clone(), key),
                                None => Ok(JsVal::Undefined),
                            };
                        }
                    }
                }
                _ => {}
            }
        }
        self.get_prop(target, key)
    }

    #[inline]
    pub(crate) fn set_member_ic(
        &mut self,
        target: &JsVal,
        key: &str,
        val: JsVal,
        strict: bool,
        ic: &MemberIc,
    ) -> Result<(), JsVal> {
        if let JsVal::Object(oid) = *target
            && !key.starts_with("on")
            && self.history.object != Some(oid)
            && !crate::events::is_event(self, oid)
        {
            self.gc_gen.record_obj_write(oid, &val);
            if self.heap[oid.0].dom_proto {
                self.dom_version = self.dom_version.wrapping_add(1);
            }
            let shape = self.heap[oid.0].shape_id();
            if shape != 0 {
                let cached = ic.load();
                if (cached >> 32) as u32 == shape
                    && ((cached >> 16) as u16) == self.runtime_id
                {
                    let idx = (cached & 0xFFFF) as usize;
                    let o = &mut self.heap[oid.0];
                    if let Some((k, slot)) = o.props.small_at_mut(idx)
                        && &**k == key
                        && !slot.accessor
                        && slot.writable
                    {
                        slot.value = val;
                        return Ok(());
                    }
                }
                // The layout table resolves the key without scanning; the
                // stored key and current descriptor are still verified.
                if let Some(idx) = self.shape_slot(shape, key)
                    && let Some((k, slot)) = self.heap[oid.0].props.small_at_mut(idx as usize)
                    && &**k == key
                    && !slot.accessor
                    && slot.writable
                {
                    ic.store(shape, self.runtime_id, idx as u16);
                    slot.value = val;
                    return Ok(());
                }
            }
        }
        self.write_property(target, key, val, true, strict)
    }

    pub fn get_prop(&mut self, target: &JsVal, key: &str) -> Result<JsVal, JsVal> {
        self.get_with_receiver(target,key,target)
    }

    #[inline]
    fn ordinary_properties(&self, id: ObjId) -> bool {
        matches!(self.heap[id.0].kind, ObjectKind::Ordinary)
            && !self.realms.is_global_or_location(id, self.global_obj, self.location)
    }

    fn proto_chain_has_own(&self, start: ObjId, key: &str) -> bool {
        let mut cur = Some(start);
        for _ in 0..256 {
            let Some(oid) = cur else { break };
            let o = &self.heap[oid.0];
            let shape = o.shape_id();
            let has = if shape != 0 {
                match self.shape_slot(shape, key) {
                    Some(idx) => {
                        o.props
                            .small_at(idx as usize)
                            .is_some_and(|(k, _)| &**k == key)
                    }
                    None => false,
                }
            } else {
                o.props.contains_key(key)
            };
            if has {
                return true;
            }
            cur = o.proto();
        }
        false
    }

    fn get_with_receiver(&mut self,target:&JsVal,key:&str,receiver:&JsVal)->Result<JsVal,JsVal>{
        match target {
            JsVal::Undefined | JsVal::Null => {
                return Err(self.throw_str(format!(
                    "TypeError: Cannot read properties of {} (reading '{key}')",
                    if matches!(target, JsVal::Null) { "null" } else { "undefined" }
                )));
            }
            JsVal::Str(s) => {
                if key == "length" {
                    return Ok(JsVal::Number(self.string_index.len(s) as f64));
                }
                if let Some(idx)=array::index(key)
                    && let Some(u)=self.string_index.unit(s,idx) {
                    return Ok(JsVal::Str(JsString::unit(u)));
                }
                return self.lookup_proto_prop(self.string_proto, receiver.clone(), key);
            }
            JsVal::Symbol(_) => {
                return self.lookup_proto_prop(self.symbol_proto,receiver.clone(),key);
            }
            JsVal::Number(_) => {
                return self.lookup_proto_prop(self.number_proto, receiver.clone(), key);
            }
            JsVal::BigInt(_) => {
                return self.lookup_proto_prop(self.bigint_proto, receiver.clone(), key);
            }
            JsVal::Bool(_) => return self.lookup_proto_prop(self.boolean_proto, receiver.clone(), key),
            JsVal::Object(oid) => {
                let obj_id = *oid;
                // Ultra-fast path for ordinary JS objects (90%+ of property reads):
                // bypasses all exotic host/DOM/exotic kind checks.
                if self.ordinary_properties(obj_id) {
                    let o = &self.heap[obj_id.0];
                    // Shaped stores resolve the key through the shared layout
                    // table instead of scanning key strings; the stored key at
                    // the returned index is still verified before use.
                    let shape = o.props.shape();
                    if shape != 0 {
                        match self.shape_slot(shape, key) {
                            Some(idx) => {
                                if let Some((k, slot)) = o.props.small_at(idx as usize)
                                    && &**k == key
                                {
                                    if !slot.accessor {
                                        return Ok(slot.value.clone());
                                    }
                                    if let Some(getter) = slot.getter() {
                                        if key == "caller"
                                            && self.no_legacy_caller(receiver, getter)
                                        {
                                            return Ok(JsVal::Undefined);
                                        }
                                        return self.call_getter(getter, receiver.clone());
                                    }
                                    return Ok(JsVal::Undefined);
                                }
                                // Layout mismatch (should not happen): fall
                                // back to the scan below instead of guessing.
                            }
                            None => {
                                return match o.proto() {
                                    Some(proto) => {
                                        self.lookup_proto_prop(proto, receiver.clone(), key)
                                    }
                                    None => Ok(JsVal::Undefined),
                                };
                            }
                        }
                    }
                    if let Some(slot) = o.props.get(key) {
                        if !slot.accessor {
                            return Ok(slot.value.clone());
                        }
                        if let Some(getter) = slot.getter() {
                            if key == "caller" && self.no_legacy_caller(receiver, getter) {
                                return Ok(JsVal::Undefined);
                            }
                            return self.call_getter(getter, receiver.clone());
                        }
                        return Ok(JsVal::Undefined);
                    }
                    return match o.proto() {
                        Some(proto) => self.lookup_proto_prop(proto, receiver.clone(), key),
                        None => Ok(JsVal::Undefined),
                    };
                }
                if crate::url_api::supported(key)
                    && ((obj_id == self.location && self.realms.current_doc_url().is_none())
                        || self
                            .realms
                            .realm_for_location(obj_id)
                            .is_some_and(|r| self.realms.doc_url_for(r).is_none()))
                {
                    return Ok(crate::url_api::field(&self.base_url, key));
                }
                if matches!(
                    self.heap[obj_id.0].kind,
                    ObjectKind::Animation(_) | ObjectKind::Effect(_) | ObjectKind::DocumentTimeline
                ) && let Some(v) = crate::animations::property(self, obj_id, key)
                {
                    return Ok(v);
                }
                if let ObjectKind::Blob(blob) = &self.heap[obj_id.0].kind
                    && let Some(v) = blob.get(key) { return Ok(v); }
                if let ObjectKind::WebUrl(url) = &self.heap[obj_id.0].kind
                    && let Some(value) = crate::url_api::get(url, key) { return Ok(value); }
                if key == "size" && let ObjectKind::Pairs(p) = &self.heap[obj_id.0].kind
                    && matches!(p.kind, crate::pairs::Kind::Query(_)) {
                    return Ok(JsVal::Number(p.list.len() as f64));
                }
                if let ObjectKind::Geometry(g) = &self.heap[obj_id.0].kind
                    && let Some(value) = g.get(key) { return Ok(value); }
                // Exotic object fast paths
                match self.heap[obj_id.0].kind{
                    ObjectKind::Proxy{target,handler}=>return self.proxy_get(target,handler,key,receiver),
                    ObjectKind::RevokedProxy{..}=>return Err(self.revoked()),
                    _=>{}
                }
                match &self.heap[obj_id.0].kind {
                    ObjectKind::Array(items) => {
                        if key == "length" {
                            return Ok(JsVal::Number(items.len().max(self.heap[obj_id.0].sparse_len() as usize) as f64));
                        }
                        if let Some(idx) = array::index(key)
                            && !self.heap[obj_id.0].props.contains_key(key)
                            && let Some(value) = items.get(idx)
                            && self.heap[obj_id.0].array_holes().binary_search(&idx).is_err()
                        {
                            return Ok(value);
                        }
                    }
                    ObjectKind::TypedArray {kind, view} => {
                        if let Some(i)=array::index(key) {
                            return Ok(view.buffer.indexed(*kind,view.byte_offset,view.byte_length,i));
                        }
                        if binary::non_index_number(key){return Ok(JsVal::Undefined);}
                    }
                    ObjectKind::Boxed(JsVal::Str(_)) if key=="length" || array::index(key).is_some()=>{
                        if let Some(slot)=self.own_slot(obj_id,key) {return Ok(slot.value);}
                    }
                    ObjectKind::ValidityState(id) => {
                        let id = *id;
                        crate::frames::live::refresh(self, id);
                        if let Some(val) = crate::validity::property(&self.doc, id, key) {
                            return Ok(val);
                        }
                    }
                    ObjectKind::NodeCollection(c) => {
                        if let Some(val) = c.clone().get(self, key) {
                            return Ok(val);
                        }
                    }
                    ObjectKind::NamedNodeMap(nid) => {
                        if let Some(v) = crate::attributes::get_map(self, *nid, key) {
                            return Ok(v);
                        }
                    }
                    ObjectKind::Attribute(attr) => {
                        let attr_snapshot = (**attr).clone();
                        if let Some(v) = crate::attributes::get_attr(self, &attr_snapshot, key) {
                            return Ok(v);
                        }
                    }
                    ObjectKind::DomNode(nid) => {
                        let node_id = *nid;
                        let mut proto_data = None;
                        let (descriptor, complete_miss) = self.dom_lookup(obj_id, key);
                        if let Some(slot) = descriptor {
                            if let Some(getter)=slot.getter() {
                                return self.call_getter(getter, receiver.clone());
                            }
                            if slot.accessor || self.heap[obj_id.0].props.contains_key(key) {
                                return Ok(slot.value.clone());
                            }
                            // A non-accessor prototype slot is what ordinary
                            // lookup returns if no synthetic DOM property
                            // intercepts this key; avoid scanning the whole
                            // prototype chain a second time.
                            proto_data = Some(slot.value.clone());
                        }
                        if let Some(res) = crate::web_apis::get_dom_node_prop(self, node_id, key) {
                            return res;
                        }
                        if let Some(value) = proto_data {
                            return Ok(value);
                        }
                        if complete_miss {
                            return Ok(JsVal::Undefined);
                        }
                    }
                    ObjectKind::Dataset(nid) => {
                        if let Some(v)=crate::element_maps::data(self,*nid,key){return Ok(v);}
                    }
                    ObjectKind::DomClassList(nid) | ObjectKind::DomForList(nid) => {
                        let attr = match &self.heap[obj_id.0].kind {
                            ObjectKind::DomForList(_) => "for",
                            _ => "class",
                        };
                        let items = crate::element_maps::list_tokens(self, *nid, attr);
                        if key == "length" { return Ok(JsVal::Number(items.len() as f64)); }
                        if key == "value" { return Ok(crate::element_maps::value_for(self, *nid, attr)); }
                        if let Some(i) = array::index(key) {
                            return Ok(items.get(i).map(JsVal::str).unwrap_or(JsVal::Undefined));
                        }
                    }
                    ObjectKind::DomStyle(nid) => {
                        let node_id = *nid;
                        if let Some(v)=crate::declarations::get(self,node_id,None,key){return Ok(v);}
                    }
                    ObjectKind::ResolvedStyle(node,pseudo) => {
                        let (node,pseudo)=(*node,*pseudo);
                        if let Some(v)=crate::declarations::get(self,node,Some(pseudo),key){return Ok(v);}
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
                    _ => {}
                }

                let realm_opt = self.realms.realm_for_global(obj_id);
                if let Some(realm) = realm_opt {
                    if realm != 0
                        && matches!(
                            key,
                            "innerWidth" | "innerHeight" | "outerWidth" | "outerHeight"
                        )
                    {
                        self.ensure_realm_viewport_fresh(realm);
                    }
                    if let Some(v) = self.viewport_value(obj_id, key) {
                        return Ok(v);
                    }
                    if !self.heap[obj_id.0].props.contains_key(key)
                        && let Some(idx) = array::index(key)
                        && let Some(meta) = self.realms.meta(realm)
                        && meta.active
                    {
                        let frames = crate::realms::connected_iframes_in(&self.doc, meta.document_root);
                        if let Some(&frame_nid) = frames.get(idx) {
                            return Ok(crate::web_apis::iframe_content_window(self, frame_nid));
                        }
                    }
                }

                let val = self.lookup_proto_prop(obj_id, receiver.clone(), key)?;
                if matches!(val, JsVal::Undefined)
                    && let Some(realm) = realm_opt
                    && !key.is_empty()
                    && !key.starts_with("@@")
                    && !self.proto_chain_has_own(obj_id, key)
                    && let Some(frame_nid) = crate::realms::named_iframe_for_realm(self, realm, key)
                {
                    return Ok(crate::web_apis::iframe_content_window(self, frame_nid));
                }
                Ok(val)
            }
        }
    }

    fn lookup_proto_prop(
        &mut self,
        start_obj: ObjId,
        receiver: JsVal,
        key: &str,
    ) -> Result<JsVal, JsVal> {
        let mut cur = Some(start_obj);
        let mut depth = 0;
        while let Some(oid) = cur {
            match self.heap[oid.0].kind {
                ObjectKind::ModuleNamespace{..}=>{
                    if let Some(value)=self.namespace_value(oid,key){return value;}
                }
                ObjectKind::Proxy{target,handler}=>return self.proxy_get(target,handler,key,&receiver),
                ObjectKind::TypedArray{..} if binary::numeric_key(key)=>{
                    return Ok(self.own_slot(oid,key).map_or(JsVal::Undefined,|slot|slot.value));
                }
                ObjectKind::RevokedProxy{..}=>return Err(self.revoked()),
                _=>{}
            }
            if key == "prototype" {
                self.materialize_prototype(oid);
            }
            if let Some(slot) = self.function_descriptor(oid, key) {
                return Ok(slot.value);
            }
            if matches!(self.heap[oid.0].kind,ObjectKind::Arguments{..})
                && let Some(v) = self.mapped_value(oid,key) {
                return Ok(v);
            }
            // Shaped links resolve the key through the layout table; a miss
            // is final for this link without scanning key strings. Unshaped
            // kinds (arrays, boxed strings, storage) keep the linear scan.
            let ho = &self.heap[oid.0];
            let shape = ho.shape_id();
            let hit = if shape != 0 {
                match self.shape_slot(shape, key) {
                    Some(idx) => match ho.props.small_at(idx as usize) {
                        Some((k, slot)) if &**k == key => Some(slot),
                        _ => ho.props.get(key),
                    },
                    None => None,
                }
            } else {
                ho.props.get(key)
            };
            if let Some(slot) = hit {
                if let Some(getter) = slot.getter() {
                    if key=="caller" && self.no_legacy_caller(&receiver,getter){return Ok(JsVal::Undefined)}
                    return self.call_getter(getter, receiver);
                }
                return Ok(slot.value.clone());
            }
            // Some own properties are synthesized from indexed storage.
            // Inheritance observes the same slots as own-property queries.
            // (Shaped links are plain objects and never hit this case.)
            if shape == 0
                && matches!(self.heap[oid.0].kind,ObjectKind::Array(_)|ObjectKind::Boxed(JsVal::Str(_))|ObjectKind::Storage{..})
                && let Some(slot)=self.own_slot(oid,key){return Ok(slot.value);}
            depth += 1;
            if depth > 256 {
                break;
            }
            cur = self.heap[oid.0].proto();
        }
        Ok(JsVal::Undefined)
    }

    pub fn set_prop(&mut self, target: &JsVal, key: &str, val: JsVal) -> Result<(), JsVal> {
        self.write_property(target,key,val,true,false)
    }

    pub(crate) fn write_property(&mut self,target:&JsVal,key:&str,val:JsVal,walk_chain:bool,strict:bool)->Result<(),JsVal>{
        let JsVal::Object(obj_id) = *target else {
            if target.is_nullish() {
                let kind = if matches!(target, JsVal::Null) { "null" } else { "undefined" };
                return Err(self.throw_str(format!(
                    "TypeError: Cannot set properties of {kind} (setting '{key}')"
                )));
            }
            // ToObject(base).[[Set]] with the original primitive as receiver.
            let receiver = target.clone();
            let boxed = self.box_primitive(receiver.clone());
            return self.assign_through(boxed, key, val, &receiver, strict);
        };

        if matches!(self.heap[obj_id.0].kind,ObjectKind::Proxy{..}|ObjectKind::RevokedProxy{..}){
            return self.assign_through(obj_id,key,val,target,strict);
        }
        if matches!(
            self.heap[obj_id.0].kind,
            ObjectKind::Animation(_) | ObjectKind::Effect(_)
        ) && crate::animations::write(self, obj_id, key, &val)?
        {
            return Ok(());
        }
        if self.history.object == Some(obj_id) && matches!(key,"length"|"state") { return Ok(()); }
        if matches!(self.heap[obj_id.0].kind, ObjectKind::WebUrl(_))
            && crate::url_api::set(self, obj_id, key, &val)? { return Ok(()); }
        if let ObjectKind::Geometry(g) = &mut self.heap[obj_id.0].kind
            && g.set(key, &val) { return Ok(()); }
        if matches!(self.heap[obj_id.0].kind,ObjectKind::ModuleNamespace{..}) {
            return if strict{Err(self.throw_str("TypeError: Module namespaces are read-only"))}else{Ok(())};
        }
        if let ObjectKind::Dataset(nid)=self.heap[obj_id.0].kind && !key.starts_with("@@"){
            return crate::element_maps::write(self,nid,key,&val);
        }
        if let Some((nid, attr)) = crate::element_maps::token_kind(&self.heap[obj_id.0].kind) {
            if key == "value" {
                crate::element_maps::set_value_for(self, nid, attr, &val);
                return Ok(());
            }
            if key == "length" || array::index(key).is_some() { return Ok(()); }
        }
        if matches!(key,"readyState"|"result"|"error") && matches!(self.heap[obj_id.0].kind,ObjectKind::FileReader{..}){
            return Ok(());
        }
        if key == "onmessage"
            && matches!(
                self.heap[obj_id.0].kind,
                ObjectKind::MessagePort(crate::channels::PortState::Entangled(_))
            )
        {
            self.channels.start(obj_id);
        }
        if (key == "name" && matches!(self.heap[obj_id.0].kind, ObjectKind::Broadcast(_))) ||
            (matches!(key,"port1"|"port2") && matches!(self.heap[obj_id.0].kind,ObjectKind::MessageChannel)) {
            return Ok(());
        }
        if self.realtime.set(obj_id,key,&val) || crate::events::assignment(self, obj_id, key, &val) {
            return Ok(());
        }
        if let ObjectKind::Storage { persistent } = self.heap[obj_id.0].kind && !key.starts_with("@@") {
            return self.write_storage_item(obj_id, persistent, key, &val);
        }
        if let Some(loc_realm) = self.realms.realm_for_location(obj_id) {
            if loc_realm == 0 {
                if crate::url_api::location_target(self, key, &val)? {
                    return Ok(());
                }
            } else if crate::realms::location_set_prop(self, loc_realm, key, &val)? {
                return Ok(());
            }
        }
        if key == "location"
            && let Some(win_realm) = self.realms.realm_for_global(obj_id)
        {
            let raw = self.checked_text(&val)?.to_string();
            crate::realms::navigate_location(self, win_realm, raw, false)?;
            return Ok(());
        }
        if !self.can_set(obj_id,key){
            if strict{return Err(self.throw_str("TypeError: property is read-only"))}
            return Ok(());
        }
        // Shaped stores resolve the setter slot through the layout table.
        let shape = self.heap[obj_id.0].shape_id();
        let setter = if shape != 0 {
            match self.shape_slot(shape, key) {
                Some(idx) => match self.heap[obj_id.0].props.small_at(idx as usize) {
                    Some((k, slot)) if &**k == key => slot.setter(),
                    _ => self.heap[obj_id.0].props.get(key).and_then(PropSlot::setter),
                },
                None => None,
            }
        } else {
            self.heap[obj_id.0].props.get(key).and_then(PropSlot::setter)
        };
        if let Some(setter) = setter {
            self.call_function(setter, target.clone(), &[val])?;
            return Ok(());
        }
        if walk_chain && matches!(self.heap[obj_id.0].kind,ObjectKind::Array(_))
            && array::index(key).is_some() && self.own_slot(obj_id,key).is_none()
            && let Some(proto)=self.heap[obj_id.0].proto() {
            return self.assign_through(proto,key,val,target,strict);
        }
        if key=="length" && matches!(self.heap[obj_id.0].kind,ObjectKind::Array(_)){
            let resized=array::assign_length(self,obj_id,&val)?;
            if !resized && strict {return Err(self.throw_str("TypeError: cannot reduce array length"))}
            return Ok(())
        }
        if matches!(self.heap[obj_id.0].kind, ObjectKind::Array(_))
            && array::set_index(self, obj_id, key, &val)?
        {
            if let Some(slot) = self.heap[obj_id.0].props.get_mut(key) {
                slot.value = val;
            }
            return Ok(());
        }
        match &self.heap[obj_id.0].kind {
            ObjectKind::TypedArray { kind, view } => {
                let kind = *kind;
                let view = view.clone();
                if binary::numeric_key(key) && self.immutable(&view.buffer) {
                    return if strict{Err(self.throw_str("TypeError: immutable ArrayBuffer"))}else{Ok(())}
                }
                if let Some(idx)=array::index(key){
                    let bytes=kind.encode(self,&val)?;
                    if self.view_bytes(&view).is_some_and(|n|idx<n/kind.bytes_per_element()){
                        view.buffer.store(kind,view.byte_offset,idx,&bytes);
                    }
                    return Ok(());
                }
                if binary::non_index_number(key){
                    kind.encode(self,&val)?;
                    return Ok(());
                }
            }
            ObjectKind::NodeCollection(c) if key == "value" => {
                let c = std::rc::Rc::clone(c);
                if c.set_value(self, &val) { return Ok(()); }
            }
            ObjectKind::Attribute(attr) if matches!(key, "value" | "nodeValue" | "textContent") => {
                let mut data = (**attr).clone();
                let local = data.local_name().to_owned();
                let value = if let Some(node) = data.owner_element {
                    crate::trusted::attribute(self, node, &local, &val)?
                } else {
                    self.checked_text(&val)?.to_string()
                };
                // A default policy or string conversion may detach or move the attribute.
                if !matches!(&self.heap[obj_id.0].kind, ObjectKind::Attribute(now) if now.owner_element == data.owner_element) {
                    return Err(self.throw_str("TypeError: attribute owner changed"));
                }
                if let Some(node) = data.owner_element {
                    self.doc.set_attribute_ns(
                        node,
                        data.namespace_uri.as_deref(),
                        &data.name,
                        &value,
                    );
                    self.reset_canvas_buffers();
                    self.dom_mutated = true;
                }
                data.value = value;
                self.heap[obj_id.0].kind = ObjectKind::Attribute(Box::new(data));
                return Ok(());
            }
            ObjectKind::DomNode(nid) => {
                let nid = *nid;
                if let Some(slot) = self.dom_descriptor(obj_id,key) {
                    if let Some(setter) = slot.setter() {
                        self.call_function(setter,target.clone(),&[val])?;
                        return Ok(());
                    }
                    if slot.accessor { return Ok(()); }
                    if self.heap[obj_id.0].props.contains_key(key) {
                        self.set_prop_raw(obj_id,key,val);
                        return Ok(());
                    }
                }
                if crate::web_apis::set_dom_node_prop(self, nid, key, val.clone())? {
                    if self.doc.pending_reactions() {crate::components::flush(self);}
                    return Ok(());
                }
            }
            ObjectKind::ResolvedStyle(..)=>return Err(crate::declarations::read_only(self)),
            ObjectKind::DomStyle(nid) => {
                let nid = *nid;
                crate::declarations::set(self, nid, key, &val);
                return Ok(());
            }
            ObjectKind::TreeWalker(idx) => {
                let idx = *idx;
                if crate::dom_traversal_range::set_tree_walker_prop(self, idx, key, val.clone())? {
                    return Ok(());
                }
            }
            ObjectKind::Canvas2D(nid) => {
                let nid = *nid;
                if crate::web_apis::set_canvas2d_prop(self, nid, key, &val) {
                    return Ok(());
                }
            }
            _ => {}
        }

        // Check setter on object or prototype chain
        if key == "prototype" && self.heap[obj_id.0].deferred_prototype {
            self.set_prop_raw(obj_id, key, val);
            return Ok(());
        }
        let mut cur = walk_chain.then_some(obj_id);
        let mut depth = 0;
        while let Some(oid) = cur {
            if matches!(self.heap[oid.0].kind,ObjectKind::Proxy{..}|ObjectKind::RevokedProxy{..}){
                return self.assign_through(oid,key,val,target,strict)
            }
            if matches!(self.heap[oid.0].kind,ObjectKind::TypedArray{..}) && binary::numeric_key(key){
                return self.assign_through(oid,key,val,target,strict);
            }
            if let Some(slot) = self.heap[oid.0].props.get(key) {
                if let Some(setter) = slot.setter() {
                    self.call_function(setter, target.clone(), &[val])?;
                    return Ok(());
                }
                if slot.accessor || !slot.writable { return Ok(()); }
                break;
            }
            depth += 1;
            if depth > 16 {
                break;
            }
            cur = self.heap[oid.0].proto();
        }

        if matches!(self.heap[obj_id.0].kind,ObjectKind::Arguments{..}) {
            self.update_mapping(obj_id,key,Some(&val),false);
        }
        self.write_data(obj_id,key,val.clone(),false);
        if let Some(target_env) = self.realms.global_env_for_obj(obj_id)
            && !self.envs[target_env.0].bindings.get(key).is_some_and(|b| b.lexical)
        {
            self.envs[target_env.0].bindings.insert(
                JsString::from(key),
                EnvEntry {
                    val,
                    is_const: false,
                    uninitialized:false, lexical:false, deletable:false,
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
        self.invoke(fn_obj,this_val,args,None)
    }

    #[inline]
    fn call_getter(&mut self, getter: ObjId, receiver: JsVal) -> Result<JsVal, JsVal> {
        if let ObjectKind::Function(JsFunction::Native { func, name }) = &self.heap[getter.0].kind {
            let func = *func;
            let name = *name;
            if name
                .as_bytes()
                .first()
                .is_some_and(|b| !b.is_ascii_uppercase())
            {
                let saved_realm = self.realms.current;
                let saved_caller = self.realms.caller;
                let target_realm = self.heap[getter.0].realm;
                self.realms.caller = saved_realm;
                if saved_realm != target_realm {
                    self.switch_realm(target_realm);
                }
                self.call_depth += 1;
                let result = self.direct_builtin(func, receiver, &[]);
                self.call_depth -= 1;
                if self.realms.current != saved_realm {
                    self.switch_realm(saved_realm);
                }
                self.realms.caller = saved_caller;
                self.reset_canvas_buffers();
                if self.doc.pending_reactions() {
                    crate::components::flush(self);
                }
                return result;
            }
        }
        self.call_function(getter, receiver, &[])
    }

    pub(crate) fn invoke(&mut self,fn_obj:ObjId,this_val:JsVal,args:&[JsVal],new_target:Option<ObjId>)->Result<JsVal,JsVal>{
        // Nested component renderers can reach hundreds of ordinary JS
        // calls. The native watermark remains authoritative for large
        // interpreter frames; the logical cap also bounds tiny calls.
        let max_depth = ferrum_platform::js_call_depth_cap();
        if self.call_depth >= max_depth || ferrum_platform::stack_is_low() {
            return Err(self.throw_str("RangeError: Maximum call stack size exceeded"));
        }
        let saved_realm = self.realms.current;
        let saved_caller = self.realms.caller;
        self.realms.caller = saved_realm;
        self.call_depth += 1;
        let first_scope=self.call_scopes.len();
        let mut next=None;
        let frame_for = |heap: &HeapArena, id: ObjId, is_ctor: bool| -> CallFrame {
            // User frames derive their origin from the function's AST when a
            // trace is captured; avoid an Arc clone on every call.
            let (pos, positioned) = match &heap[id.0].kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) => match &ast.source {
                    Some(src) => (src.start, true),
                    None => (0, false),
                },
                _ => (0, false),
            };
            CallFrame {
                fn_obj: Some(id),
                label: None,
                origin: None,
                pos,
                is_constructor: is_ctor,
                positioned,
            }
        };
        let initial_frame = frame_for(&self.heap, fn_obj, new_target.is_some());
        self.active_calls.push(initial_frame);
        let mut result = self.dispatch_function(fn_obj, this_val, args,new_target,&mut next);
        self.release_call_scopes(first_scope);
        while let Some(call)=next.take() {
            // The previous activation no longer has any pending cleanup.
            // Retained environments are still reachable through closures.
            if let Err(error)=self.check_budget() {
                result=Err(error);
                break;
            }
            let replacement = frame_for(&self.heap, call.function, false);
            *self.active_calls.last_mut().unwrap() = replacement;
            result=self.dispatch_function(call.function,call.receiver,&call.args,None,&mut next);
            self.recycle_args(call.args);
            self.release_call_scopes(first_scope);
        }
        self.active_calls.pop();
        self.call_depth -= 1;
        if self.realms.current != saved_realm {
            self.switch_realm(saved_realm);
        }
        self.realms.caller = saved_caller;
        result
    }

    #[inline]
    fn dispatch_function(&mut self, id: ObjId, receiver: JsVal, args: &[JsVal],
        target: Option<ObjId>, next: &mut Option<calls::Call>) -> Result<JsVal, JsVal> {
        if self.perf.functions.is_some() {
            self.dispatch_profiled(id, receiver, args, target, next)
        } else {
            self.call_function_inner(id, receiver, args, target, next)
        }
    }

    #[inline]
    fn direct_builtin(&mut self, func: NativeFn, receiver: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
        let Some(tracker) = self.perf.functions.as_deref_mut() else {
            return func(self, receiver, args);
        };
        tracker.enter(DispatchPath::Builtin);
        let result = func(self, receiver, args);
        self.perf.functions.as_deref_mut().unwrap().leave();
        result
    }

    fn call_function_inner(
        &mut self,
        fn_obj: ObjId,
        this_val: JsVal,
        args: &[JsVal],
        new_target: Option<ObjId>,
        next: &mut Option<calls::Call>,
    ) -> Result<JsVal, JsVal> {
        // Pure numeric functions (including direct self-recursion) run on the
        // numeric VM with explicit call frames before the quick/AST paths.
        if new_target.is_none()
            && let Some(result) = numeric_fn::try_call(self, fn_obj, args)
        {
            return result;
        }
        // The caller already installed the stack frame and owns the tail
        // trampoline. Avoid preparing an interpreter activation between
        // consecutive compiled calls. Keep realm switches and boxing on
        // the generic path, and retain a strong owner across nested calls.
        let function = &self.heap[fn_obj.0];
        // With v2 enabled, functions the v2 compiler accepts route through
        // the generic path (v2 hook) even when quick code exists; rejected
        // ones keep the quick fast path below.
        if self.v2_mode
            && new_target.is_none()
            && let ObjectKind::Function(JsFunction::User { ast, .. }) = &function.kind
        {
            let v2_ok = crate::v2::exec::compiled(ast).is_ok();
            if v2_ok {
                return self.call_generic(fn_obj, this_val, args, new_target, next);
            }
        }
        if new_target.is_none() && !fn_obj.is_html_dda()
            && function.realm == self.realms.current
            && let ObjectKind::Function(JsFunction::User { ast, closure, extra }) = &function.kind
            && ast.fast_num.is_none() && ast.quick.ready().is_some()
            && !self.envs[closure.0].with_active
            && (ast.strict || this_val.is_nullish() || matches!(this_val, JsVal::Object(_)))
        {
            let ast = Arc::clone(ast);
            let code = ast.quick.ready().unwrap();
            let this = if let Some(lexical) = extra.as_ref().and_then(|e| e.lexical_this.as_ref()) {
                lexical.clone()
            } else if !ast.strict && this_val.is_nullish() {
                JsVal::Object(self.global_obj)
            } else {
                this_val
            };
            let tiny = code.tiny && extra.as_ref().is_none_or(|e| e.home.is_none());
            if let Some(tracker) = &mut self.perf.functions {
                tracker.route(DispatchPath::Bytecode);
            }
            return code.run(self, *closure, &this, args, tiny, next);
        }
        self.call_generic(fn_obj, this_val, args, new_target, next)
    }

    #[inline(never)]
    fn call_generic(
        &mut self,
        fn_obj: ObjId,
        this_val: JsVal,
        args: &[JsVal],
        new_target:Option<ObjId>,
        next:&mut Option<calls::Call>,
    ) -> Result<JsVal, JsVal> {
        if matches!(self.heap[fn_obj.0].kind,ObjectKind::RevokedProxy{..}){return Err(self.revoked())}
        if let ObjectKind::Proxy {target,handler} = self.heap[fn_obj.0].kind {
            if !self.is_callable(target){return Err(self.throw_str("TypeError: proxy is not callable"))}
            if let Some(apply)=self.trap(handler,"apply")? {
                let arguments=self.alloc_array(args.to_vec());
                return self.call_function(apply,JsVal::Object(handler),&[JsVal::Object(target),this_val,JsVal::Object(arguments)])
            }
            *next=Some(calls::Call{function:target,receiver:this_val,args:args.to_vec()});
            return Ok(JsVal::Undefined)
        }
        if fn_obj.is_html_dda() {
            return crate::collections::call_all(self, JsVal::Object(fn_obj), args);
        }
        // Avoid cloning `ObjectKind` / `JsFunction` on every hot native/user call!
        enum DispatchFn {
            Forward(Forward),
            Native { name: &'static str, func: NativeFn },
            Bound { target: ObjId, bound_this: JsVal, bound_args: Vec<JsVal> },
            Wasm { instance: ObjId, index: u32 },
            User { ast: Arc<FunctionAst>, closure: EnvId, lexical_this: Option<JsVal>, home: Option<ObjId> },
        }
        let dispatch = match &self.heap[fn_obj.0].kind {
            ObjectKind::Function(JsFunction::Forward(mode)) => DispatchFn::Forward(*mode),
            ObjectKind::Function(JsFunction::Native { func, name }) => DispatchFn::Native { name, func: *func },
            ObjectKind::Function(JsFunction::Bound(b)) => DispatchFn::Bound {
                target: b.target,
                bound_this: b.bound_this.clone(),
                bound_args: b.bound_args.clone(),
            },
            ObjectKind::Function(JsFunction::WasmExport(w)) => DispatchFn::Wasm {
                instance: w.instance,
                index: w.index,
            },
            ObjectKind::Function(JsFunction::User { ast, closure, extra }) => DispatchFn::User {
                ast: Arc::clone(ast),
                closure: *closure,
                lexical_this: extra.as_ref().and_then(|e| e.lexical_this.clone()),
                home: extra.as_ref().and_then(|e| e.home),
            },
            _ => return Err(self.throw_str("TypeError: Value is not a function")),
        };

        let fn_realm = self.heap[fn_obj.0].realm;
        if self.realms.current != fn_realm
            && !matches!(dispatch, DispatchFn::Bound { .. })
        {
            self.switch_realm(fn_realm);
        }

        match dispatch {
            DispatchFn::Forward(mode)=>{
                *next=Some(self.forward_call(mode,this_val,args)?);
                Ok(JsVal::Undefined)
            }
            DispatchFn::Native { func,name } => {
                if name == "Profiler" && new_target.is_none() {
                    return Err(self.throw_str("TypeError: Profiler requires new"));
                }
                if new_target.is_none() && matches!(name, "VideoDecoder" | "VideoFrame" | "EncodedVideoChunk") {
                    return Err(self.throw_str(format!("TypeError: {name} requires new")));
                }
                if fn_obj==self.regexp_ctor && new_target.is_some(){return patterns::construct(self,args,false)}
                if new_target.is_none()
                    && name.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase())
                    && (crate::temporal::constructor_name(name) || matches!(name,"AsyncDisposableStack"|"DisposableStack"|"Locale"|"Segmenter"|"DisplayNames"|"DurationFormat"|"PluralRules"|"ListFormat"|"RelativeTimeFormat"|"Worker"|"StorageEvent"|"FileSystemObserver"|"Module"|"Instance"|"Memory"|"Table"|"Global"|"Tag"|"Exception"|"Proxy"|"DataView"|"ArrayBuffer"|"SharedArrayBuffer"|"Promise"|"Map"|"Set"|"WeakMap"|"WeakSet"|"Iterator") || matches!(name,"Request"|"Response"|"Headers"|"URLSearchParams"|"FormData"|"XMLHttpRequest"|"ProgressEvent"|"TextEncoder"|"TextDecoder") || crate::streams::constructor(name) || (name!="Array" && name.ends_with("Array") && self.dom_interfaces.contains_key(name))) {
                    return Err(self.throw_str(format!("TypeError: {name} requires new")));
                }
                let receiver = if (new_target.is_some() && matches!(name,"NumberFormat"|"DateTimeFormat")) || (new_target.is_none() && name=="Date") {
                    JsVal::Undefined
                } else { this_val };
                let result = func(self, receiver, args);
                self.reset_canvas_buffers();
                if self.doc.pending_reactions() {
                    crate::components::flush(self);
                }
                result
            }
            DispatchFn::Bound {
                target,
                bound_this,
                mut bound_args,
            } => {
                bound_args.extend_from_slice(args);
                *next=Some(calls::Call{function:target,receiver:bound_this,args:bound_args});
                Ok(JsVal::Undefined)
            }
            DispatchFn::Wasm {instance,index} => wasm::invoke(self,instance,index,args),
            DispatchFn::User {
                ast,
                closure,
                lexical_this,
                home,
            } => {
                if ast.constructor.is_some() && new_target.is_none() {
                    return Err(self.throw_str("TypeError: class constructor requires new"))
                }
                if new_target.is_none()
                    && !ast.is_async
                    && !ast.is_generator
                    && let Some(code) = &ast.fast_num
                    && let Some(value) = crate::fastnum::eval_args(code, args)
                {
                    if let Some(tracker) = &mut self.perf.functions {
                        tracker.route(DispatchPath::Numeric);
                    }
                    return Ok(JsVal::Number(value));
                }
                // Small single-expression functions (getters, callbacks, tiny
                // helpers) avoid environment setup and statement machinery when
                // they cannot observe or mutate local bindings.
                enum TinyBody<'a> {
                    Return(&'a JsExpr),
                    Stmt(&'a JsExpr),
                }
                let tiny = if new_target.is_none()
                    && ast.constructor.is_none()
                    && !ast.is_async
                    && !ast.is_generator
                    && ast.simple_params
                    && home.is_none()
                    && ast.quick.tiny(&ast)
                {
                    match ast.body.as_slice() {
                        [] | [JsStmt::Return(None) | JsStmt::Empty] => return Ok(JsVal::Undefined),
                        [JsStmt::Return(Some(expr))] => Some(TinyBody::Return(expr)),
                        [JsStmt::Expr(expr)] => Some(TinyBody::Stmt(expr)),
                        _ => None,
                    }
                } else {
                    None
                };
                let derived=ast.constructor==Some(ClassConstructor::Derived);
                let is_strict = ast.strict;
                let effective_this = if derived {
                    let receiver=if let JsVal::Object(o)=this_val {Some(o)}else{None};
                    JsVal::Object(self.alloc_obj(None,ObjectKind::DerivedThis(Box::new(DerivedThisData{
                        owner:fn_obj,target:new_target.unwrap(),receiver,instance:None
                    }))))
                } else if let Some(lt) = lexical_this {
                    lt
                } else if !is_strict && this_val.is_nullish() {
                    JsVal::Object(self.global_obj)
                } else if !is_strict && !matches!(this_val, JsVal::Object(_)) {
                    JsVal::Object(self.box_primitive(this_val))
                } else {
                    this_val
                };
                // v2 register bytecode (FERRUM_V2=on): compile eligible
                // functions on first call and execute them on the flat-frame
                // interpreter. Everything the compiler rejects keeps the
                // path below untouched, whole.
                if self.v2_mode
                    && new_target.is_none()
                    && !self.envs[closure.0].with_active
                    && let Some(result) = crate::v2::exec::try_call(
                        self,
                        fn_obj,
                        &ast,
                        closure,
                        effective_this.clone(),
                        args,
                    )
                {
                    return result;
                }
                // The compiler rejects super, private names and dynamic
                // lookup. An ordinary method may use its actual receiver.
                let candidate = new_target.is_none() && !self.envs[closure.0].with_active;
                if candidate && let Some(program) = ast.quick.ready() {
                    if let Some(tracker) = &mut self.perf.functions {
                        tracker.route(DispatchPath::Bytecode);
                    }
                    return program.run(self, closure, &effective_this, args, tiny.is_some(), next);
                }
                // Do not create a timing guard or inspect fallback counters
                // on the already-compiled path.
                let mut probe = None;
                if candidate {
                    quick::Site::request(&ast, self, &mut probe);
                }
                // One enabled-check for the coverage counters and the AST
                // tier: everything below charges steps on the interpreter.
                let _tier = quick::coverage::enter_interpreted_call(|| {
                    if new_target.is_some() {
                        FallbackReason::Constructor
                    } else if !candidate {
                        FallbackReason::DynamicScope
                    } else {
                        ast.quick.reason()
                    }
                });
                if let Some(tracker) = &mut self.perf.functions {
                    let reason = if new_target.is_some() {
                        FallbackReason::Constructor
                    } else if !candidate {
                        FallbackReason::DynamicScope
                    } else {
                        ast.quick.reason()
                    };
                    tracker.route(DispatchPath::Interpreter(reason));
                }
                if let Some(body) = tiny {
                    let expr = match body {
                        TinyBody::Return(expr) | TinyBody::Stmt(expr) => expr,
                    };
                    let result = if ast.params.is_empty() {
                        self.eval_expr(expr, closure, &effective_this)
                    } else {
                        let call_env = self.alloc_temp_env(Some(closure));
                        self.envs[call_env.0].strict = ast.strict;
                        {
                            let bindings = &mut self.envs[call_env.0].bindings;
                            bindings.reserve_small(ast.params.len());
                            for (i, param) in ast.params.iter().enumerate() {
                                if let BindingPattern::Ident(name) = &param.pattern {
                                    let val = args.get(i).cloned().unwrap_or(JsVal::Undefined);
                                    bindings.insert_unique_shaped(
                                        JsString::from(name.as_str()),
                                        EnvEntry {
                                            val,
                                            is_const: false,
                                            readonly_silent: false,
                                            uninitialized: false,
                                            lexical: false,
                                            deletable: false,
                                        },
                                        0,
                                    );
                                }
                            }
                        }
                        let result = self.eval_expr(expr, call_env, &effective_this);
                        self.release_temp_env(call_env);
                        result
                    };
                    return match body {
                        TinyBody::Return(_) => result,
                        TinyBody::Stmt(_) => result.map(|_| JsVal::Undefined),
                    };
                }
                if derived && ast.implicit {
                    // The implicit derived constructor forwards the original
                    // argument list, without calling the array iterator.
                    let JsVal::Object(base)=self.super_base(&effective_this)? else{return Err(self.throw_str("TypeError: base is not a constructor"))};
                    return self.super_construct(&effective_this,base,args)
                }
                let call_env = self.alloc_env(Some(closure), true);
                self.envs[call_env.0].strict=is_strict;
                self.envs[call_env.0].may_eval = !is_strict && ast.source.as_ref().is_none_or(|s| s.may_eval);
                let separate = !ast.simple_params;
                if separate {
                    // Parameter expressions see earlier bindings and a TDZ
                    // for those that have not been initialized yet.
                    for p in &ast.params{self.hoist_var_pattern(&p.pattern,call_env);}
                    self.envs[call_env.0].bindings.for_each_mut(|b| b.uninitialized=true);
                }
                if !ast.is_arrow && ast.source.as_ref().is_some_and(|s|s.needs_target) {
                    self.define_var(call_env,classes::NEW_TARGET,new_target.map_or(JsVal::Undefined,JsVal::Object),VarKind::Const);
                }
                // Simple parameters are appended below without a duplicate
                // lookup. A formal named "arguments" supplies the binding
                // itself, including when captured by a nested arrow.
                if !ast.is_arrow
                    && ast.source.as_ref().is_none_or(|s| s.needs_arguments)
                    && !self.envs[call_env.0].bindings.contains_key("arguments")
                    && !(ast.simple_params && ast.params.iter().any(|param| {
                        matches!(&param.pattern, BindingPattern::Ident(name) if name == "arguments")
                    }))
                {
                    let args_arr = self.arguments_object(fn_obj, &ast, call_env, args);
                    self.define_var(call_env, "arguments", JsVal::Object(args_arr), VarKind::Var);
                }
                if let Some(obj)=home {
                    self.define_var(call_env,classes::HOME,JsVal::Object(obj),VarKind::Const);
                    if derived {self.define_var(call_env,classes::DERIVED,JsVal::Bool(true),VarKind::Const);}
                }
                // Base class fields run before parameter default expressions.
                if ast.constructor==Some(ClassConstructor::Base){
                    self.initialize_instance(fn_obj,&effective_this)?;
                }

                if !separate {
                    // Fast path: bind simple identifier parameters directly into call_env.
                    let bindings = &mut self.envs[call_env.0].bindings;
                    bindings.reserve_small(ast.params.len());
                    for (i, param) in ast.params.iter().enumerate() {
                        if let BindingPattern::Ident(name) = &param.pattern {
                            let val = args.get(i).cloned().unwrap_or(JsVal::Undefined);
                            // simple_params guarantees unique names and an empty
                            // call environment, so skip the duplicate lookup.
                            bindings.insert_unique_shaped(
                                JsString::from(name.as_str()),
                                EnvEntry {
                                    val,
                                    is_const: false,
                                    readonly_silent: false,
                                    uninitialized: false,
                                    lexical: false,
                                    deletable: false,
                                },
                                0,
                            );
                        }
                    }
                } else {
                    self.envs[call_env.0].parameters=true;
                    let binding=self.bind_arguments(&ast, call_env, &effective_this, args);
                    self.envs[call_env.0].parameters=false;
                    if let Err(error)=binding {
                        if ast.is_async && !ast.is_generator {
                            return Ok(JsVal::Object(self.create_promise(PromiseState::Rejected(error))));
                        }
                        return Err(error);
                    }
                }

                let call_env=if separate {
                    // Closures from a default expression must not resolve
                    // to a later var declaration in the function body.
                    let body=self.alloc_env(Some(call_env),true);
                    self.hoist_for_call(&ast, body)?;
                    let [params,vars]=self.envs.get_disjoint_mut([call_env.0,body.0]).unwrap();
                    for (key,entry) in params.bindings.iter(){
                        if let Some(slot)=vars.bindings.get_mut(key) && matches!(slot.val,JsVal::Undefined){
                            slot.val=entry.val.clone();
                        }
                    }
                    body
                }else{
                    self.hoist_for_call(&ast, call_env)?;
                    call_env
                };
                if ast.is_generator || ast.is_async {
                    return coroutine::start(self, &ast, Some(fn_obj), call_env, effective_this);
                }
                self.envs[call_env.0].tail_calls=is_strict && !derived;
                match self.exec_stmt_list(&ast.body, call_env, effective_this.clone())? {
                    StmtFlow::Tail(call)=>{
                        *next=Some(call);
                        Ok(JsVal::Undefined)
                    }
                    StmtFlow::Return(v@JsVal::Object(_))=>Ok(v),
                    StmtFlow::Return(v) if derived && !matches!(v,JsVal::Undefined)=>Err(self.throw_str("TypeError: derived constructor returned a primitive")),
                    _ if derived=>self.resolve_this(&effective_this),
                    StmtFlow::Return(v) => Ok(v),
                    _ => Ok(JsVal::Undefined),
                }
            }
        }
    }

    // --- Statement & Expression Interpreter ---

    fn stmt_needs_block_scope(stmt: &JsStmt) -> bool {
        matches!(
            stmt,
            JsStmt::FuncDecl(_)
                | JsStmt::ClassDecl(_)
                | JsStmt::VarDecl {
                    kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                    ..
                }
        )
    }

    fn exec_stmt_list(
        &mut self,
        stmts: &[JsStmt],
        env: EnvId,
        this_val: JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let result=self.exec_sequence(stmts,env,&this_val);
        disposal::close(self,env,result)
    }

    fn exec_sequence(&mut self,stmts:&[JsStmt],env:EnvId,this_val:&JsVal)->Result<StmtFlow,JsVal>{
        let mut last=None;
        for st in stmts {
            match self.exec_stmt(st, env, this_val)? {
                StmtFlow::Normal(v) => last=Some(v),
                StmtFlow::Empty=>{},
                other => return Ok(other.updated(last)),
            }
        }
        Ok(last.map_or(StmtFlow::Empty, StmtFlow::Normal))
    }

    #[inline]
    pub(crate) fn check_budget(&mut self) -> Result<(), JsVal> {
        if self.step_budget & 1023 == 0 {
            // Coverage sampling rides the already-expensive slow path, so
            // the per-step fast path stays untouched.
            quick::coverage::sample_charge();
            if ferrum_platform::stack_is_low() {
                return Err(self.throw_str("RangeError: Maximum call stack size exceeded"));
            }
            if crate::interrupt::requested() || self.workers.closing() {
                self.step_budget = 0;
                return Err(self.throw_str("AbortError: Script interrupted"));
            }
            crate::profiler::sample(self);
        }
        if self.step_budget == 0 {
            return Err(self.throw_str("RangeError: Script execution budget exceeded"));
        }
        self.step_budget -= 1;
        Ok(())
    }

    #[inline(never)]
    fn exec_var_decl(
        &mut self,
        kind: VarKind,
        decls: &[(BindingPattern, Option<JsExpr>)],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        for (pat, init_opt) in decls {
            if kind == VarKind::Var && init_opt.is_none() {
                // Var bindings are created during declaration instantiation;
                // evaluating an initializer-less declaration has no effect
                // (in particular, it must not recreate a deleted eval binding).
                continue;
            }
            if kind == VarKind::Var && self.envs[env.0].with_active
                && let (BindingPattern::Ident(name), Some(init)) = (pat, init_opt)
            {
                let binding = self.resolve_name_ref(env, name)?;
                let value = self.binding_init(init, pat, env, this_val)?;
                let strict = self.envs[env.0].strict;
                binding.write(self, name, value, strict)?;
                continue;
            }
            let val = match init_opt {
                Some(e) => self.binding_init(e, pat, env, this_val)?,
                None => JsVal::Undefined,
            };
            if let BindingPattern::Ident(name) = pat
                && !kind.resource()
            {
                if kind == VarKind::Var {
                    let mut target = env;
                    while !self.envs[target.0].is_function_scope {
                        if let Some(p) = self.envs[target.0].parent {
                            target = p;
                        } else {
                            break;
                        }
                    }
                    if target != self.global_env
                        && let Some(entry) = self.envs[target.0].bindings.get_mut(name)
                    {
                        entry.val = val;
                        continue;
                    }
                    self.assign_ident(env, name, val)?;
                } else {
                    self.define_var(env, name, val, kind);
                }
                continue;
            }
            let binding = (kind != VarKind::Var).then_some(kind);
            self.bind_pattern(env, pat, val, binding, this_val)?;
        }
        Ok(StmtFlow::Empty)
    }

    #[inline]
    fn resolve_loop_binding(&self, env: EnvId, name: &str) -> Option<LoopBinding> {
        if self.envs[env.0].with_active {
            return None;
        }
        let mut eid = env;
        let mut hops: u8 = 0;
        loop {
            let e = &self.envs[eid.0];
            if e.with_object || self.modules.alias(eid, name) {
                return None;
            }
            if let Some((idx, entry)) = e.bindings.get_with_index(name) {
                if entry.uninitialized {
                    return None;
                }
                if eid == self.global_env {
                    let idx = idx?;
                    return Some(LoopBinding {
                        hops,
                        idx: u16::try_from(idx).ok()?,
                        global: true,
                    });
                }
                let idx = idx?;
                return Some(LoopBinding {
                    hops,
                    idx: u16::try_from(idx).ok()?,
                    global: false,
                });
            }
            if eid == self.global_env {
                return None;
            }
            let parent = e.parent?;
            if hops == u8::MAX {
                return None;
            }
            eid = parent;
            hops += 1;
        }
    }

    #[inline]
    fn cached_loop_slot(&self, env: EnvId, b: LoopBinding, name: &str) -> Option<EnvId> {
        if self.envs[env.0].with_active {
            return None;
        }
        let mut eid = env;
        for _ in 0..b.hops {
            let e = &self.envs[eid.0];
            if e.with_object
                || self.modules.alias(eid, name)
                || e.bindings.get(name).is_some()
            {
                return None;
            }
            eid = e.parent?;
        }
        let e = &self.envs[eid.0];
        if e.with_object || self.modules.alias(eid, name) {
            return None;
        }
        if b.global && eid != self.global_env {
            return None;
        }
        let (key, entry) = e.bindings.small_at(b.idx as usize)?;
        if &**key != name || entry.uninitialized {
            return None;
        }
        Some(eid)
    }

    #[inline]
    fn loop_entry<'a>(&'a self, eid: EnvId, b: LoopBinding, name: &str) -> Option<&'a EnvEntry> {
        let (key, entry) = self.envs[eid.0].bindings.small_at(b.idx as usize)?;
        if &**key != name {
            return None;
        }
        Some(entry)
    }

    fn compile_loop_step(&self, env: EnvId, expr: &JsExpr) -> Option<LoopStep> {
        match expr {
            JsExpr::Update { target, delta, .. } => {
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                let target = self.resolve_loop_binding(env, name)?;
                Some(LoopStep {
                    target,
                    name: name.as_str().into(),
                    delta: *delta,
                    prop_idx: self.loop_step_prop(target, name),
                })
            }
            JsExpr::Assign {
                op, target, value, ..
            } => {
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                let JsExpr::Number(delta) = &**value else {
                    return None;
                };
                let delta = match op {
                    JsAssignOp::Add => *delta,
                    JsAssignOp::Sub => -*delta,
                    _ => return None,
                };
                let target = self.resolve_loop_binding(env, name)?;
                Some(LoopStep {
                    target,
                    name: name.as_str().into(),
                    delta,
                    prop_idx: self.loop_step_prop(target, name),
                })
            }
            _ => None,
        }
    }

    fn loop_step_prop(&self, target: LoopBinding, name: &str) -> u16 {
        if !target.global {
            return u16::MAX;
        }
        self.heap[self.global_obj.0]
            .props
            .small_index(name)
            .filter(|i| *i < u16::MAX as usize)
            .map_or(u16::MAX, |i| i as u16)
    }

    fn compile_for_header(
        &self,
        env: EnvId,
        cond: &JsExpr,
        step: Option<&JsExpr>,
    ) -> Option<Box<LoopHeader>> {
        let JsExpr::Binary(op, lhs, rhs) = cond else {
            return None;
        };
        if !matches!(
            op,
            JsBinOp::Lt
                | JsBinOp::Le
                | JsBinOp::Gt
                | JsBinOp::Ge
                | JsBinOp::Eq
                | JsBinOp::StrictEq
                | JsBinOp::Ne
                | JsBinOp::StrictNe
        ) {
            return None;
        }
        let JsExpr::Ident(lhs_name) = &**lhs else {
            return None;
        };
        let lhs = self.resolve_loop_binding(env, lhs_name)?;
        let rhs = match &**rhs {
            JsExpr::Number(n) => LoopRhs::Const(*n),
            JsExpr::Ident(name) => {
                let binding = self.resolve_loop_binding(env, name)?;
                LoopRhs::Binding(binding, name.as_str().into())
            }
            JsExpr::Member(m) if !m.optional && m.prop == "length" => {
                let JsExpr::Ident(name) = &m.object else {
                    return None;
                };
                let binding = self.resolve_loop_binding(env, name)?;
                LoopRhs::Length(binding, name.as_str().into())
            }
            _ => return None,
        };
        let step = match step {
            Some(expr) => Some(self.compile_loop_step(env, expr)?),
            None => None,
        };
        Some(Box::new(LoopHeader {
            runtime_id: self.runtime_id,
            lhs,
            lhs_name: lhs_name.as_str().into(),
            op: *op,
            rhs,
            step,
        }))
    }

    #[inline]
    fn header_cond(&self, env: EnvId, h: &LoopHeader) -> Option<bool> {
        let le = self.cached_loop_slot(env, h.lhs, &h.lhs_name)?;
        let lv = match &self.loop_entry(le, h.lhs, &h.lhs_name)?.val {
            JsVal::Number(n) => *n,
            _ => return None,
        };
        let rv = match &h.rhs {
            LoopRhs::Const(v) => *v,
            LoopRhs::Binding(b, name) => {
                let re = self.cached_loop_slot(env, *b, name)?;
                match &self.loop_entry(re, *b, name)?.val {
                    JsVal::Number(n) => *n,
                    _ => return None,
                }
            }
            LoopRhs::Length(b, name) => {
                let re = self.cached_loop_slot(env, *b, name)?;
                match &self.loop_entry(re, *b, name)?.val {
                    JsVal::Object(id) => {
                        let o = &self.heap[id.0];
                        match &o.kind {
                            ObjectKind::Array(items) => {
                                items.len().max(o.sparse_len() as usize) as f64
                            }
                            ObjectKind::NodeCollection(c) if o.props.is_empty() => {
                                // Read on each iteration: HTMLCollection is live.
                                c.len(&self.doc) as f64
                            }
                            _ => return None,
                        }
                    }
                    JsVal::Str(s) => s.utf16_len() as f64,
                    _ => return None,
                }
            }
        };
        Some(match h.op {
            JsBinOp::Lt => lv < rv,
            JsBinOp::Le => lv <= rv,
            JsBinOp::Gt => lv > rv,
            JsBinOp::Ge => lv >= rv,
            JsBinOp::Eq | JsBinOp::StrictEq => lv == rv,
            JsBinOp::Ne | JsBinOp::StrictNe => lv != rv,
            _ => return None,
        })
    }

    #[inline]
    fn header_step(&mut self, env: EnvId, h: &LoopHeader) -> bool {
        let Some(st) = &h.step else {
            return true;
        };
        let Some(eid) = self.cached_loop_slot(env, st.target, &st.name) else {
            return false;
        };
        let (next, lexical) = {
            let Some(entry) = self.loop_entry(eid, st.target, &st.name) else {
                return false;
            };
            if entry.uninitialized || entry.is_const || entry.readonly_silent {
                return false;
            }
            let JsVal::Number(n) = &entry.val else {
                return false;
            };
            (JsVal::Number(*n + st.delta), entry.lexical)
        };
        if st.target.global && !lexical {
            if st.prop_idx == u16::MAX {
                return false;
            }
            let writable = match self.heap[self.global_obj.0]
                .props
                .small_at(st.prop_idx as usize)
            {
                Some((key, slot)) => {
                    &**key == &*st.name && !slot.accessor && slot.writable
                }
                None => false,
            };
            if !writable {
                return false;
            }
            if let Some((_, slot)) = self.heap[self.global_obj.0]
                .props
                .small_at_mut(st.prop_idx as usize)
            {
                slot.value = next.clone();
            }
        }
        if let Some((_, entry)) = self.envs[eid.0]
            .bindings
            .small_at_mut(st.target.idx as usize)
        {
            entry.val = next;
            true
        } else {
            false
        }
    }

    #[inline(never)]
    fn exec_for_stmt(
        &mut self,
        for_stmt: &ForStmt,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let ForStmt {
            label,
            init,
            cond,
            step,
            body,
            ic,
        } = for_stmt;
        let init_lexical = init.as_ref().is_some_and(Self::stmt_needs_block_scope);
        let mut scope = if init_lexical {
            self.alloc_env(Some(env), false)
        } else {
            env
        };
        let per_iteration = matches!(
            init.as_ref(),
            Some(JsStmt::VarDecl {
                kind: VarKind::Let,
                ..
            })
        );
        let reuse_env = per_iteration
            && !*ic
                .capture
                .get_or_init(|| for_parts_may_capture(cond.as_ref(), step.as_ref(), body));
        let result = (|| {
            if let Some(st) = init {
                if init_lexical {
                    self.lexical_declarations(std::slice::from_ref(st), scope);
                }
                self.exec_stmt(st, scope, this_val)?;
            }
            if reuse_env {
                // No closure or direct eval can observe per-iteration binding
                // identity, so one environment can serve all iterations.
                let next = self.alloc_env(Some(env), false);
                self.envs[next.0].bindings = self.envs[scope.0].bindings.clone();
                scope = next;
            }
            let mut first = true;
            let mut warm = if ic.hot.is_hot(self.runtime_id) {
                numeric_loop::warm_start(true)
            } else {
                0
            };
            let mut last = JsVal::Undefined;
            loop {
                // Closures created by the initializer see the original
                // environment. Increment and test share the next iteration's.
                if per_iteration && !reuse_env {
                    let next = self.alloc_env(Some(env), false);
                    self.envs[next.0].bindings = self.envs[scope.0].bindings.clone();
                    scope = next;
                }
                let header = ic
                    .header
                    .get()
                    .map(|h| h.as_ref())
                    .filter(|h| h.runtime_id == self.runtime_id);
                if !first && let Some(st) = step {
                    let fast = header.is_some_and(|h| self.header_step(scope, h));
                    if !fast {
                        self.eval_expr(st, scope, this_val)?;
                    }
                }
                first = false;
                let fired = numeric_loop::hot(&mut warm);
                if fired
                    && let Some(c) = cond
                    && self.numeric_loop(scope, c, body, step.as_ref(), this_val, &ic.hot, &mut last, &mut warm)?
                {
                    break;
                }
                if fired
                    && let Some(c) = cond
                    && ic.header.get().is_none()
                    && let Some(h) = self.compile_for_header(scope, c, step.as_ref())
                {
                    let _ = ic.header.set(h);
                }
                let header = ic
                    .header
                    .get()
                    .map(|h| h.as_ref())
                    .filter(|h| h.runtime_id == self.runtime_id);
                let cond_ok = if let Some(c) = cond {
                    match header.and_then(|h| self.header_cond(scope, h)) {
                        Some(v) => v,
                        None => self.eval_expr(c, scope, this_val)?.to_bool(),
                    }
                } else {
                    true
                };
                if !cond_ok {
                    break;
                }
                match self
                    .exec_stmt(body, scope, this_val)?
                    .loop_value(label.as_ref(), &mut last)
                {
                    Ok(false) => {}
                    Ok(true) => break,
                    Err(outer) => return Ok(outer),
                }
            }
            Ok(StmtFlow::Normal(last))
        })();
        if init_lexical { disposal::close(self, scope, result) } else { result }
    }

    #[inline(never)]
    fn exec_for_in_of(
        &mut self,
        label: &Option<String>,
        is_of: bool,
        var_kind: Option<VarKind>,
        pattern: &BindingPattern,
        iterable: &JsExpr,
        body: &JsStmt,
        ic: &LoopIc,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let lexical = matches!(
            var_kind,
            Some(VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing)
        );
        let head = if lexical {
            let scope = self.alloc_temp_env(Some(env));
            self.predeclare(pattern, scope);
            scope
        } else {
            env
        };
        let target = self.eval_expr(iterable, head, this_val)?;
        let mut iter = if is_of {
            Some(iteration::Record::get(self, &target)?)
        } else {
            None
        };
        let mut names = if is_of {
            None
        } else {
            Some(iteration::Properties::open(self, &target)?)
        };
        let reusable = lexical
            && matches!(var_kind, Some(VarKind::Let | VarKind::Const))
            && matches!(pattern, BindingPattern::Ident(_))
            && !*ic
                .capture
                .get_or_init(|| for_parts_may_capture(None, Some(iterable), body));
        let mut shared_env = if reusable {
            let e = self.alloc_temp_env(Some(env));
            if is_of {
                self.envs[e.0].tail_calls = false;
            }
            Some(e)
        } else {
            None
        };
        let mut last = JsVal::Undefined;
        loop {
            let item = if let Some(it) = &mut iter {
                let Some(v) = it.step(self, true)? else {
                    break;
                };
                v
            } else {
                let Some(key) = names.as_mut().unwrap().next(self)? else {
                    break;
                };
                key
            };
            let binding = var_kind.filter(|k| *k != VarKind::Var);
            let simple = if let BindingPattern::Ident(name) = pattern
                && matches!(binding, None | Some(VarKind::Let | VarKind::Const))
            {
                Some(name.as_str())
            } else {
                None
            };
            let iter_env = if let Some(e) = shared_env {
                if simple.is_none() {
                    self.predeclare(pattern, e);
                }
                e
            } else if lexical {
                let e = self.alloc_temp_env(Some(env));
                if is_of {
                    self.envs[e.0].tail_calls = false;
                }
                if simple.is_none() {
                    self.predeclare(pattern, e);
                }
                e
            } else {
                env
            };
            let bound = if let Some(name) = simple {
                if let Some(kind) = binding {
                    self.define_var(iter_env, name, item, kind);
                    Ok(())
                } else {
                    self.assign_ident_cached(pattern as *const BindingPattern as usize, iter_env, name, item)
                }
            } else {
                self.bind_pattern(iter_env, pattern, item, binding, this_val)
            };
            let step = bound.and_then(|()| self.exec_stmt(body, iter_env, this_val));
            let step = if lexical { disposal::close(self, iter_env, step) } else { step };
            if shared_env.is_none() && lexical {
                self.release_temp_env(iter_env);
            }
            let next = match step {
                Ok(StmtFlow::Normal(v)) => {
                    last = v;
                    continue;
                }
                Ok(StmtFlow::Empty) => continue,
                Ok(StmtFlow::Continue(ref l, v))
                    if l.is_none() || l.as_ref() == label.as_ref() =>
                {
                    if let Some(v) = v {
                        last = v
                    }
                    continue;
                }
                other => other,
            };
            let flow = if let Some(it) = &mut iter {
                it.finish(self, next)?
            } else {
                next?
            };
            match flow.loop_value(label.as_ref(), &mut last) {
                Ok(false) => {}
                Ok(true) => break,
                Err(outer) => return Ok(outer),
            }
        }
        if let Some(e) = shared_env.take() {
            self.release_temp_env(e);
        }
        if lexical && head.0 != env.0 {
            self.release_temp_env(head);
        }
        Ok(StmtFlow::Normal(last))
    }

    #[inline(never)]
    fn exec_switch(
        &mut self,
        discriminant: &JsExpr,
        cases: &[(Option<JsExpr>, Vec<JsStmt>)],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let disc = self.eval_expr(discriminant, env, this_val)?;
        let sw_env = self.alloc_env(Some(env), false);
        for (_, body) in cases {
            self.block_declarations(body, sw_env);
        }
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

        let mut last = JsVal::Undefined;
        if let Some(start_idx) = matched_idx.or(default_idx) {
            for (_, stmts) in &cases[start_idx..] {
                match self.exec_stmt_list(stmts, sw_env, this_val.clone())? {
                    StmtFlow::Normal(v) => last = v,
                    StmtFlow::Empty => {}
                    StmtFlow::Break(None, v) => {
                        if let Some(v) = v {
                            last = v
                        }
                        break;
                    }
                    other => return Ok(other.updated(Some(last))),
                }
            }
        }
        Ok(StmtFlow::Normal(last))
    }

    #[inline(never)]
    fn exec_try(
        &mut self,
        try_block: &[JsStmt],
        catch_param: &Option<Box<BindingPattern>>,
        catch_block: &Option<Vec<JsStmt>>,
        finally_block: &Option<Vec<JsStmt>>,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        let try_needs_env = try_block.iter().any(Self::stmt_needs_block_scope);
        let mut outcome = if try_needs_env {
            let try_env = self.alloc_env(Some(env), false);
            self.envs[try_env.0].tail_calls = false;
            self.block_declarations(try_block, try_env);
            self.exec_stmt_list(try_block, try_env, this_val.clone())
        } else {
            // No lexical declarations: run in the surrounding scope, but keep
            // returns from tail-calling past this try's handlers.
            let tail = self.envs[env.0].tail_calls;
            if tail {
                self.envs[env.0].tail_calls = false;
            }
            let result = self.exec_sequence(try_block, env, this_val);
            if tail {
                self.envs[env.0].tail_calls = true;
            }
            result
        };

        if let Err(err_val) = outcome {
            if let Some(cb) = catch_block {
                // An exhausted step budget throws before the handler's
                // first statement; hand the handler one bounded budget so
                // recovery code runs once (see grant_catch_grace).
                self.grant_catch_grace();
                let catch_scope = match catch_param {
                    Some(pat) => {
                        let catch_env = self.alloc_env(Some(env), false);
                        if finally_block.is_some() {
                            self.envs[catch_env.0].tail_calls = false;
                        }
                        self.envs[catch_env.0].catch_parameter = true;
                        if let BindingPattern::Ident(name) = &**pat {
                            // Simple identifier parameter: bind once instead
                            // of predeclare (TDZ) followed by bind_pattern.
                            self.envs[catch_env.0].bindings.insert_unique_shaped(
                                JsString::from(name.as_str()),
                                EnvEntry {
                                    val: err_val,
                                    is_const: false,
                                    readonly_silent: false,
                                    uninitialized: false,
                                    lexical: true,
                                    deletable: false,
                                },
                                0,
                            );
                            Ok(catch_env)
                        } else {
                            self.predeclare(pat, catch_env);
                            match self.bind_pattern(
                                catch_env,
                                pat,
                                err_val,
                                Some(VarKind::Let),
                                this_val,
                            ) {
                                Ok(()) => Ok(catch_env),
                                Err(err) => Err(err),
                            }
                        }
                    }
                    None => Ok(env),
                };
                outcome = catch_scope.and_then(|base_scope| {
                    if cb.iter().any(Self::stmt_needs_block_scope) {
                        let inner = self.alloc_env(Some(base_scope), false);
                        if finally_block.is_some() {
                            self.envs[inner.0].tail_calls = false;
                        }
                        self.block_declarations(cb, inner);
                        self.exec_stmt_list(cb, inner, this_val.clone())
                    } else {
                        let disable_tail = base_scope == env
                            && finally_block.is_some()
                            && self.envs[env.0].tail_calls;
                        if disable_tail {
                            self.envs[env.0].tail_calls = false;
                        }
                        let result = self.exec_sequence(cb, base_scope, this_val);
                        if disable_tail {
                            self.envs[env.0].tail_calls = true;
                        }
                        result
                    }
                });
            } else {
                outcome = Err(err_val);
            }
        }

        if let Some(fb) = finally_block {
            self.grant_catch_grace();
            let result = if fb.iter().any(Self::stmt_needs_block_scope) {
                let fin_env = self.alloc_env(Some(env), false);
                self.block_declarations(fb, fin_env);
                self.exec_stmt_list(fb, fin_env, this_val.clone())
            } else {
                self.exec_sequence(fb, env, this_val)
            };
            match result {
                Ok(StmtFlow::Normal(_) | StmtFlow::Empty) => {}
                override_flow => return override_flow.map(StmtFlow::statement),
            }
        }
        outcome.map(StmtFlow::statement)
    }

    fn exec_stmt(
        &mut self,
        stmt: &JsStmt,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<StmtFlow, JsVal> {
        self.check_budget()?;
        match stmt {
            JsStmt::Empty | JsStmt::Strict => Ok(StmtFlow::Empty),
            JsStmt::With(w) => {
                let value = self.eval_expr(&w.0, env, this_val)?;
                let with_env = self.with_env(env, value)?;
                self.exec_stmt(&w.1, with_env, this_val)
                    .map(StmtFlow::statement)
            }
            JsStmt::Block(list) => {
                if list.iter().any(Self::stmt_needs_block_scope) {
                    let block_env = self.alloc_temp_env(Some(env));
                    self.block_declarations(list, block_env);
                    let result = self.exec_stmt_list(list, block_env, this_val.clone());
                    self.release_temp_env(block_env);
                    result
                } else {
                    // Plain `{ ... }` blocks without lexical declarations need
                    // no environment; avoiding allocation dominates hot loops.
                    self.exec_sequence(list, env, this_val)
                }
            }
            JsStmt::Labeled(lbl, inner) => match self.exec_stmt(inner, env, this_val)? {
                StmtFlow::Break(Some(ref l), v) if l == lbl => {
                    Ok(v.map_or(StmtFlow::Empty, StmtFlow::Normal))
                }
                other => Ok(other),
            },
            JsStmt::VarDecl { kind, decls } => self.exec_var_decl(*kind, decls, env, this_val),
            JsStmt::FuncDecl(ast) => {
                self.publish_block_function(ast, env);
                Ok(StmtFlow::Empty)
            }
            JsStmt::ClassDecl(c) => {
                let cls_val = self.eval_expr(&c.expr, env, this_val)?;
                self.define_var(env, &c.name, cls_val, VarKind::Let);
                Ok(StmtFlow::Empty)
            }
            JsStmt::Expr(e) => {
                let v = self.eval_expr(e, env, this_val)?;
                Ok(StmtFlow::Normal(v))
            }
            JsStmt::If(if_stmt) => {
                let mut cur_cond = &if_stmt.cond;
                let mut cur_then = &if_stmt.then_branch;
                let mut cur_else = if_stmt.else_branch.as_ref();
                loop {
                    if self.eval_expr(cur_cond, env, this_val)?.to_bool() {
                        return self
                            .exec_stmt(cur_then, env, this_val)
                            .map(StmtFlow::statement);
                    }
                    let Some(eb) = cur_else else {
                        return Ok(StmtFlow::Normal(JsVal::Undefined));
                    };
                    if let JsStmt::If(if2) = eb {
                        self.check_budget()?;
                        cur_cond = &if2.cond;
                        cur_then = &if2.then_branch;
                        cur_else = if2.else_branch.as_ref();
                        continue;
                    }
                    return self.exec_stmt(eb, env, this_val).map(StmtFlow::statement);
                }
            }
            JsStmt::While(w) => {
                let mut last = JsVal::Undefined;
                let mut warm = if w.hot.is_hot(self.runtime_id) {
                    numeric_loop::warm_start(true)
                } else {
                    0
                };
                loop {
                    if numeric_loop::hot(&mut warm)
                        && self.numeric_loop(env, &w.cond, &w.body, None, this_val, &w.hot, &mut last, &mut warm)?
                    {
                        break;
                    }
                    if !self.eval_expr(&w.cond, env, this_val)?.to_bool() {
                        break;
                    }
                    match self
                        .exec_stmt(&w.body, env, this_val)?
                        .loop_value(w.label.as_ref(), &mut last)
                    {
                        Ok(false) => {}
                        Ok(true) => break,
                        Err(outer) => return Ok(outer),
                    }
                }
                Ok(StmtFlow::Normal(last))
            }
            JsStmt::DoWhile(d) => {
                let mut last = JsVal::Undefined;
                loop {
                    match self
                        .exec_stmt(&d.body, env, this_val)?
                        .loop_value(d.label.as_ref(), &mut last)
                    {
                        Ok(false) => {}
                        Ok(true) => break,
                        Err(outer) => return Ok(outer),
                    }
                    if !self.eval_expr(&d.cond, env, this_val)?.to_bool() {
                        break;
                    }
                }
                Ok(StmtFlow::Normal(last))
            }
            JsStmt::For(f) => self.exec_for_stmt(f, env, this_val),
            JsStmt::ForInOf(f) => self.exec_for_in_of(
                &f.label,
                f.is_of,
                f.var_kind,
                &f.pattern,
                &f.iterable,
                &f.body,
                &f.ic,
                env,
                this_val,
            ),
            JsStmt::Switch(sw) => self.exec_switch(&sw.discriminant, &sw.cases, env, this_val),
            JsStmt::Return(opt_e) => {
                if let Some(expr) = opt_e
                    && self.envs[env.0].tail_calls
                {
                    return self.return_expr(expr, env, this_val);
                }
                let v = match opt_e {
                    Some(e) => self.eval_expr(e, env, this_val)?,
                    None => JsVal::Undefined,
                };
                Ok(StmtFlow::Return(v))
            }
            JsStmt::Break(l) => Ok(StmtFlow::Break(l.clone(), None)),
            JsStmt::Continue(l) => Ok(StmtFlow::Continue(l.clone(), None)),
            JsStmt::Throw(e) => {
                let err = self.eval_expr(e, env, this_val)?;
                Err(err)
            }
            JsStmt::Try(tr) => self.exec_try(
                &tr.try_block,
                &tr.catch_param,
                &tr.catch_block,
                &tr.finally_block,
                env,
                this_val,
            ),
        }
    }

    #[inline(never)]
    fn eval_template_expr(
        &mut self,
        parts: &[JsString],
        exprs: &[JsExpr],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let mut out = JsString::from("");
        for (i, part) in parts.iter().enumerate() {
            if out.len().saturating_add(part.len()) > MAX_CONCAT {
                return Err(self.throw_str("RangeError: string too long"));
            }
            out.append_js(part);
            if let Some(e) = exprs.get(i) {
                let v = self.eval_expr(e, env, this_val)?;
                let text = self.checked_text(&v)?;
                if out.len().saturating_add(text.len()) > MAX_CONCAT {
                    return Err(self.throw_str("RangeError: string too long"));
                }
                out.append_js(&text);
            }
        }
        Ok(JsVal::Str(out))
    }

    #[inline(never)]
    fn eval_array_literal(
        &mut self,
        elems: &[ArrayElem],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        // Small all-number literals (the common helper shape) build the compact
        // inline payload directly and avoid a temporary element vector.
        if elems.len() <= 4 {
            let mut nums = [0.0f64; 4];
            let mut len = 0usize;
            let mut holes: Vec<usize> = Vec::new();
            let mut values: Option<Vec<JsVal>> = None;
            for el in elems {
                match el {
                    ArrayElem::Hole => {
                        let vals = values.get_or_insert_with(|| {
                            let mut v = Vec::with_capacity(elems.len());
                            v.extend(nums[..len].iter().map(|&n| JsVal::Number(n)));
                            v
                        });
                        holes.push(vals.len());
                        vals.push(JsVal::Undefined);
                        len = vals.len();
                    }
                    ArrayElem::Single(e) => {
                        let value = self.eval_expr(e, env, this_val)?;
                        if let Some(vals) = &mut values {
                            vals.push(value);
                            len = vals.len();
                        } else {
                            match value {
                                JsVal::Number(n) => {
                                    nums[len] = n;
                                    len += 1;
                                }
                                other => {
                                    let mut vals = Vec::with_capacity(elems.len());
                                    vals.extend(nums[..len].iter().map(|&n| JsVal::Number(n)));
                                    vals.push(other);
                                    len = vals.len();
                                    values = Some(vals);
                                }
                            }
                        }
                    }
                    ArrayElem::Spread(e) => {
                        let value = self.eval_expr(e, env, this_val)?;
                        let spread = self.collect_iterated(&value)?;
                        let vals = values.get_or_insert_with(|| {
                            let mut v = Vec::with_capacity(elems.len());
                            v.extend(nums[..len].iter().map(|&n| JsVal::Number(n)));
                            v
                        });
                        vals.extend(spread);
                        len = vals.len();
                    }
                }
            }
            let arr_id = if let Some(vals) = values {
                self.alloc_array(vals)
            } else {
                let payload = ArrayPayload::from_numbers_slice(&nums[..len]);
                self.alloc_obj(Some(self.array_proto), ObjectKind::Array(payload))
            };
            if !holes.is_empty() {
                self.heap[arr_id.0].set_array_holes(holes);
            }
            return Ok(JsVal::Object(arr_id));
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(elems.len()).is_err() {
            return Err(self.throw_str("RangeError: array allocation failed"));
        }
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
                    out.extend(self.collect_iterated(&v)?);
                }
            }
        }
        let arr_id = self.alloc_array(out);
        self.heap[arr_id.0].set_array_holes(holes);
        Ok(JsVal::Object(arr_id))
    }

    #[inline(never)]
    fn eval_object_literal(
        &mut self,
        props: &[PropDef],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let obj = self.alloc_plain_obj();
        if !matches!(props.first(), Some(PropDef::Spread(_))) {
            self.heap[obj.0].props.reserve_small(props.len());
        }
        if self.fill_static_literal(obj, props, env, this_val)? {
            return Ok(JsVal::Object(obj));
        }
        for p in props {
            match p {
                PropDef::Prototype(expr) => {
                    match self.eval_expr(expr, env, this_val)? {
                        JsVal::Object(proto) => self.heap[obj.0].set_proto(Some(proto)),
                        JsVal::Null => self.heap[obj.0].set_proto(None),
                        _ => {}
                    }
                    self.heap[obj.0].invalidate_shape();
                }
                PropDef::Spread(se) => {
                    let sv = self.eval_expr(se, env, this_val)?;
                    self.copy_data_properties(obj, &sv, None)?;
                }
                PropDef::KeyVal { key, val, kind } => {
                    let computed;
                    let kstr = match key {
                        PropKey::Static(k) if k.starts_with("@@") || k.starts_with('\0') => {
                            computed = symbols::encode_name(JsString::from(k.as_str()));
                            &*computed
                        }
                        PropKey::Static(k) => k.as_str(),
                        PropKey::Computed(ke) => {
                            let kv = self.eval_expr(ke, env, this_val)?;
                            computed = self.property_key(kv)?;
                            &*computed
                        }
                    };
                    let v = if let JsExpr::Function(ast) = val
                        && ast.is_method
                    {
                        let v = self.instantiate_user_fn(ast.clone(), env, None, Some(obj));
                        if ast.name.is_none()
                            && let JsVal::Object(f) = v
                        {
                            self.name_function(f, kstr, *kind);
                        }
                        v
                    } else {
                        self.named_init(val, kstr, env, this_val)?
                    };
                    match kind {
                        MethodKind::Method => self.set_prop_raw(obj, kstr, v),
                        MethodKind::Getter | MethodKind::Setter => {
                            if let JsVal::Object(fn_id) = v {
                                self.name_function(fn_id, kstr, *kind);
                                self.heap[obj.0].accessor(
                                    kstr,
                                    fn_id,
                                    matches!(kind, MethodKind::Getter),
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(JsVal::Object(obj))
    }

    #[inline(never)]
    fn eval_new_expr(
        &mut self,
        callee: &JsExpr,
        args: &[ArrayElem],
        new_pos: u32,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let ctor_val = self.eval_expr(callee, env, this_val)?;
        let arg_vals = self.eval_arg_list(args, env, this_val)?;
        self.set_frame_pos(new_pos);
        let hint_fn = |expr: &JsExpr| -> String {
            let e = match expr {
                JsExpr::Sequence(list) => list.last().unwrap_or(expr),
                other => other,
            };
            match e {
                JsExpr::Ident(n) => n.as_str().to_owned(),
                JsExpr::Member(m) => format!(".{}", m.prop),
                JsExpr::Index { .. } => String::from("[index]"),
                _ => format!("{e:?}").chars().take(60).collect(),
            }
        };
        let JsVal::Object(ctor_id) = ctor_val else {
            self.recycle_args(arg_vals);
            return Err(self.throw_str(format!(
                "TypeError: {} is not a constructor",
                hint_fn(callee)
            )));
        };
        if !matches!(
            self.heap[ctor_id.0].kind,
            ObjectKind::Function(_) | ObjectKind::Proxy { .. }
        ) {
            self.recycle_args(arg_vals);
            return Err(self.throw_str(format!(
                "TypeError: {} is not a constructor",
                hint_fn(callee)
            )));
        }
        let result = self.construct_object(ctor_id, &arg_vals);
        self.recycle_args(arg_vals);
        result
    }

    #[inline(never)]
    fn eval_delete_expr(
        &mut self,
        target: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        match target {
            JsExpr::Ident(name) => return self.delete_identifier(env, name),
            expr if classes::special(expr) => {
                self.access(expr, env, this_val)?;
                return Err(self.throw_str("ReferenceError: cannot delete a super property"));
            }
            JsExpr::OptionalChain(chain) => {
                if let Some((JsVal::Bool(result), _)) =
                    self.eval_chain(chain, env, this_val, true)?
                {
                    return Ok(JsVal::Bool(result));
                }
            }
            JsExpr::Member(m) => {
                let obj = self.eval_expr(&m.object, env, this_val)?;
                if obj.is_nullish() {
                    return Err(self.throw_str("TypeError: Cannot convert undefined or null to object"));
                }
                let obj = array::species::receiver(self, obj)?;
                if let JsVal::Object(oid) = obj {
                    return self.delete_reference(env, oid, &m.prop);
                }
            }
            JsExpr::Index { object, index, .. } => {
                let obj = self.eval_expr(object, env, this_val)?;
                let idx = self.eval_expr(index, env, this_val)?;
                if obj.is_nullish() {
                    return Err(self.throw_str("TypeError: Cannot convert undefined or null to object"));
                }
                let k = self.reference_key(&obj, idx, true)?;
                let obj = array::species::receiver(self, obj)?;
                if let JsVal::Object(oid) = obj {
                    return self.delete_reference(env, oid, &k);
                }
            }
            _ => {
                self.eval_expr(target, env, this_val)?;
            }
        }
        Ok(JsVal::Bool(true))
    }

    #[inline(never)]
    fn eval_update_expr(
        &mut self,
        target: &JsExpr,
        delta: f64,
        prefix: bool,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let (old_v, new_v) = match target {
            expr if classes::special(expr) => {
                let access = self.access(expr, env, this_val)?;
                let v = self.read_access(&access)?;
                let (old, next) = self.increment(&v, delta)?;
                self.write_access(&access, next.clone())?;
                (old, next)
            }
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                let strict = self.envs[env.0].strict;
                let binding = self.name_ref(env, name, target)?;
                let old = binding.read(self, name, strict)?;
                let (old, next) = self.increment(&old, delta)?;
                binding.write(self, name, next.clone(), strict)?;
                (old, next)
            }
            JsExpr::Member(m) => {
                let obj = self.eval_expr(&m.object, env, this_val)?;
                let old = self.get_member_ic(&obj, &m.prop, &m.ic)?;
                let (old, next) = self.increment(&old, delta)?;
                self.set_member_ic(&obj, &m.prop, next.clone(), self.envs[env.0].strict, &m.ic)?;
                (old, next)
            }
            JsExpr::Index { object, index, .. } => {
                let obj = self.eval_expr(object, env, this_val)?;
                let idx = self.eval_expr(index, env, this_val)?;
                let k = self.reference_key(&obj, idx, false)?;
                let old = self.get_prop(&obj, &k)?;
                let (old, next) = self.increment(&old, delta)?;
                self.write_property(&obj, &k, next.clone(), true, self.envs[env.0].strict)?;
                (old, next)
            }
            JsExpr::Call(_) => {
                self.eval_expr(target, env, this_val)?;
                return Err(self.throw_str("ReferenceError: invalid update target"));
            }
            _ => return Err(self.throw_str("SyntaxError: Invalid update target")),
        };
        Ok(if prefix { new_v } else { old_v })
    }

    #[inline]
    fn is_deep_postfix(expr: &JsExpr) -> bool {
        fn inner(e: &JsExpr) -> Option<&JsExpr> {
            match e {
                JsExpr::Member(m) if !matches!(m.object, JsExpr::Super) => Some(&m.object),
                JsExpr::Index { object, .. } if !matches!(**object, JsExpr::Super) => Some(object),
                JsExpr::Call(c) if !matches!(c.callee, JsExpr::Super) => Some(&c.callee),
                _ => None,
            }
        }
        // Iterative evaluation only exists to bound Rust stack growth on
        // absurdly deep chains. Ordinary member/call chains of a few levels
        // are much faster and allocation-free on the recursive path.
        const LIMIT: usize = 20;
        let mut cur = expr;
        for _ in 0..LIMIT {
            match inner(cur) {
                Some(next) => cur = next,
                None => return false,
            }
        }
        true
    }

    /// Iteratively evaluates arbitrarily long left-leaning member/index/call chains
    /// (`a.b.c().d[e]...`) in O(1) Rust stack space.
    #[inline(never)]
    fn eval_postfix_chain(
        &mut self,
        root: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let mut spine: Vec<&JsExpr> = Vec::with_capacity(16);
        let mut cur = root;
        loop {
            match cur {
                JsExpr::Member(m)
                    if !matches!(m.object, JsExpr::Super) && !m.prop.starts_with('#') =>
                {
                    spine.push(cur);
                    cur = &m.object;
                }
                JsExpr::Index { object, .. } if !matches!(**object, JsExpr::Super) => {
                    spine.push(cur);
                    cur = object;
                }
                JsExpr::Call(c)
                    if !matches!(c.callee, JsExpr::Super)
                        && !matches!(&c.callee, JsExpr::Ident(s) if s == "eval")
                        && !matches!(&c.callee, JsExpr::OptionalChain(_))
                        && !classes::special(&c.callee) =>
                {
                    spine.push(cur);
                    cur = &c.callee;
                }
                _ => break,
            }
        }

        let (mut val, mut receiver) = match cur {
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                let mut base = None;
                let v = self.lookup_receiver_impl(env, name, &mut base, false, Some(cur as *const JsExpr as usize))?;
                (v, base.map_or(JsVal::Undefined, JsVal::Object))
            }
            _ => (self.eval_expr(cur, env, this_val)?, JsVal::Undefined),
        };

        for step in spine.into_iter().rev() {
            self.check_budget()?;
            match step {
                JsExpr::Member(m) => {
                    if m.optional && val.is_nullish() {
                        val = JsVal::Undefined;
                        receiver = JsVal::Undefined;
                    } else {
                        self.set_frame_pos(m.pos);
                        let next = self.get_member_ic(&val, &m.prop, &m.ic)?;
                        receiver = val;
                        val = next;
                    }
                }
                JsExpr::Index {
                    index,
                    optional,
                    pos,
                    ..
                } => {
                    if *optional && val.is_nullish() {
                        val = JsVal::Undefined;
                        receiver = JsVal::Undefined;
                    } else {
                        let idx = self.eval_expr(index, env, this_val)?;
                        self.set_frame_pos(*pos);
                        let next = self.get_computed(&val, idx)?;
                        receiver = val;
                        val = next;
                    }
                }
                JsExpr::Call(c) => {
                    if c.optional && val.is_nullish() {
                        val = JsVal::Undefined;
                        receiver = JsVal::Undefined;
                    } else {
                        let arg_vals = self.eval_arg_list(&c.args, env, this_val)?;
                        self.set_frame_pos(c.pos);
                        let JsVal::Object(function) = val else {
                            self.recycle_args(arg_vals);
                            return Err(self.throw_str(format!(
                                "TypeError: {} is not a function",
                                match &c.callee {
                                    JsExpr::Ident(n) => n.as_str(),
                                    JsExpr::Member(m) => m.prop.as_str(),
                                    _ => "<expr>",
                                }
                            )));
                        };
                        if !self.is_callable(function) {
                            self.recycle_args(arg_vals);
                            return Err(self.throw_str("TypeError: Value is not a function"));
                        }
                        let res = self.call_function(function, receiver, &arg_vals);
                        self.recycle_args(arg_vals);
                        val = res?;
                        receiver = JsVal::Undefined;
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(val)
    }

    /// Iteratively evaluates arbitrarily deep binary/logical chains (`1+1+...`,
    /// `0||0||...`, `a&&b&&...`, `2**1**1**...`) in O(1) Rust stack.
    #[inline(never)]
    fn eval_binary_chain(
        &mut self,
        root: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        // Right-leaning exponentiation chain `a ** (b ** (c ** ...))`
        if let JsExpr::Binary(JsBinOp::Pow, _, r) = root
            && matches!(&**r, JsExpr::Binary(JsBinOp::Pow, ..))
        {
            let mut vals = Vec::new();
            let mut cur = root;
            while let JsExpr::Binary(JsBinOp::Pow, l, r2) = cur {
                self.check_budget()?;
                vals.push(self.eval_expr(l, env, this_val)?);
                cur = r2;
            }
            let mut acc = self.eval_expr(cur, env, this_val)?;
            while let Some(lv) = vals.pop() {
                acc = self.eval_bin_op(JsBinOp::Pow, lv, acc)?;
            }
            return Ok(acc);
        }

        // Unwind left spine: (((e0 op1 e1) op2 e2) ... opn en). Binary
        // conditions are evaluated constantly by minified scripts, so use
        // an uninitialized inline stack instead of zeroing a large Option
        // array on every expression.
        let mut inline: [std::mem::MaybeUninit<(JsBinOp, &JsExpr)>; 16] =
            [const { std::mem::MaybeUninit::uninit() }; 16];
        let mut inline_len = 0usize;
        let mut spill: Option<Vec<(JsBinOp, &JsExpr)>> = None;
        let mut cur = root;
        while let JsExpr::Binary(op, l, r) = cur {
            if let Some(v) = &mut spill {
                v.push((*op, r));
            } else if inline_len < inline.len() {
                inline[inline_len].write((*op, r));
                inline_len += 1;
            } else {
                let mut v = Vec::with_capacity(64);
                for item in &inline {
                    v.push(unsafe { item.assume_init() });
                }
                v.push((*op, r));
                spill = Some(v);
            }
            cur = l;
        }
        let mut acc = self.eval_expr(cur, env, this_val)?;
        if let Some(spine) = spill {
            for (op, r) in spine.into_iter().rev() {
                self.check_budget()?;
                match op {
                    JsBinOp::And => if acc.to_bool() { acc = self.eval_expr(r, env, this_val)?; },
                    JsBinOp::Or => if !acc.to_bool() { acc = self.eval_expr(r, env, this_val)?; },
                    JsBinOp::Nullish => if acc.is_nullish() { acc = self.eval_expr(r, env, this_val)?; },
                    _ => { let rv = self.eval_expr(r, env, this_val)?; acc = self.eval_bin_op(op, acc, rv)?; }
                }
            }
        } else {
            for idx in (0..inline_len).rev() {
                let (op, r) = unsafe { inline[idx].assume_init() };
                self.check_budget()?;
                match op {
                    JsBinOp::And => if acc.to_bool() { acc = self.eval_expr(r, env, this_val)?; },
                    JsBinOp::Or => if !acc.to_bool() { acc = self.eval_expr(r, env, this_val)?; },
                    JsBinOp::Nullish => if acc.is_nullish() { acc = self.eval_expr(r, env, this_val)?; },
                    _ => { let rv = self.eval_expr(r, env, this_val)?; acc = self.eval_bin_op(op, acc, rv)?; }
                }
            }
        }
        Ok(acc)
    }

    #[inline(never)]
    fn eval_unary_chain(
        &mut self,
        root: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        let mut inline: [std::mem::MaybeUninit<JsUnaryOp>; 8] =
            [const { std::mem::MaybeUninit::uninit() }; 8];
        let mut inline_len = 0usize;
        let mut spill: Option<Vec<JsUnaryOp>> = None;
        let mut cur = root;
        while let JsExpr::Unary(op, inner) = cur {
            if *op == JsUnaryOp::Typeof && let JsExpr::Ident(name) = &**inner {
                let value = self.lookup_receiver(env, name, &mut None, true)?;
                let mut acc = JsVal::str(value.typeof_str(&self.heap));
                if let Some(ops) = spill {
                    for uop in ops.into_iter().rev() {
                        acc = match uop {
                            JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot => {
                                self.numeric_unary(uop, &acc)?
                            }
                            JsUnaryOp::Not => JsVal::Bool(!acc.to_bool()),
                            JsUnaryOp::Typeof => JsVal::str(acc.typeof_str(&self.heap)),
                            JsUnaryOp::Void => JsVal::Undefined,
                        };
                    }
                }
                for idx in (0..inline_len).rev() {
                    let uop = unsafe { inline[idx].assume_init() };
                    acc = match uop {
                        JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot => {
                            self.numeric_unary(uop, &acc)?
                        }
                        JsUnaryOp::Not => JsVal::Bool(!acc.to_bool()),
                        JsUnaryOp::Typeof => JsVal::str(acc.typeof_str(&self.heap)),
                        JsUnaryOp::Void => JsVal::Undefined,
                    };
                }
                return Ok(acc);
            }
            if let Some(ops) = &mut spill {
                ops.push(*op);
            } else if inline_len < inline.len() {
                inline[inline_len].write(*op);
                inline_len += 1;
            } else {
                let mut ops = Vec::with_capacity(16);
                for item in &inline {
                    ops.push(unsafe { item.assume_init() });
                }
                ops.push(*op);
                spill = Some(ops);
            }
            cur = inner;
        }
        let mut acc = self.eval_expr(cur, env, this_val)?;
        if let Some(ops) = spill {
            for uop in ops.into_iter().rev() {
                self.check_budget()?;
                acc = match uop {
                    JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot => {
                        self.numeric_unary(uop, &acc)?
                    }
                    JsUnaryOp::Not => JsVal::Bool(!acc.to_bool()),
                    JsUnaryOp::Typeof => JsVal::str(acc.typeof_str(&self.heap)),
                    JsUnaryOp::Void => JsVal::Undefined,
                };
            }
        } else {
            for idx in (0..inline_len).rev() {
                self.check_budget()?;
                let uop = unsafe { inline[idx].assume_init() };
                acc = match uop {
                    JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot => {
                        self.numeric_unary(uop, &acc)?
                    }
                    JsUnaryOp::Not => JsVal::Bool(!acc.to_bool()),
                    JsUnaryOp::Typeof => JsVal::str(acc.typeof_str(&self.heap)),
                    JsUnaryOp::Void => JsVal::Undefined,
                };
            }
        }
        Ok(acc)
    }

    #[inline(never)]
    fn eval_assign_expr(
        &mut self,
        op: JsAssignOp,
        target: &JsExpr,
        value: &JsExpr,
        infer_name: bool,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        // Iterative path for right-chained plain assignments (`a = b = c = ... = val`).
        if op == JsAssignOp::Assign && matches!(value, JsExpr::Assign { op: JsAssignOp::Assign, .. }) {
            enum PendingTarget<'a> {
                Ident(&'a str, assignment::NameRef),
                Member(JsVal, &'a str, &'a MemberIc),
                Index(JsVal, JsVal),
                Special(classes::Access),
                Invalid,
            }
            let mut chain: Vec<PendingTarget<'_>> = Vec::new();
            let mut cur_target = target;
            let mut cur_value = value;
            let mut cur_infer = infer_name;
            loop {
                match cur_target {
                    JsExpr::Ident(name) => {
                        let binding = self.name_ref(env, name, cur_target)?;
                        chain.push(PendingTarget::Ident(name, binding));
                    }
                    expr if classes::special(expr) => {
                        chain.push(PendingTarget::Special(self.access(expr, env, this_val)?));
                    }
                    JsExpr::Member(m) => {
                        let obj = self.eval_expr(&m.object, env, this_val)?;
                        chain.push(PendingTarget::Member(obj, &m.prop, &m.ic));
                    }
                    JsExpr::Index { object, index, .. } => {
                        let obj = self.eval_expr(object, env, this_val)?;
                        let idx = self.eval_expr(index, env, this_val)?;
                        chain.push(PendingTarget::Index(obj, idx));
                    }
                    JsExpr::Call(_) => {
                        self.eval_expr(cur_target, env, this_val)?;
                        chain.push(PendingTarget::Invalid);
                    }
                    _ => return Err(self.throw_str("SyntaxError: Invalid assignment target")),
                }
                if let JsExpr::Assign {
                    op: JsAssignOp::Assign,
                    target: next_t,
                    value: next_v,
                    infer_name: next_infer,
                    ..
                } = cur_value
                {
                    self.check_budget()?;
                    cur_target = next_t;
                    cur_value = next_v;
                    cur_infer = *next_infer;
                } else {
                    break;
                }
            }
            let rhs = if let Some(PendingTarget::Ident(name, _)) = chain.last() && cur_infer {
                self.named_init(cur_value, name, env, this_val)?
            } else {
                self.eval_expr(cur_value, env, this_val)?
            };
            let strict = self.envs[env.0].strict;
            while let Some(pt) = chain.pop() {
                match pt {
                    PendingTarget::Ident(name, binding) => {
                        binding.write(self, name, rhs.clone(), strict)?;
                    }
                    PendingTarget::Member(obj, prop, ic) => {
                        self.set_member_ic(&obj, prop, rhs.clone(), strict, ic)?;
                    }
                    PendingTarget::Index(obj, idx) => {
                        let k = self.reference_key(&obj, idx, true)?;
                        self.write_property(&obj, &k, rhs.clone(), true, strict)?;
                    }
                    PendingTarget::Special(access) => self.write_access(&access, rhs.clone())?,
                    PendingTarget::Invalid => {
                        return Err(self.throw_str("ReferenceError: invalid assignment target"));
                    }
                }
            }
            return Ok(rhs);
        }

        let skip = |v: &JsVal| match op {
            JsAssignOp::And => !v.to_bool(),
            JsAssignOp::Or => v.to_bool(),
            JsAssignOp::Nullish => !v.is_nullish(),
            _ => false,
        };
        match target {
            expr if classes::special(expr) => {
                let access = self.access(expr, env, this_val)?;
                let next = if op == JsAssignOp::Assign {
                    self.eval_expr(value, env, this_val)?
                } else {
                    let v = self.read_access(&access)?;
                    if skip(&v) {
                        return Ok(v);
                    }
                    self.compute_compound_assign(op, v, value, env, this_val)?
                };
                self.write_access(&access, next.clone())?;
                Ok(next)
            }
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                let strict = self.envs[env.0].strict;
                let binding = self.name_ref(env, name, target)?;
                let final_v = if op == JsAssignOp::Assign {
                    if infer_name {
                        self.named_init(value, name, env, this_val)?
                    } else {
                        self.eval_expr(value, env, this_val)?
                    }
                } else {
                    let cur = binding.read(self, name, strict)?;
                    if skip(&cur) {
                        return Ok(cur);
                    }
                    if infer_name && matches!(op, JsAssignOp::And | JsAssignOp::Or | JsAssignOp::Nullish) {
                        self.named_init(value, name, env, this_val)?
                    } else if op == JsAssignOp::Add && matches!(cur, JsVal::Str(_)) {
                        let rhs = self.eval_expr(value, env, this_val)?;
                        let rhs = self.primitive(&rhs, "default")?;
                        self.add_text(cur, rhs, binding.local().map(|scope| (scope, name.as_str())))?
                    } else {
                        self.compute_compound_assign(op, cur, value, env, this_val)?
                    }
                };
                binding.write(self, name, final_v.clone(), strict)?;
                Ok(final_v)
            }
            JsExpr::Member(m) => {
                let obj = self.eval_expr(&m.object, env, this_val)?;
                let final_v = if op == JsAssignOp::Assign {
                    self.eval_expr(value, env, this_val)?
                } else {
                    let cur = self.get_member_ic(&obj, &m.prop, &m.ic)?;
                    if skip(&cur) {
                        return Ok(cur);
                    }
                    self.compute_compound_assign(op, cur, value, env, this_val)?
                };
                self.set_member_ic(&obj, &m.prop, final_v.clone(), self.envs[env.0].strict, &m.ic)?;
                Ok(final_v)
            }
            JsExpr::Index { object, index, .. } => {
                let obj = self.eval_expr(object, env, this_val)?;
                let idx = self.eval_expr(index, env, this_val)?;
                // A plain assignment evaluates its RHS before converting
                // the reference name. A read-modify-write converts once.
                let (k, final_v) = if op == JsAssignOp::Assign {
                    let rhs = self.eval_expr(value, env, this_val)?;
                    (self.reference_key(&obj, idx, true)?, rhs)
                } else {
                    let k = self.reference_key(&obj, idx, false)?;
                    let cur = self.get_prop(&obj, &k)?;
                    if skip(&cur) {
                        return Ok(cur);
                    }
                    (k, self.compute_compound_assign(op, cur, value, env, this_val)?)
                };
                self.write_property(&obj, &k, final_v.clone(), true, self.envs[env.0].strict)?;
                Ok(final_v)
            }
            JsExpr::Call(_) => {
                self.eval_expr(target, env, this_val)?;
                if op == JsAssignOp::Assign {
                    self.eval_expr(value, env, this_val)?;
                }
                Err(self.throw_str("ReferenceError: invalid assignment target"))
            }
            _ => Err(self.throw_str("SyntaxError: Invalid assignment target")),
        }
    }

    // Same dispatcher for interpreted and compiled non-spread calls.
    pub(crate) fn invoke_simple(&mut self, id: ObjId, receiver: JsVal, vals: &[JsVal], call_pos: u32) -> Result<JsVal, JsVal> {
        debug_assert!(vals.len() <= 8);
        self.set_frame_pos(call_pos);
        // `fn.call(thisArg, ...args)` is the dominant form in libraries such
        // as jQuery. Forward the small argument list directly instead of
        // parking it in `free_args` and taking another trampoline round trip.
        // This duplicates the `Forward::Call` branch of `forward_call`
        // (keep both in sync) without allocating the trampoline frame: the
        // same caller-relative call depth is kept and `check_budget` runs
        // before the target, but the profiler does not see a separate span
        // for the forwarding call itself.
        if self.heap[id.0].realm == self.realms.current
            && let ObjectKind::Function(JsFunction::Forward(Forward::Call)) =
                &self.heap[id.0].kind
            && let JsVal::Object(target) = receiver
            && self.is_callable(target)
        {
            self.check_budget()?;
            let this_arg = vals.first().cloned().unwrap_or(JsVal::Undefined);
            let rest = vals.get(1..).unwrap_or(&[]);
            return self.call_function(target, this_arg, rest);
        }
        if let ObjectKind::Function(JsFunction::Native { func, name }) =
            &self.heap[id.0].kind
        {
            let func = *func;
            let name = *name;
            // Lowercase native methods/getters cannot be
            // constructors; invoking them directly avoids
            // the generic frame bookkeeping while keeping
            // the call-depth guard for GC and reentrancy.
            if name
                .as_bytes()
                .first()
                .is_some_and(|b| !b.is_ascii_uppercase())
            {
                let saved_realm = self.realms.current;
                let saved_caller = self.realms.caller;
                let target_realm = self.heap[id.0].realm;
                self.realms.caller = saved_realm;
                if saved_realm != target_realm {
                    self.switch_realm(target_realm);
                }
                self.call_depth += 1;
                let result = self.direct_builtin(func, receiver, vals);
                self.call_depth -= 1;
                if self.realms.current != saved_realm {
                    self.switch_realm(saved_realm);
                }
                self.realms.caller = saved_caller;
                self.reset_canvas_buffers();
                if self.doc.pending_reactions() {
                    crate::components::flush(self);
                }
                return result;
            }
        }
        if let ObjectKind::Function(JsFunction::User { ast, .. }) =
            &self.heap[id.0].kind
            && ast.constructor.is_none()
            && !ast.is_async
            && !ast.is_generator
            && let Some(code) = &ast.fast_num
        {
            let started = self.perf.functions.as_ref().map(|_| Instant::now());
            let mut nums = [0f64; 8];
            let mut all_num = true;
            for (i, value) in vals.iter().enumerate() {
                if let JsVal::Number(n) = value {
                    nums[i] = *n;
                } else {
                    all_num = false;
                    break;
                }
            }
            if all_num
                && let Some(value) =
                    crate::fastnum::eval_numbers(code, &nums[..vals.len()])
            {
                if let Some(start) = started && let Some(tracker) = &mut self.perf.functions {
                    tracker.numeric(ast, start);
                }
                return Ok(JsVal::Number(value));
            }
        }
        self.call_function(id, receiver, vals)
    }

    pub fn eval_expr(
        &mut self,
        expr: &JsExpr,
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<JsVal, JsVal> {
        // The parser wraps parenthesized object/array/assignment expressions in
        // a 1-element Sequence so destructuring refinement sees the parens.
        // Unwrap a single non-Sequence element before charging budget so parens
        // do not spend an extra step beyond the inner expression.
        let expr = match expr {
            JsExpr::Sequence(list)
                if list.len() == 1 && !matches!(list[0], JsExpr::Sequence(_)) =>
            {
                &list[0]
            }
            _ => expr,
        };
        self.check_budget()?;
        match expr {
            JsExpr::Undefined => Ok(JsVal::Undefined),
            JsExpr::Null => Ok(JsVal::Null),
            JsExpr::Bool(b) => Ok(JsVal::Bool(*b)),
            JsExpr::Number(n) => Ok(JsVal::Number(*n)),
            JsExpr::BigInt(n) => Ok(JsVal::BigInt(n.clone())),
            JsExpr::Str(s) => Ok(JsVal::Str(s.clone())),
            JsExpr::Regex(rx) => Ok(patterns::wrap(self, Arc::clone(rx))),
            JsExpr::This => self.resolve_this(this_val),
            JsExpr::NewTarget => self.lookup_ident(env, classes::NEW_TARGET),
            JsExpr::Super => self.super_base(this_val),
            JsExpr::PrivateIn(p) => {
                let value = self.eval_expr(&p.1, env, this_val)?;
                self.private_in(env, &p.0, value)
            }
            JsExpr::Ident(name) => {
                self.set_frame_pos(name.pos);
                self.lookup_ident_cached(expr as *const JsExpr as usize, env, name)
            }
            JsExpr::Template(tpl) => {
                self.eval_template_expr(&tpl.parts, &tpl.exprs, env, this_val)
            }
            JsExpr::TaggedTemplate(tt) => {
                self.prepare_tag(&tt.tag, &tt.parts, &tt.exprs, tt.pos, env, this_val)?.run(self)
            }
            JsExpr::Array(elems) => self.eval_array_literal(elems, env, this_val),
            JsExpr::Object(props) => self.eval_object_literal(props, env, this_val),
            JsExpr::Function(ast) => {
                let lex_this = if ast.is_arrow {
                    Some(this_val.clone())
                } else {
                    None
                };
                if !ast.is_arrow
                    && !ast.is_method
                    && let Some(fname) = &ast.name
                {
                    let name_env = self.alloc_env(Some(env), false);
                    let fn_val = self.instantiate_user_fn(Arc::clone(ast), name_env, lex_this, None);
                    self.envs[name_env.0].bindings.insert(
                        JsString::from(fname.as_str()),
                        EnvEntry {
                            val: fn_val.clone(),
                            is_const: true,
                            uninitialized: false,
                            lexical: false,
                            deletable: false,
                            readonly_silent: true,
                        },
                    );
                    Ok(fn_val)
                } else {
                    Ok(self.instantiate_user_fn(Arc::clone(ast), env, lex_this, None))
                }
            }
            JsExpr::Class(class) => self.eval_class_expr(class, None, env, this_val),
            method if classes::special(method) => {
                self.read_method(method, env, this_val).map(|v| v.0)
            }
            JsExpr::Member(m) => {
                if Self::is_deep_postfix(&m.object) {
                    return self.eval_postfix_chain(expr, env, this_val);
                }
                let obj = self.eval_expr(&m.object, env, this_val)?;
                if m.optional && obj.is_nullish() {
                    return Ok(JsVal::Undefined);
                }
                self.set_frame_pos(m.pos);
                self.get_member_ic(&obj, &m.prop, &m.ic)
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                if Self::is_deep_postfix(object) {
                    return self.eval_postfix_chain(expr, env, this_val);
                }
                let obj = self.eval_expr(object, env, this_val)?;
                if *optional && obj.is_nullish() {
                    return Ok(JsVal::Undefined);
                }
                let idx = self.eval_expr(index, env, this_val)?;
                self.set_frame_pos(*pos);
                self.get_computed(&obj, idx)
            }
            JsExpr::Call(call) => {
                let callee = &call.callee;
                let args = &call.args;
                let optional = call.optional;
                let call_pos = call.pos;
                if Self::is_deep_postfix(callee) {
                    return self.eval_postfix_chain(expr, env, this_val);
                }
                if !optional
                    && args.len() <= 8
                    && args.iter().all(|a| matches!(a, ArrayElem::Single(_)))
                    && !classes::special(callee)
                    && !matches!(callee, JsExpr::Ident(s) if s == "eval")
                {
                    let (target, receiver) = match callee {
                        JsExpr::Ident(name) => {
                            self.set_frame_pos(name.pos);
                            if self.envs[env.0].with_active {
                                let mut base = None;
                                let v = self.lookup_receiver_impl(env, name, &mut base, false, Some(callee as *const JsExpr as usize))?;
                                (Some(v), base.map_or(JsVal::Undefined, JsVal::Object))
                            } else {
                                (Some(self.lookup_ident_cached(callee as *const JsExpr as usize, env, name)?), JsVal::Undefined)
                            }
                        }
                        JsExpr::Member(m) if !m.optional => {
                            let recv = self.eval_expr(&m.object, env, this_val)?;
                            self.set_frame_pos(m.pos);
                            if recv.is_nullish() {
                                return Err(self.throw_str(format!(
                                    "TypeError: Cannot read properties of {} (reading '{}')",
                                    if matches!(recv, JsVal::Null) { "null" } else { "undefined" },
                                    m.prop
                                )));
                            }
                            let v = self.get_member_ic(&recv, &m.prop, &m.ic)?;
                            (Some(v), recv)
                        }
                        JsExpr::Index { object, index, optional, pos } if !*optional => {
                            let recv = self.eval_expr(object, env, this_val)?;
                            let idx = self.eval_expr(index, env, this_val)?;
                            self.set_frame_pos(*pos);
                            if recv.is_nullish() {
                                return Err(self.nullish_property_error(&recv, &idx, false));
                            }
                            let v = self.get_computed(&recv, idx)?;
                            (Some(v), recv)
                        }
                        _ => (None, JsVal::Undefined),
                    };
                    if let Some(target) = target {
                        if let JsVal::Object(id) = target
                            && self.is_callable(id)
                        {
                            // Most callbacks have zero, one or two arguments.
                            // Only construct and drop the values in this call.
                            let short: &[JsVal] = match &args[..] {
                                [] => &[],
                                [ArrayElem::Single(a)] => &[self.eval_expr(a, env, this_val)?],
                                [ArrayElem::Single(a), ArrayElem::Single(b)] => &[
                                    self.eval_expr(a, env, this_val)?,
                                    self.eval_expr(b, env, this_val)?,
                                ],
                                _ => {
                                    let mut vals = [const { JsVal::Undefined }; 8];
                                    for (i, a) in args.iter().enumerate() {
                                        let ArrayElem::Single(e) = a else { unreachable!() };
                                        vals[i] = self.eval_expr(e, env, this_val)?;
                                    }
                                    return self.invoke_simple(id, receiver, &vals[..args.len()], call_pos);
                                }
                            };
                            return self.invoke_simple(id, receiver, short, call_pos);
                        }
                        for a in args {
                            if let ArrayElem::Single(e) = a { self.eval_expr(e, env, this_val)?; }
                        }
                        self.set_frame_pos(call_pos);
                        return Err(self.not_callable(callee));
                    }
                }
                self.prepare_call(callee, args, optional, call_pos, env, this_val)?
                    .run(self)
            }
            JsExpr::New(n) => self.eval_new_expr(&n.callee, &n.args, n.pos, env, this_val),
            JsExpr::Unary(op, inner) => {
                if matches!(&**inner, JsExpr::Unary(..)) {
                    return self.eval_unary_chain(expr, env, this_val);
                }
                if *op == JsUnaryOp::Typeof
                    && let JsExpr::Ident(name) = &**inner
                {
                    let value = self.lookup_receiver_impl(env, name, &mut None, true, Some(&**inner as *const JsExpr as usize))?;
                    return Ok(JsVal::str(value.typeof_str(&self.heap)));
                }
                let v = self.eval_expr(inner, env, this_val)?;
                Ok(match op {
                    JsUnaryOp::Plus | JsUnaryOp::Minus | JsUnaryOp::BitNot => {
                        self.numeric_unary(*op, &v)?
                    }
                    JsUnaryOp::Not => JsVal::Bool(!v.to_bool()),
                    JsUnaryOp::Typeof => JsVal::str(v.typeof_str(&self.heap)),
                    JsUnaryOp::Void => JsVal::Undefined,
                })
            }
            JsExpr::OptionalChain(chain) => Ok(self
                .eval_chain(chain, env, this_val, false)?
                .map_or(JsVal::Undefined, |(value, _)| value)),
            JsExpr::Delete(target) => self.eval_delete_expr(target, env, this_val),
            JsExpr::Yield(..) => Err(self.throw_str("SyntaxError: yield outside generator")),
            JsExpr::Await(inner) => {
                self.drain_microtasks();
                let v = self.eval_expr(inner, env, this_val)?;
                self.drain_microtasks();
                if let JsVal::Object(pid) = &v
                    && let ObjectKind::Promise(promise) = &self.heap[pid.0].kind
                {
                    return match promise.state.clone() {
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
            } => self.eval_update_expr(target, *delta, *prefix, env, this_val),
            JsExpr::Binary(op, l, r) => {
                if matches!(&**l, JsExpr::Binary(..))
                    || (*op == JsBinOp::Pow && matches!(&**r, JsExpr::Binary(JsBinOp::Pow, ..)))
                {
                    return self.eval_binary_chain(expr, env, this_val);
                }
                match op {
                    JsBinOp::And => {
                        let mut cur = expr;
                        loop {
                            let JsExpr::Binary(JsBinOp::And, lhs, rhs) = cur else {
                                return self.eval_expr(cur, env, this_val);
                            };
                            let lv = self.eval_expr(lhs, env, this_val)?;
                            if !lv.to_bool() {
                                return Ok(lv);
                            }
                            self.check_budget()?;
                            cur = rhs;
                        }
                    }
                    JsBinOp::Or => {
                        let mut cur = expr;
                        loop {
                            let JsExpr::Binary(JsBinOp::Or, lhs, rhs) = cur else {
                                return self.eval_expr(cur, env, this_val);
                            };
                            let lv = self.eval_expr(lhs, env, this_val)?;
                            if lv.to_bool() {
                                return Ok(lv);
                            }
                            self.check_budget()?;
                            cur = rhs;
                        }
                    }
                    JsBinOp::Nullish => {
                        let mut cur = expr;
                        loop {
                            let JsExpr::Binary(JsBinOp::Nullish, lhs, rhs) = cur else {
                                return self.eval_expr(cur, env, this_val);
                            };
                            let lv = self.eval_expr(lhs, env, this_val)?;
                            if !lv.is_nullish() {
                                return Ok(lv);
                            }
                            self.check_budget()?;
                            cur = rhs;
                        }
                    }
                    _ => {
                        let lv = self.eval_expr(l, env, this_val)?;
                        let rv = self.eval_expr(r, env, this_val)?;
                        self.eval_bin_op(*op, lv, rv)
                    }
                }
            }
            JsExpr::Ternary(c, t, f) => {
                let mut cur_c = c.as_ref();
                let mut cur_t = t.as_ref();
                let mut cur_f = f.as_ref();
                loop {
                    let next = if self.eval_expr(cur_c, env, this_val)?.to_bool() {
                        cur_t
                    } else {
                        cur_f
                    };
                    if let JsExpr::Ternary(c2, t2, f2) = next {
                        self.check_budget()?;
                        cur_c = c2.as_ref();
                        cur_t = t2.as_ref();
                        cur_f = f2.as_ref();
                        continue;
                    }
                    return self.eval_expr(next, env, this_val);
                }
            }
            JsExpr::DestructureAssign { pattern, value } => {
                let rhs = self.eval_expr(value, env, this_val)?;
                self.bind_pattern(env, pattern, rhs.clone(), None, this_val)?;
                Ok(rhs)
            }
            JsExpr::Assign {
                op,
                target,
                value,
                infer_name,
                pos,
            } => {
                self.set_frame_pos(*pos);
                self.eval_assign_expr(*op, target, value, *infer_name, env, this_val)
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
            JsAssignOp::And | JsAssignOp::Or | JsAssignOp::Nullish => self.eval_expr(rhs_expr,env,this_val),
            _ => {
                let rv = self.eval_expr(rhs_expr, env, this_val)?;
                let bop = op.arithmetic().unwrap_or(JsBinOp::Add);
                self.eval_bin_op(bop, cur, rv)
            }
        }
    }

    pub(crate) fn number_checked(&mut self, v: &JsVal) -> Result<f64, JsVal> {
        if let JsVal::Number(n) = v {
            return Ok(*n);
        }
        let primitive=self.primitive(v, "number")?;
        if matches!(primitive, JsVal::BigInt(_)){
            return Err(self.throw_str("TypeError: Cannot convert a BigInt value to a number"));
        }
        if matches!(primitive, JsVal::Symbol(_)) {
            return Err(self.throw_str("TypeError: Cannot convert a Symbol value to a number"));
        }
        Ok(primitive.to_number())
    }

    pub(crate) fn eval_bin_op(&mut self, op: JsBinOp, l: JsVal, r: JsVal) -> Result<JsVal, JsVal> {
        Ok(match op {
            JsBinOp::Add | JsBinOp::Sub | JsBinOp::Mul | JsBinOp::Div | JsBinOp::Rem
            | JsBinOp::Pow | JsBinOp::BitAnd | JsBinOp::BitOr | JsBinOp::BitXor
            | JsBinOp::Shl | JsBinOp::Shr | JsBinOp::UShr => return self.arithmetic(op,l,r),
            JsBinOp::Eq|JsBinOp::Ne=>{
                let eq=match (&l,&r){
                    (JsVal::Object(_),JsVal::Bool(_)|JsVal::Str(_)|JsVal::Number(_)|JsVal::BigInt(_)|JsVal::Symbol(_))=>self.primitive(&l,"default")?.loose_eq(&r),
                    (JsVal::Bool(_)|JsVal::Str(_)|JsVal::Number(_)|JsVal::BigInt(_)|JsVal::Symbol(_),JsVal::Object(_))=>l.loose_eq(&self.primitive(&r,"default")?),
                    _=>l.loose_eq(&r),
                };
                JsVal::Bool(eq!=matches!(op,JsBinOp::Ne))
            }
            JsBinOp::StrictEq => JsVal::Bool(l.strict_eq(&r)),
            JsBinOp::StrictNe => JsVal::Bool(!l.strict_eq(&r)),
            JsBinOp::Lt | JsBinOp::Le | JsBinOp::Gt | JsBinOp::Ge => return self.relation(op,&l,&r),
            JsBinOp::In => {
                let JsVal::Object(oid) = r else {
                    return Err(self.throw_str("TypeError: Cannot use 'in' operator on non-object"));
                };
                let key=self.property_key(l)?;
                let exists=self.has_property(oid,&key)?;
                JsVal::Bool(exists)
            }
            JsBinOp::Instanceof=>JsVal::Bool(self.instance_of(&l,&r)?),
            _ => JsVal::Undefined,
        })
    }

    pub(crate) fn recycle_args(&mut self,mut args:Vec<JsVal>) {
        if (1..=32).contains(&args.capacity()) && self.free_args.len()<48 {
            args.clear();
            self.free_args.push(args);
        }
    }

    fn eval_arg_list(
        &mut self,
        args: &[ArrayElem],
        env: EnvId,
        this_val: &JsVal,
    ) -> Result<Vec<JsVal>, JsVal> {
        let mut out = if (1..=16).contains(&args.len()) {
            self.free_args.pop().unwrap_or_else(||Vec::with_capacity(args.len().max(4)))
        }else{
            Vec::with_capacity(args.len())
        };
        for a in args {
            match a {
                ArrayElem::Single(e) => out.push(self.eval_expr(e, env, this_val)?),
                ArrayElem::Spread(e) => {
                    let v = self.eval_expr(e, env, this_val)?;
                    out.extend(self.collect_iterated(&v)?);
                }
                ArrayElem::Hole => out.push(JsVal::Undefined),
            }
        }
        Ok(out)
    }

    pub fn construct_object(&mut self, ctor_id: ObjId, args: &[JsVal]) -> Result<JsVal, JsVal> {
        self.construct_with_target(ctor_id, args, ctor_id)
    }

    #[inline(never)]
    fn array_brand(&mut self,v:&JsVal)->Result<bool,JsVal>{
        let JsVal::Object(mut id)=*v else{return Ok(false)};
        for _ in 0..256{
            match self.heap[id.0].kind{
                ObjectKind::Array(_)=>return Ok(true),
                ObjectKind::Proxy{target,..}=>id=target,
                ObjectKind::RevokedProxy{..}=>return Err(self.revoked()),
                _=>return Ok(false),
            }
        }
        Err(self.throw_str("RangeError: proxy chain too deep"))
    }

    pub fn iterable_to_vec(&mut self, val: &JsVal) -> Result<Vec<JsVal>, JsVal> {
        match val {
            JsVal::Str(s) => Ok(s.chars().map(|c| JsVal::str(c.to_string())).collect()),
            JsVal::Object(oid) => match &self.heap[oid.0].kind {
                ObjectKind::Set(t) => Ok(t.iter().map(|(k,_)| k.clone()).collect()),
                ObjectKind::Map(t) => {
                    let pairs: Vec<_> = t.iter().map(|(k,v)| (k.clone(),v.clone())).collect();
                    Ok(pairs.into_iter().map(|(k, v)| JsVal::Object(self.alloc_array(vec![k,v]))).collect())
                }
                ObjectKind::Array(_) => self.array_like(val),
                ObjectKind::DomClassList(n) => Ok(crate::element_maps::list_tokens(self, *n, "class").into_iter().map(JsVal::str).collect()),
                ObjectKind::DomForList(n) => Ok(crate::element_maps::list_tokens(self, *n, "for").into_iter().map(JsVal::str).collect()),
                ObjectKind::TypedArray {..} => {
                    let Some((kind,buffer,byte_offset,length))=self.typed_info(*oid)
                        else{return Err(self.throw_str("TypeError: out-of-bounds typed array"));};
                    if length > 2_000_000 {
                        return Err(self.throw_str("RangeError: too many elements to materialize"));
                    }
                    let b = buffer.borrow();
                    Ok((0..length)
                        .map(|i| kind.decode(&b, byte_offset, i))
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
                    let len = array::length(self, val)?;
                    let mut out = Vec::with_capacity(len);
                    for i in 0..len {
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
        let it = self.alloc_obj(Some(self.iterator_prototype()),ObjectKind::Ordinary);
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
                let v = vec.get(idx).unwrap();
                let _ = rt.set_prop(&this, "__idx__", JsVal::Number((idx + 1) as f64));
                rt.set_prop_raw(res, "value", v);
                rt.set_prop_raw(res, "done", JsVal::Bool(false));
            } else {
                rt.set_prop_raw(res, "value", JsVal::Undefined);
                rt.set_prop_raw(res, "done", JsVal::Bool(true));
            }
            Ok(JsVal::Object(res))
        });
        it
    }

    pub fn create_regex_obj(&mut self, pattern: &str, flags: &str) -> JsVal {
        match crate::regexp::Pattern::new(pattern.to_owned(),flags.to_owned()){
            Ok(rx)=>patterns::wrap(self,rx),
            Err(_)=>JsVal::Undefined,
        }
    }

    /// Extracts raw bytes from an `ArrayBuffer`, `TypedArray`, or `DataView` (BufferSource).
    pub fn extract_buffer_source(&self, val: &JsVal) -> Option<Vec<u8>> {
        let JsVal::Object(oid) = *val else {
            return None;
        };
        match &self.heap[oid.0].kind {
            ObjectKind::ArrayBuffer(buf) if !self.buffer_limits(buf).detached => Some(buf.copy(0..buf.len())),
            ObjectKind::TypedArray {kind,view} => {
                let width=kind.bytes_per_element();
                let n=self.view_bytes(view)?/width*width;
                Some(view.buffer.copy(view.byte_offset..view.byte_offset+n))
            }
            ObjectKind::DataView {view} => {
                let n=self.view_bytes(view)?;
                Some(view.buffer.copy(view.byte_offset..view.byte_offset+n))
            }
            _ => None,
        }
    }

    // ========================================================================
    // Built-in ES6+ Standard Library Installation
    // ========================================================================

    fn install_es_stdlib(&mut self) {
        self.set_global("undefined", JsVal::Undefined);
        self.set_global("NaN", JsVal::Number(f64::NAN));
        self.set_global("Infinity", JsVal::Number(f64::INFINITY));
        let g = JsVal::Object(self.global_obj);
        self.set_global("globalThis", g.clone());
        if !self.workers.dedicated() { self.set_global("window", g.clone()); }
        self.set_global("self", g);

        // Global functions
        self.set_global_fn("isNaN", |rt, _, args| {
            let n = args
                .first()
                .map(|v| rt.number_checked(v)).transpose()?
                .unwrap_or(f64::NAN);
            Ok(JsVal::Bool(n.is_nan()))
        });
        self.set_global_fn("isFinite", |rt, _, args| {
            let n = args
                .first()
                .map(|v| rt.number_checked(v)).transpose()?
                .unwrap_or(f64::NAN);
            Ok(JsVal::Bool(n.is_finite()))
        });
        iteration::helpers::install(self);
        patterns::install(self);
        let bool_proto = self.alloc_plain_obj();
        self.boolean_proto = bool_proto;
        self.heap[bool_proto.0].kind=ObjectKind::Boxed(JsVal::Bool(false));
        self.set_native_method(bool_proto,"valueOf",|rt,this,_| primitives::unwrap(rt,this,"Boolean"));
        self.set_native_method(bool_proto, "toString", |rt, this, _| {
            let b = primitives::unwrap(rt,this,"Boolean")?.to_bool();
            Ok(JsVal::str(if b { "true" } else { "false" }))
        });
        let bool_ctor = self.alloc_native_fn("Boolean", |_, _, args| {
            Ok(JsVal::Bool(args.first().map(|v| v.to_bool()).unwrap_or(false)))
        });
        self.set_prop_raw(bool_ctor, "prototype", JsVal::Object(bool_proto));
        self.set_hidden(bool_proto, "constructor", JsVal::Object(bool_ctor));
        self.set_global("Boolean", JsVal::Object(bool_ctor));
        self.set_global_fn("parseFloat", |rt, _, args| {
            let s=rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
            Ok(JsVal::Number(parse_js_float_prefix(&s)))
        });
        self.set_global_fn("parseInt", |rt, _, args| {
            let s=rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
            let radix=JsVal::Number(rt.number_checked(args.get(1).unwrap_or(&JsVal::Undefined))?).to_i32();
            Ok(JsVal::Number(parse_js_int(&s,radix)))
        });
        self.set_global_fn("btoa", |rt, _, args| {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            fn encode_latin1(s: &str) -> Result<String, ()> {
                let bytes = s.as_bytes();
                if bytes.is_empty() {
                    return Ok(String::new());
                }
                let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
                let mut i = 0usize;
                let mut group = [0u8; 3];
                let mut glen = 0usize;
                while i < bytes.len() {
                    if glen == 0 {
                        let mut done12 = 0usize;
                        for src in bytes[i..].chunks_exact(12) {
                            let hi = u64::from_be_bytes([
                                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
                            ]);
                            let lo = u32::from_be_bytes([src[8], src[9], src[10], src[11]]);
                            if ((hi | u64::from(lo)) & 0x8080_8080_8080_8080) != 0 {
                                break;
                            }
                            let w0 = hi;
                            let w1 = (hi << 32) | u64::from(lo);
                            out.extend_from_slice(&[
                                TABLE[((w0 >> 58) & 63) as usize],
                                TABLE[((w0 >> 52) & 63) as usize],
                                TABLE[((w0 >> 46) & 63) as usize],
                                TABLE[((w0 >> 40) & 63) as usize],
                                TABLE[((w0 >> 34) & 63) as usize],
                                TABLE[((w0 >> 28) & 63) as usize],
                                TABLE[((w0 >> 22) & 63) as usize],
                                TABLE[((w0 >> 16) & 63) as usize],
                                TABLE[((w1 >> 42) & 63) as usize],
                                TABLE[((w1 >> 36) & 63) as usize],
                                TABLE[((w1 >> 30) & 63) as usize],
                                TABLE[((w1 >> 24) & 63) as usize],
                                TABLE[((w1 >> 18) & 63) as usize],
                                TABLE[((w1 >> 12) & 63) as usize],
                                TABLE[((w1 >> 6) & 63) as usize],
                                TABLE[(w1 & 63) as usize],
                            ]);
                            done12 += 1;
                        }
                        i += done12 * 12;
                        let mut done3 = 0usize;
                        for src in bytes[i..].chunks_exact(3) {
                            let (b0, b1, b2) = (src[0], src[1], src[2]);
                            if (b0 | b1 | b2) & 0x80 != 0 {
                                break;
                            }
                            let n = ((b0 as usize) << 16) | ((b1 as usize) << 8) | (b2 as usize);
                            out.extend_from_slice(&[
                                TABLE[(n >> 18) & 63],
                                TABLE[(n >> 12) & 63],
                                TABLE[(n >> 6) & 63],
                                TABLE[n & 63],
                            ]);
                            done3 += 1;
                        }
                        i += done3 * 3;
                        if i == bytes.len() {
                            break;
                        }
                    }
                    let b = bytes[i];
                    let latin1 = if b < 0x80 {
                        i += 1;
                        b
                    } else if b == 0xC2 {
                        let v = bytes[i + 1];
                        i += 2;
                        v
                    } else if b == 0xC3 {
                        let v = bytes[i + 1] | 0x40;
                        i += 2;
                        v
                    } else {
                        return Err(());
                    };
                    group[glen] = latin1;
                    glen += 1;
                    if glen == 3 {
                        let n = ((group[0] as usize) << 16)
                            | ((group[1] as usize) << 8)
                            | (group[2] as usize);
                        out.extend_from_slice(&[
                            TABLE[(n >> 18) & 63],
                            TABLE[(n >> 12) & 63],
                            TABLE[(n >> 6) & 63],
                            TABLE[n & 63],
                        ]);
                        glen = 0;
                    }
                }
                match glen {
                    1 => {
                        let n = (group[0] as usize) << 16;
                        out.extend_from_slice(&[
                            TABLE[(n >> 18) & 63],
                            TABLE[(n >> 12) & 63],
                            b'=',
                            b'=',
                        ]);
                    }
                    2 => {
                        let n = ((group[0] as usize) << 16) | ((group[1] as usize) << 8);
                        out.extend_from_slice(&[
                            TABLE[(n >> 18) & 63],
                            TABLE[(n >> 12) & 63],
                            TABLE[(n >> 6) & 63],
                            b'=',
                        ]);
                    }
                    _ => {}
                }
                // SAFETY: Every byte written comes from ASCII `TABLE` or `b'='`.
                Ok(unsafe { String::from_utf8_unchecked(out) })
            }
            let owned;
            let s: &str = match args.first() {
                Some(JsVal::Str(js)) => {
                    if js.ascii_len().is_some() {
                        return Ok(JsVal::Str(JsString::from_ascii_owned(
                            ferrum_net::base64::encode(js.as_bytes()),
                        )));
                    }
                    js
                }
                Some(v) => {
                    owned = rt.val_to_string(v);
                    &owned
                }
                None => "",
            };
            match encode_latin1(s) {
                Ok(encoded) => Ok(JsVal::Str(JsString::from_ascii_owned(encoded))),
                Err(()) => Err(rt.throw_str("InvalidCharacterError: btoa requires a binary string")),
            }
        });
        self.set_global_fn("atob", |rt, _, args| {
            const INVALID_U32: u32 = 0x8000_0000;
            const WS: u8 = 0xFE;
            const INVALID: u8 = 0xFF;
            struct StdTables {
                d: [u32; 1024],
                scalar: [u8; 256],
            }
            const STD: StdTables = {
                let mut d = [INVALID_U32; 1024];
                let mut scalar = [INVALID; 256];
                let mut i = 0usize;
                while i < 256 {
                    let b = i as u8;
                    let val = match b {
                        b'A'..=b'Z' => Some(b - b'A'),
                        b'a'..=b'z' => Some(b - b'a' + 26),
                        b'0'..=b'9' => Some(b - b'0' + 52),
                        b'+' => Some(62),
                        b'/' => Some(63),
                        _ => None,
                    };
                    if let Some(s) = val {
                        let v = s as u32;
                        scalar[i] = s;
                        d[i] = v << 2;
                        d[256 + i] = (v >> 4) | ((v & 0x0F) << 12);
                        d[512 + i] = ((v >> 2) << 8) | ((v & 0x03) << 22);
                        d[768 + i] = v << 16;
                    } else if matches!(b, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r') {
                        scalar[i] = WS;
                    }
                    i += 1;
                }
                StdTables { d, scalar }
            };
            #[inline]
            fn push_latin1(out: &mut Vec<u8>, b: u8, all_ascii: &mut bool) {
                if b < 0x80 {
                    out.push(b);
                } else {
                    *all_ascii = false;
                    out.push(0xC0 | (b >> 6));
                    out.push(0x80 | (b & 0x3F));
                }
            }
            fn decode_atob(s: &str) -> Result<(String, bool), ()> {
                let bytes = s.as_bytes();
                let cap = (bytes.len() / 4) * 3 + ((bytes.len() % 4) * 3) / 4;
                let mut out = Vec::with_capacity(cap);
                let mut all_ascii = true;
                let mut i = 0usize;
                let mut acc = 0u32;
                let mut digits = 0u8;
                let d = &STD.d;
                while i < bytes.len() {
                    if digits == 0 {
                        loop {
                            let mut done16 = 0usize;
                            for src in bytes[i..].chunks_exact(16) {
                                let n0 = d[src[0] as usize]
                                    | d[256 + src[1] as usize]
                                    | d[512 + src[2] as usize]
                                    | d[768 + src[3] as usize];
                                let n1 = d[src[4] as usize]
                                    | d[256 + src[5] as usize]
                                    | d[512 + src[6] as usize]
                                    | d[768 + src[7] as usize];
                                let n2 = d[src[8] as usize]
                                    | d[256 + src[9] as usize]
                                    | d[512 + src[10] as usize]
                                    | d[768 + src[11] as usize];
                                let n3 = d[src[12] as usize]
                                    | d[256 + src[13] as usize]
                                    | d[512 + src[14] as usize]
                                    | d[768 + src[15] as usize];
                                if ((n0 | n1 | n2 | n3) & INVALID_U32) != 0 {
                                    break;
                                }
                                let w0 = n0 | (n1 << 24);
                                let w1 = (n1 >> 8) | (n2 << 16);
                                let w2 = (n2 >> 16) | (n3 << 8);
                                let mut chunk = [0u8; 12];
                                chunk[0..4].copy_from_slice(&w0.to_le_bytes());
                                chunk[4..8].copy_from_slice(&w1.to_le_bytes());
                                chunk[8..12].copy_from_slice(&w2.to_le_bytes());
                                if ((w0 | w1 | w2) & 0x8080_8080) == 0 {
                                    out.extend_from_slice(&chunk);
                                } else {
                                    all_ascii = false;
                                    for byte in chunk {
                                        push_latin1(&mut out, byte, &mut all_ascii);
                                    }
                                }
                                done16 += 1;
                            }
                            i += done16 * 16;
                            let mut done4 = 0usize;
                            for src in bytes[i..].chunks_exact(4) {
                                let n = d[src[0] as usize]
                                    | d[256 + src[1] as usize]
                                    | d[512 + src[2] as usize]
                                    | d[768 + src[3] as usize];
                                if (n & INVALID_U32) != 0 {
                                    break;
                                }
                                let b = n.to_le_bytes();
                                if (n & 0x0080_8080) == 0 {
                                    out.extend_from_slice(&b[..3]);
                                } else {
                                    all_ascii = false;
                                    push_latin1(&mut out, b[0], &mut all_ascii);
                                    push_latin1(&mut out, b[1], &mut all_ascii);
                                    push_latin1(&mut out, b[2], &mut all_ascii);
                                }
                                done4 += 1;
                            }
                            i += done4 * 4;
                            let before = i;
                            while i < bytes.len() && STD.scalar[bytes[i] as usize] == WS {
                                i += 1;
                            }
                            if i == before || i == bytes.len() {
                                break;
                            }
                        }
                        if i == bytes.len() {
                            break;
                        }
                    }
                    let b = bytes[i];
                    i += 1;
                    if b == b'=' {
                        if digits < 2 {
                            return Err(());
                        }
                        while i < bytes.len() && STD.scalar[bytes[i] as usize] == WS {
                            i += 1;
                        }
                        if digits == 2 {
                            if bytes.get(i) != Some(&b'=') {
                                return Err(());
                            }
                            i += 1;
                            while i < bytes.len() && STD.scalar[bytes[i] as usize] == WS {
                                i += 1;
                            }
                        }
                        if i != bytes.len() {
                            return Err(());
                        }
                        break;
                    }
                    let v = STD.scalar[b as usize];
                    if v < 64 {
                        acc = (acc << 6) | u32::from(v);
                        digits += 1;
                        if digits == 4 {
                            let b = acc.to_be_bytes();
                            if (acc & 0x0080_8080) == 0 {
                                out.extend_from_slice(&b[1..]);
                            } else {
                                push_latin1(&mut out, b[1], &mut all_ascii);
                                push_latin1(&mut out, b[2], &mut all_ascii);
                                push_latin1(&mut out, b[3], &mut all_ascii);
                            }
                            acc = 0;
                            digits = 0;
                        }
                    } else if v == WS {
                        continue;
                    } else {
                        return Err(());
                    }
                }
                match digits {
                    0 => {}
                    2 => push_latin1(&mut out, ((acc >> 4) & 0xFF) as u8, &mut all_ascii),
                    3 => {
                        let n = acc >> 2;
                        push_latin1(&mut out, ((n >> 8) & 0xFF) as u8, &mut all_ascii);
                        push_latin1(&mut out, (n & 0xFF) as u8, &mut all_ascii);
                    }
                    _ => return Err(()),
                }
                // SAFETY: Every byte pushed is either ASCII (< 0x80) or a valid 2-byte UTF-8
                // sequence `[0xC2..=0xC3, 0x80..=0xBF]` for U+0080..=U+00FF.
                Ok((unsafe { String::from_utf8_unchecked(out) }, all_ascii))
            }
            let owned;
            let s: &str = match args.first() {
                Some(JsVal::Str(js)) => js,
                Some(v) => {
                    owned = rt.val_to_string(v);
                    &owned
                }
                None => "",
            };
            match decode_atob(s) {
                Ok((out, true)) => Ok(JsVal::Str(JsString::from_ascii_owned(out))),
                Ok((out, false)) => Ok(JsVal::str(out)),
                Err(()) => Err(rt.throw_str("InvalidCharacterError: invalid base64")),
            }
        });
        self.set_global_fn("eval", |rt, _, args| rt.perform_eval(None,args));

        // `Function.prototype.call / apply / bind`
        let fp = self.function_proto;
        self.set_native_method(fp, "toString", |rt, this, _| {
            if let JsVal::Object(id) = this {
                match &rt.heap[id.0].kind {
                    ObjectKind::Function(_) => return Ok(JsVal::str(rt.default_string(&this))),
                    ObjectKind::Proxy {..}|ObjectKind::RevokedProxy{..} if rt.is_callable(id) => {
                        return Ok(JsVal::str("function () { [native code] }"));
                    }
                    _ => {}
                }
            }
            Err(rt.throw_str("TypeError: Function.prototype.toString requires that 'this' be a Function"))
        });
        self.install_forward(fp,Forward::Call);
        self.install_forward(fp,Forward::Apply);
        self.set_native_method(fp, "bind", |rt, this, args| {
            let JsVal::Object(fn_id) = this else {
                return Err(rt.throw_str("TypeError: bind on non-function"));
            };
            if !rt.is_callable(fn_id) {
                return Err(rt.throw_str("TypeError: expected a callable target"));
            }
            let bound_this = args.first().cloned().unwrap_or(JsVal::Undefined);
            let bound_args = if args.len() > 1 {
                args[1..].to_vec()
            } else {
                Vec::new()
            };
            let proto = rt.object_prototype(fn_id)?;
            let bid = rt.alloc_obj(
                proto,
                ObjectKind::Function(JsFunction::bound(fn_id, bound_this, bound_args)),
            );
            rt.bind_metadata(bid,fn_id,args.len().saturating_sub(1))?;
            Ok(JsVal::Object(bid))
        });

        // `Object` & `Object.prototype`
        let op = self.object_proto;
        self.set_native_method(op, "toString", Self::object_string);
        self.set_native_method(op, "isPrototypeOf", |rt, this, args| {
            if this.is_nullish()&&matches!(args.first(),Some(JsVal::Object(_))){
                return Err(rt.throw_str("TypeError: object required"));
            }
            let (JsVal::Object(self_id), Some(&JsVal::Object(mut cur_id))) = (this, args.first()) else {
                return Ok(JsVal::Bool(false));
            };
            let mut depth = 0;
            while let Some(p)=rt.object_prototype(cur_id)? {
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
        self.set_native_method(op, "valueOf", |rt,this,_|{
            if this.is_nullish(){return Err(rt.throw_str("TypeError: object required"))}
            primitives::object(rt,JsVal::Undefined,&[this])
        });
        self.set_native_method(op, "toLocaleString", |rt, this, _| {
            let JsVal::Object(to_string)=rt.get_prop(&this,"toString")? else{return Err(rt.throw_str("TypeError: invalid toString"))};
            rt.call_function(to_string,this,&[])
        });

        let obj_ctor = self.alloc_native_fn("Object", primitives::object);
        self.set_prop_raw(obj_ctor, "prototype", JsVal::Object(op));
        objects::install(self, obj_ctor);
        self.set_native_method(obj_ctor, "keys", |rt, _, args| {
            let target=args.first().unwrap_or(&JsVal::Undefined);
            if target.is_nullish(){return Err(rt.throw_str("TypeError: object required"))}
            let arr = rt.string_key_values(target, true)?;
            Ok(JsVal::Object(rt.alloc_array(arr)))
        });
        self.set_native_method(obj_ctor, "values", |rt, _, args| {
            let target=args.first().cloned().unwrap_or(JsVal::Undefined);
            if target.is_nullish(){return Err(rt.throw_str("TypeError: object required"))}
            let keys=rt.checked_keys(&target,false,false)?;
            let mut vals = Vec::with_capacity(keys.len());
            for k in keys {
                if let JsVal::Object(id)=target && !rt.checked_slot(id,&k)?.is_some_and(|d|d.enumerable){continue;}
                if matches!(target,JsVal::Str(_)) && k=="length"{continue}
                vals.push(rt.get_prop(&target, &k)?);
            }
            Ok(JsVal::Object(rt.alloc_array(vals)))
        });
        self.set_native_method(obj_ctor, "entries", |rt, _, args| {
            let target=args.first().cloned().unwrap_or(JsVal::Undefined);
            if target.is_nullish(){return Err(rt.throw_str("TypeError: object required"))}
            let keys=rt.checked_keys(&target,false,false)?;
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                if let JsVal::Object(id)=target && !rt.checked_slot(id,&k)?.is_some_and(|d|d.enumerable){continue;}
                if matches!(target,JsVal::Str(_)) && k=="length"{continue}
                let v = rt.get_prop(&target, &k)?;
                let pair = rt.alloc_array(vec![symbols::key(&k), v]);
                out.push(JsVal::Object(pair));
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        });
        self.set_native_method(obj_ctor, "assign", |rt, _, args| {
            let value=args.first().cloned().unwrap_or(JsVal::Undefined);
            if value.is_nullish(){return Err(rt.throw_str("TypeError: object required"))}
            let dst=primitives::object(rt,JsVal::Undefined,&[value])?;
            let JsVal::Object(id)=dst else{unreachable!()};
            for src in args.iter().skip(1) {
                for k in rt.checked_keys(src,false,true)? {
                    if let JsVal::Object(obj)=src && !rt.checked_slot(*obj,&k)?.is_some_and(|d|d.enumerable){continue;}
                    if matches!(src,JsVal::Str(_)) && k=="length"{continue}
                    let v=rt.get_prop(src,&k)?;
                    if !rt.set_through(id,&k,v,&dst)?{return Err(rt.throw_str("TypeError: Cannot assign to property"))}
                }
            }
            Ok(dst)
        });
        self.set_native_method(obj_ctor, "getPrototypeOf", |rt, _, args| {
            let v = args.first().unwrap_or(&JsVal::Undefined);
            if v.is_nullish() {
                return Err(rt.throw_str("TypeError: expected object"));
            }
            let JsVal::Object(oid) = primitives::object(rt, JsVal::Undefined, args)? else { unreachable!() };
            Ok(rt.object_prototype(oid)?.map(JsVal::Object).unwrap_or(JsVal::Null))
        });
        let op = self.object_proto;
        self.set_hidden(op, "constructor", JsVal::Object(obj_ctor));
        self.set_global("Object", JsVal::Object(obj_ctor));

        // `Function` constructor
        self.install_has_instance(self.function_proto);
        let fn_ctor = self.alloc_native_fn("Function", |rt, _, args| {
            coroutine::generator::dynamic(rt,args,false,false)
        });
        coroutine::generator::install(self,fn_ctor);
        let fp = self.function_proto;
        self.set_prop_raw(fn_ctor, "prototype", JsVal::Object(fp));
        self.set_hidden(fp, "constructor", JsVal::Object(fn_ctor));
        self.set_global("Function", JsVal::Object(fn_ctor));

        // `Number` & `Number.prototype`
        let np = self.number_proto;
        self.heap[np.0].kind=ObjectKind::Boxed(JsVal::Number(0.));
        self.set_native_method(np,"valueOf",|rt,this,_|primitives::unwrap(rt,this,"Number"));
        numbers::install(self,np);
        let num_ctor = self.alloc_native_fn("Number", |rt, _, args| {
            let n = match args.first() {
                Some(v) => match rt.primitive(v,"number")? {
                    JsVal::BigInt(n) => n.number(),
                    p=>rt.number_checked(&p)?,
                },
                None => 0.0
            };
            Ok(JsVal::Number(n))
        });
        self.set_prop_raw(num_ctor, "prototype", JsVal::Object(np));
        self.set_hidden(np, "constructor", JsVal::Object(num_ctor));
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
        for key in ["parseInt","parseFloat"]{
            let f=self.heap[self.global_obj.0].props[key].value.clone();
            self.set_hidden(num_ctor,key,f);
        }
        self.set_global("Number", JsVal::Object(num_ctor));

        bigints::install(self);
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

    fn object_string(rt:&mut JsRuntime,this:JsVal,_:&[JsVal])->Result<JsVal,JsVal>{
            let array=rt.array_brand(&this)?;
            let tag = if array { "Array" } else { match &this {
                JsVal::Undefined => "Undefined",
                JsVal::Null => "Null",
                JsVal::Bool(_) => "Boolean",
            JsVal::Symbol(_) | JsVal::BigInt(_) => "Object",
                JsVal::Number(_) => "Number",
                JsVal::Str(_) => "String",
                JsVal::Object(oid) => match &rt.heap[oid.0].kind {
                    ObjectKind::Array(_) => "Array",
                    ObjectKind::Arguments{..} => "Arguments",
                        ObjectKind::Proxy{..} if rt.is_callable(*oid)=>"Function",
                    ObjectKind::Date(_) => "Date",
                    ObjectKind::Storage { .. } => "Storage",
                    ObjectKind::Function(_) => "Function",
                    ObjectKind::Regex{..} => "RegExp",
                    ObjectKind::Error(_) => "Error",
                    ObjectKind::Body(b) => b.name(),
                    ObjectKind::Blob(b) => b.kind(),
                    ObjectKind::WebUrl(_) => "URL",
                    ObjectKind::Pairs(p) => p.kind.name(),
                    ObjectKind::TextEncoder => "TextEncoder",
                    ObjectKind::TextDecoder(_) => "TextDecoder",
                    ObjectKind::Crypto(_) => "Crypto",
                    ObjectKind::SubtleCrypto => "SubtleCrypto",
                    ObjectKind::CryptoKey { .. } => "CryptoKey",
                    ObjectKind::NodeCollection(c) if c.is_all() => "HTMLAllCollection",
                    ObjectKind::DomClassList(_) | ObjectKind::DomForList(_) => "DOMTokenList",
                    ObjectKind::Dataset(_) => "DOMStringMap",
                    ObjectKind::DomStyle(_) | ObjectKind::ResolvedStyle(..) => "CSSStyleDeclaration",
                    ObjectKind::ValidityState(_) => "ValidityState",
                    ObjectKind::Boxed(JsVal::Str(_)) => "String",
                    ObjectKind::Boxed(JsVal::Bool(_)) => "Boolean",
                    ObjectKind::Boxed(JsVal::Number(_)) => "Number",
                    ObjectKind::DomNode(_) => "HTMLElement",
                    _ => {
                        if rt.heap[oid.0].props.contains_key("__regex_source") {
                            "RegExp"
                        } else {
                            "Object"
                        }
                    }
                },
            }};
        if !this.is_nullish() && let JsVal::Str(name) = rt.get_prop(&this, "@@toStringTag")? {
            return Ok(JsVal::str(format!("[object {name}]")));
        }
        Ok(JsVal::str(format!("[object {tag}]")))
    }

    fn install_array_builtins(&mut self) {
        let ap = self.array_proto;
        self.set_native_method(ap,"toString",|rt,this,_|{
            if this.is_nullish(){return Err(rt.throw_str("TypeError: invalid array receiver"));}
            let receiver=primitives::object(rt,JsVal::Undefined,&[this])?;
            if let JsVal::Object(join)=rt.get_prop(&receiver,"join")?&&rt.is_callable(join){
                return rt.call_function(join,receiver,&[]);
            }
            Self::object_string(rt,receiver,&[])
        });
        array::install(self);
        let arr_ctor = self.alloc_native_fn("Array", array::construct);
        self.set_prop_raw(arr_ctor, "prototype", JsVal::Object(ap));
        self.set_native_method(arr_ctor, "isArray", |rt, _, args| {
            rt.array_brand(args.first().unwrap_or(&JsVal::Undefined)).map(JsVal::Bool)
        });
        self.native_getter(arr_ctor,"@@species","get [Symbol.species]",array::species::get_species);
        self.set_native_method(arr_ctor, "of", array::species::of);
        self.set_native_method(arr_ctor, "from", iteration::from);
        self.set_native_method(arr_ctor, "fromAsync", iteration::from_async);
        self.set_native_method(ap, "at", |rt,this,args|{
            let n=array::length(rt,&this)? as f64;
            let mut index=rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?.trunc();
            if index.is_nan(){index=0.}
            if index<0.{index+=n}
            if index<0. || index>=n{return Ok(JsVal::Undefined)}
            rt.get_prop(&this,&(index as usize).to_string())
        });
        self.set_native_method(ap, "toReversed", |rt,this,_|{
            let n=array::length(rt,&this)?;
            let mut items=Vec::with_capacity(n);
            for i in (0..n).rev(){items.push(rt.get_prop(&this,&i.to_string())?);}
            Ok(JsVal::Object(rt.alloc_array(items)))
        });
        iteration::install(self);
        self.set_hidden(self.array_proto, "constructor", JsVal::Object(arr_ctor));
        self.set_global("Array", JsVal::Object(arr_ctor));
    }

    fn install_string_builtins(&mut self) {
        let sp = self.string_proto;
        self.heap[sp.0].kind=ObjectKind::Boxed(JsVal::str(""));
        for method in ["toString", "valueOf"] {
            self.set_native_method(sp, method, |rt, this, _| primitives::unwrap(rt,this,"String"));
        }
        strings::install(self,sp);
        patterns::string_methods(self,sp);
        let str_ctor = self.alloc_native_fn("String", |rt, _, args| {
            match args.first(){
                None=>Ok(JsVal::str("")),
                Some(JsVal::Str(s))=>Ok(JsVal::Str(s.clone())),
                Some(JsVal::Symbol(s))=>Ok(JsVal::Str(symbols::display(s))),
                Some(v)=>match rt.primitive(v,"string")?{
                    value@JsVal::Str(_)=>Ok(value),
                    JsVal::Symbol(_)=>Err(rt.throw_str("TypeError: Cannot convert Symbol to string")),
                    v=>Ok(JsVal::str(rt.default_string(&v)))
                }
            }
        });
        self.set_prop_raw(str_ctor, "prototype", JsVal::Object(sp));
        self.set_hidden(sp, "constructor", JsVal::Object(str_ctor));
        strings::install_static(self,str_ctor);
        self.set_native_method(str_ctor, "raw", strings::raw);
        self.set_global("String", JsVal::Object(str_ctor));
    }

    fn install_math_json_date_errors(&mut self) {
        math::install(self);

        let json = self.alloc_plain_obj();
        self.set_native_method(json, "stringify", json::stringify);
        self.set_native_method(json, "parse", json::parse);
        self.set_native_method(json, "rawJSON", json::raw);
        self.set_native_method(json, "isRawJSON", json::is_raw);
        self.set_hidden(json, "@@toStringTag", JsVal::str("JSON"));
        self.set_global("JSON", JsVal::Object(json));

        crate::date::install(self);
        crate::temporal::install(self);

        crate::errors::install(self);
        disposal::install(self);
    }

    fn install_promise_map_set(&mut self) {
        promise::install(self);

        let qm_fn = self.alloc_native_fn("queueMicrotask", |rt, _, args| {
            let Some(&JsVal::Object(cb))=args.first().filter(|v|matches!(v,JsVal::Object(id) if rt.is_callable(*id))) else {
                return Err(rt.throw_str("TypeError: queueMicrotask expects a callable"));
            };
            rt.flush_mutations();
            rt.microtasks.push_back(Job::Callback(cb));
            Ok(JsVal::Undefined)
        });
        self.set_global("queueMicrotask", JsVal::Object(qm_fn));

        self.set_global_fn("structuredClone", crate::structured::clone_value);

        keyed::install(self);

        weak::install(self);

        symbols::install(self);

        // ES6 `Proxy` & `Reflect`
        let reflect = self.alloc_plain_obj();
        proxy::install(self,reflect);
        self.install_forward(reflect,Forward::ReflectApply);
        self.set_native_method(reflect, "construct", |rt, _, args| {
            let Some(JsVal::Object(ctor_id)) = args.first() else {
                return Err(rt.throw_str("TypeError: Reflect.construct target is not a constructor"));
            };
            let arg_list = match args.get(1) {
                Some(v@JsVal::Object(_)) => rt.array_like(v)?,
                _ => return Err(rt.throw_str("TypeError: expected an arguments object")),
            };
            let target=match args.get(2){
                None=>*ctor_id,
                Some(JsVal::Object(id))=>*id,
                _=>return Err(rt.throw_str("TypeError: newTarget must be a constructor"))
            };
            rt.construct_with_target(*ctor_id, &arg_list,target)
        });
        objects::reflect(self, reflect);
        self.set_hidden(reflect, "@@toStringTag", JsVal::str("Reflect"));
        self.set_global("Reflect", JsVal::Object(reflect));
    }

}

fn format_with_radix(n: f64, radix: u32) -> String {
    if radix == 10 || !n.is_finite() || n == 0.0 {
        return format_js_number(n);
    }
    let x = n.abs();
    let mut out = if n < 0.0 { String::from("-") } else { String::new() };
    // Keep every bit of the significand even above the range of u64.
    let bits = ((x.to_bits() >> 52) as i32 - 1023 - 52).max(0);
    let mut integral = (x / 2_f64.powi(bits)) as u64;
    let mut digits = Vec::new();
    loop {
        digits.push((integral % u64::from(radix)) as u32);
        integral /= u64::from(radix);
        if integral == 0 { break; }
    }
    for _ in 0..bits {
        let mut carry = 0;
        for digit in &mut digits {
            let value = 2 * *digit + carry;
            *digit = value % radix;
            carry = value / radix;
        }
        if carry > 0 { digits.push(carry); }
    }
    let mut frac = x.fract();
    let mut fraction = Vec::new();
    let mut tolerance = (x.next_up() - x) * 0.5;
    while frac > tolerance && fraction.len() < 1074 {
        frac *= f64::from(radix);
        tolerance *= f64::from(radix);
        let digit = frac.floor() as u32;
        frac -= f64::from(digit);
        fraction.push(digit);
        if frac > 0.5 && 1.0 - frac <= tolerance {
            let mut carry = true;
            for d in fraction.iter_mut().rev().chain(digits.iter_mut()) {
                *d += 1;
                if *d < radix { carry = false; break; }
                *d = 0;
            }
            if carry { digits.push(1); }
            while fraction.last() == Some(&0) { fraction.pop(); }
            break;
        }
    }
    let as_char = |d| char::from_digit(d, radix).unwrap();
    out.extend(digits.into_iter().rev().map(as_char));
    if !fraction.is_empty() {
        out.push('.');
        out.extend(fraction.into_iter().map(as_char));
    }
    out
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
        let magnitude=n.abs();
        if magnitude < 1e-6 {
            format!("{n:e}")
        } else if magnitude >= 1e21 {
            format!("{n:e}").replace('e', "e+")
        } else if n == (n as i32) as f64 {
            (n as i32).to_string()
        } else {
            format!("{n}")
        }
    }
}

fn parse_js_float_prefix(s:&str)->f64{
    let t=s.trim_start_matches(js_space);
    let bytes=t.as_bytes();
    let mut i=usize::from(matches!(bytes.first(),Some(b'+'|b'-')));
    if t[i..].starts_with("Infinity"){
        return if t.starts_with('-') {f64::NEG_INFINITY}else{f64::INFINITY}
    }
    while bytes.get(i).is_some_and(u8::is_ascii_digit){i+=1;}
    if bytes.get(i)==Some(&b'.'){
        i+=1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit){i+=1;}
    }
    if matches!(bytes.get(i),Some(b'e'|b'E')){
        let e=i;
        i+=1;
        if matches!(bytes.get(i),Some(b'+'|b'-')){i+=1}
        let start=i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit){i+=1;}
        if i==start{i=e;}
    }
    t[..i].parse().unwrap_or(f64::NAN)
}

fn parse_js_int(s: &str, mut radix: i32) -> f64 {
    let mut t = s.trim_start_matches(js_space);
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
    let radix=radix as u32;
    let len=t.bytes().take_while(|b|(*b as char).is_digit(radix)).count();
    if len==0{return f64::NAN}
    let digits=t[..len].trim_start_matches('0');
    if digits.is_empty(){return sign*0.0}
    if digits.len()>1024{return sign*f64::INFINITY}
    if let Ok(n)=u64::from_str_radix(digits,radix){return sign*n as f64}
    sign * BigInt::parse_digits(digits,radix).map_or(f64::NAN,|n|n.number())
}

#[cfg(test)]
mod budget_grace {
    use super::*;
    use ferrum_html::parse_html;

    fn runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html("<body>"),
            Url::parse("https://test.example/").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn classic_scripts_and_handlers_use_the_task_budget() {
        let mut rt = runtime();
        rt.eval_script("").unwrap();
        assert_eq!(rt.step_budget, TASK_STEP_BUDGET);
        rt.compile_event_handler("return 1", &[]).unwrap();
        assert!(
            rt.step_budget > TASK_STEP_BUDGET - 1024,
            "handlers must run on the task budget, got {}",
            rt.step_budget
        );
    }

    #[test]
    fn a_catch_handler_still_runs_after_the_budget_is_exhausted() {
        let mut rt = runtime();
        rt.eval_script("function burn(){ for(;;){} }").unwrap();
        rt.step_budget = 4_096;
        let outcome = rt.eval_script(
            "var seen=''; try { burn(); } catch (e) { seen = e.name; }",
        );
        assert!(outcome.is_ok(), "the catch handler must complete: {outcome:?}");
        let seen = rt.get_prop(&JsVal::Object(rt.global_obj), "seen").unwrap();
        assert_eq!(rt.val_to_string(&seen), "RangeError");
    }

    #[test]
    fn the_grace_budget_is_granted_once_and_stops_endless_recovery() {
        let mut rt = runtime();
        rt.eval_script("function burn(){ for(;;){} }").unwrap();
        rt.step_budget = 4_096;
        let outcome = rt.eval_script(
            "var spins=0; while (true) { try { burn(); } catch (e) { spins++; } }",
        );
        assert!(outcome.is_err(), "the recovery loop must terminate");
        assert!(matches!(outcome, Err(ref e) if e.to_string().contains("budget")));
        assert_eq!(rt.granted_catch_grace, true);
        assert_eq!(rt.step_budget, 0);
    }

    #[test]
    fn an_exhausted_budget_fails_again_without_a_handler() {
        let mut rt = runtime();
        rt.eval_script("function burn(){ for(;;){} }").unwrap();
        rt.step_budget = 4_096;
        let outcome = rt.eval_script("burn()");
        assert!(matches!(outcome, Err(ref e) if e.contains("RangeError: Script execution budget exceeded")));
        assert_eq!(rt.step_budget, 0);
    }

    #[test]
    fn one_grant_serves_the_whole_unwinding_and_rearms_on_the_next_run() {
        let mut rt = runtime();
        rt.eval_script("function burn(){ for(;;){} }").unwrap();
        rt.step_budget = 4_096;
        let outcome = rt.eval_script(
            "var runs=''; try { burn(); } catch (e) { runs += 'c'; } finally { runs += 'f'; }",
        );
        assert!(outcome.is_ok(), "catch and finally must complete: {outcome:?}");
        let runs = rt.get_prop(&JsVal::Object(rt.global_obj), "runs").unwrap();
        assert_eq!(
            rt.val_to_string(&runs),
            "cf",
            "one bounded budget serves the catch and the finally"
        );
        assert_eq!(rt.granted_catch_grace, true);
        // The next top-level run installs a fresh budget and re-arms it.
        rt.eval_script("").unwrap();
        assert_eq!(rt.granted_catch_grace, false);
        assert_eq!(rt.step_budget, TASK_STEP_BUDGET);
    }
}

#[cfg(test)]
mod shape_layout {
    use super::*;
    use ferrum_html::parse_html;

    fn runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html("<body>"),
            Url::parse("https://test.example/").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn transitions_publish_chain_and_layout() {
        let mut rt = runtime();
        let mut shape = shape::ROOT_SHAPE;
        for (i, key) in ["a", "b", "c"].iter().enumerate() {
            let next = rt.transition_shape(shape, key);
            assert_ne!(next, 0, "transition must publish a shape");
            let child = &rt.shapes[next as usize];
            assert_eq!(child.parent, shape, "parent links the chain");
            assert_eq!(&*child.key, *key, "the chain key is recorded");
            assert_eq!(child.size, i as u32 + 1);
            for (j, earlier) in ["a", "b", "c"][..=i].iter().enumerate() {
                assert_eq!(child.layout.get(*earlier), Some(&(j as u32)));
            }
            shape = next;
        }
    }

    #[test]
    fn equivalent_key_chains_share_one_shape() {
        let mut rt = runtime();
        let walk = |rt: &mut JsRuntime, keys: &[&str]| {
            let mut s = shape::ROOT_SHAPE;
            for key in keys {
                s = rt.transition_shape(s, key);
                assert_ne!(s, 0);
            }
            s
        };
        let first = walk(&mut rt, &["x", "y"]);
        let second = walk(&mut rt, &["x", "y"]);
        assert_eq!(first, second, "identical chains collapse into one shape");
        let reversed = walk(&mut rt, &["y", "x"]);
        assert_ne!(first, reversed, "order matters: layouts differ");
        assert_ne!(
            rt.shapes[first as usize].layout.get("x"),
            rt.shapes[reversed as usize].layout.get("x")
        );
    }

    #[test]
    fn object_key_sequence_matches_shape_layout() {
        let mut rt = runtime();
        rt.eval_script("var o = {p: 1}; o.q = 2; o.r = 3; delete o.p; o.s = 4;")
            .unwrap();
        let id = rt
            .get_prop(&JsVal::Object(rt.global_obj), "o")
            .unwrap();
        let JsVal::Object(oid) = id else {
            panic!("o must be an object");
        };
        let o = &rt.heap[oid.0];
        // delete unshapes the store: the swap-removed sequence no longer
        // matches any published layout.
        assert_eq!(o.shape_id(), 0);
        rt.eval_script("var f = {m: 1, n: 2};").unwrap();
        let id = rt.get_prop(&JsVal::Object(rt.global_obj), "f").unwrap();
        let JsVal::Object(oid) = id else {
            panic!("f must be an object");
        };
        let o = &rt.heap[oid.0];
        let shape = o.shape_id();
        assert_ne!(shape, 0, "literal keys follow the transition chain");
        let last = rt.shapes[shape as usize].size as usize;
        for (i, (k, _)) in o.props.iter().enumerate() {
            assert_eq!(rt.shape_slot(shape, k), Some(i as u32));
        }
        // The terminal shape's chain entry is the last appended key.
        assert_eq!(last, o.props.len());
        assert_eq!(&*rt.shapes[shape as usize].key, "n");
        assert_eq!(rt.shape_slot(shape, "n"), Some(1));
    }
}
