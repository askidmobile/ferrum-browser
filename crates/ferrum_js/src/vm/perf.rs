//! Low-overhead JS execution stage microsecond counters and Long Task attribution.
//!
//! Uses an exclusive active-stage switcher so nested operations (for example
//! `eval` -> microtask checkpoint -> mark-and-sweep GC, or `setTimeout` ->
//! `dispatchEvent`) never double-count elapsed microseconds across categories.

use super::*;
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::Instant;

/// Maximum number of slow-frame / long-task attribution entries retained per tab.
pub const LONG_TASK_RING_CAP: usize = 24;
/// Diagnostic ring capacity for executed timer/idle callbacks (`FERRUM_TIMER_TRACE=1`).
pub const TIMER_TRACE_RING_CAP: usize = 4096;
/// Threshold (`16.7 ms` = `16_700 us`) for recording a 60 FPS frame-budget overrun.
pub const SLOW_FRAME_THRESHOLD_US: u32 = 16_700;
/// W3C Long Tasks threshold (`50.0 ms` = `50_000 us`).
pub const LONG_TASK_THRESHOLD_US: u32 = 50_000;

/// Execution or rendering pipeline stage for telemetry and Long Task attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PerfStage {
    #[default]
    Idle = 0,
    JsEval = 1,
    JsTimers = 2,
    JsRaf = 3,
    JsEvents = 4,
    JsMicrotasksObs = 5,
    JsGc = 6,
    Style = 7,
    Layout = 8,
    Paint = 9,
}

impl PerfStage {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::JsEval,
            2 => Self::JsTimers,
            3 => Self::JsRaf,
            4 => Self::JsEvents,
            5 => Self::JsMicrotasksObs,
            6 => Self::JsGc,
            7 => Self::Style,
            8 => Self::Layout,
            9 => Self::Paint,
            _ => Self::Idle,
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::JsEval => "JS:eval",
            Self::JsTimers => "JS:timer",
            Self::JsRaf => "JS:rAF",
            Self::JsEvents => "JS:event",
            Self::JsMicrotasksObs => "JS:µtask",
            Self::JsGc => "JS:GC",
            Self::Style => "Style",
            Self::Layout => "Layout",
            Self::Paint => "Paint",
        }
    }
}

/// Bounded attribution record for a slow frame (`>= 16.7 ms`) or W3C Long Task (`>= 50 ms`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongTaskRecord {
    pub at_ms: u64,
    pub recorded_at: Instant,
    pub duration_us: u32,
    pub stage: PerfStage,
    pub is_long_task: bool,
    pub detail: String,
}

/// Exclusive JS stage timings accumulated since the last embedder harvest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsTickTelemetry {
    pub eval_us: u32,
    pub timers_us: u32,
    pub raf_us: u32,
    pub events_us: u32,
    pub microtasks_obs_us: u32,
    pub gc_us: u32,
    pub forced_style_us: u32,
    pub forced_layout_us: u32,
}

impl JsTickTelemetry {
    pub fn total_us(&self) -> u32 {
        self.eval_us
            .saturating_add(self.timers_us)
            .saturating_add(self.raf_us)
            .saturating_add(self.events_us)
            .saturating_add(self.microtasks_obs_us)
            .saturating_add(self.gc_us)
    }

    fn add(&mut self, stage: PerfStage, us: u32) {
        match stage {
            PerfStage::JsEval => self.eval_us = self.eval_us.saturating_add(us),
            PerfStage::JsTimers => self.timers_us = self.timers_us.saturating_add(us),
            PerfStage::JsRaf => self.raf_us = self.raf_us.saturating_add(us),
            PerfStage::JsEvents => self.events_us = self.events_us.saturating_add(us),
            PerfStage::JsMicrotasksObs => {
                self.microtasks_obs_us = self.microtasks_obs_us.saturating_add(us);
            }
            PerfStage::JsGc => self.gc_us = self.gc_us.saturating_add(us),
            PerfStage::Style => self.forced_style_us = self.forced_style_us.saturating_add(us),
            PerfStage::Layout => self.forced_layout_us = self.forced_layout_us.saturating_add(us),
            PerfStage::Idle | PerfStage::Paint => {}
        }
    }
}

/// Timing of one `run_scheduled` turn split into the callback itself and the
/// following microtask checkpoint / GC settlement.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScheduledTiming {
    pub callback_us: u32,
    pub settle_us: u32,
}

/// Detailed diagnostic record for one executed scheduled callback
/// (timer, rAF or idle). Only collected when `FERRUM_TIMER_TRACE=1` or
/// `set_timer_trace(true)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TimerTraceRecord {
    pub kind: &'static str,
    pub label: String,
    pub due_ms: f64,
    pub start_ms: f64,
    pub due_latency_ms: f64,
    pub wall_us: u32,
    pub callback_us: u32,
    pub settle_us: u32,
    pub microtasks_us: u32,
    pub gc_us: u32,
    pub style_us: u32,
    pub layout_us: u32,
    pub events_us: u32,
    pub eval_us: u32,
    pub pending: u32,
    pub due_count: u32,
    /// Idle callbacks only: whether the timeout expired and the deadline given.
    pub idle_timeout: bool,
    pub idle_remaining_ms: f64,
}

pub(crate) fn timer_trace_from_env() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        matches!(
            std::env::var("FERRUM_TIMER_TRACE").as_deref(),
            Ok("1") | Ok("on") | Ok("true")
        )
    })
}

#[derive(Default)]
pub(crate) struct JsPerfTracker {
    pub(super) functions: Option<Box<super::quick::profile::Tracker>>,
    pub(super) compile_client: super::quick::pool::Client,
    pub(super) active_stage: PerfStage,
    stage_entered: Option<Instant>,
    pub(super) tick: JsTickTelemetry,
    long_tasks: VecDeque<LongTaskRecord>,
    pub(crate) script_label: Option<String>,
    pub(super) timer_trace: bool,
    pub(super) timer_records: VecDeque<TimerTraceRecord>,
    /// Throttled snapshot backing [`JsRuntime::approx_heap_stats`].
    pub(super) heap_cache: Cell<Option<HeapStatsCache>>,
    /// Number of full heap scans performed by the panel cache (tests).
    #[cfg(test)]
    pub(super) heap_scans: Cell<u32>,
}

impl JsPerfTracker {
    pub(super) fn push_timer_record(&mut self, rec: TimerTraceRecord) {
        if self.timer_records.len() >= TIMER_TRACE_RING_CAP {
            self.timer_records.pop_front();
        }
        self.timer_records.push_back(rec);
    }

    pub(crate) fn push_record(&mut self, mut rec: LongTaskRecord) {
        if rec.detail.chars().count() > 96 {
            let truncated: String = rec.detail.chars().take(93).collect();
            rec.detail = format!("{truncated}...");
        }
        if self.long_tasks.len() >= LONG_TASK_RING_CAP {
            self.long_tasks.pop_front();
        }
        self.long_tasks.push_back(rec);
    }
}

impl JsRuntime {
    /// Sets an optional human-readable URL/label for the currently evaluating
    /// external or inline script so Long Task attribution names the exact script.
    pub fn set_current_script_label(&mut self, label: Option<String>) {
        self.perf.script_label = label;
    }

    /// Executes `f` attributed to `stage`, keeping per-stage counters exclusive
    /// and recording a [`LongTaskRecord`] whenever a top-level JS turn reaches
    /// [`SLOW_FRAME_THRESHOLD_US`] (`16.7 ms`).
    pub(crate) fn with_perf_stage<R>(
        &mut self,
        stage: PerfStage,
        detail: impl FnOnce(&Self) -> String,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let now = Instant::now();
        let prev_stage = self.perf.active_stage;
        if prev_stage != PerfStage::Idle
            && let Some(entered) = self.perf.stage_entered
        {
            let elapsed_us = now
                .saturating_duration_since(entered)
                .as_micros()
                .min(u32::MAX as u128) as u32;
            self.perf.tick.add(prev_stage, elapsed_us);
        }
        let gc_before = self.perf.tick.gc_us;
        self.perf.active_stage = stage;
        self.perf.stage_entered = Some(now);

        let result = f(self);

        let end = Instant::now();
        if let Some(entered) = self.perf.stage_entered {
            let elapsed_us = end
                .saturating_duration_since(entered)
                .as_micros()
                .min(u32::MAX as u128) as u32;
            self.perf.tick.add(self.perf.active_stage, elapsed_us);
        }
        self.perf.active_stage = prev_stage;
        self.perf.stage_entered = (prev_stage != PerfStage::Idle).then_some(end);

        let wall_us = end
            .saturating_duration_since(now)
            .as_micros()
            .min(u32::MAX as u128) as u32;
        let record_stage = prev_stage == PerfStage::Idle
            || matches!(stage, PerfStage::Style | PerfStage::Layout);
        if record_stage && wall_us >= SLOW_FRAME_THRESHOLD_US {
            let gc_delta = self.perf.tick.gc_us.saturating_sub(gc_before);
            let attributed_stage = if stage != PerfStage::JsGc && gc_delta > wall_us / 2 {
                PerfStage::JsGc
            } else {
                stage
            };
            let mut label = detail(self);
            if stage != PerfStage::JsGc && gc_delta >= 5_000 {
                label = format!("{label} (+GC {:.1}ms)", gc_delta as f64 / 1000.0);
            }
            let at_ms = end.saturating_duration_since(self.start_instant).as_millis() as u64;
            self.perf.push_record(LongTaskRecord {
                at_ms,
                recorded_at: end,
                duration_us: wall_us,
                stage: attributed_stage,
                is_long_task: wall_us >= LONG_TASK_THRESHOLD_US,
                detail: label,
            });
        }
        result
    }

    pub(crate) fn current_script_perf_detail(&self) -> String {
        if let Some(label) = &self.perf.script_label
            && !label.is_empty()
        {
            return shorten_url_tail(label);
        }
        if let Some(nid) = self.current_script
            && let Some(src) = self.doc.get_attribute(nid, "src")
            && !src.is_empty()
        {
            return shorten_url_tail(&src);
        }
        String::from("inline <script>")
    }

    pub(crate) fn fn_perf_detail(&self, cb: ObjId, prefix: &str) -> String {
        if let Some(obj) = self.heap.get(cb.0)
            && let ObjectKind::Function(func) = &obj.kind
        {
            let name: &str = match func {
                JsFunction::Native { name, .. } => name,
                JsFunction::User { ast, .. } => ast.name.as_deref().unwrap_or(""),
                JsFunction::Bound(_) => "bound",
                JsFunction::WasmExport(w) => w.export_name.as_str(),
                JsFunction::Forward(_) => "",
            };
            if !name.is_empty() {
                return format!("{prefix} ({name})");
            }
        }
        String::from(prefix)
    }

    /// Diagnostic label with bound-function unwrapping and script/line info.
    pub(crate) fn fn_trace_label(&self, cb: ObjId, prefix: &str) -> String {
        let mut id = cb;
        let mut bound = false;
        for _ in 0..8 {
            match self.heap.get(id.0).map(|o| &o.kind) {
                Some(ObjectKind::Function(JsFunction::Bound(b))) => {
                    bound = true;
                    id = b.target;
                }
                _ => break,
            }
        }
        let Some(obj) = self.heap.get(id.0) else {
            return format!("{prefix} (<freed>)");
        };
        let ObjectKind::Function(func) = &obj.kind else {
            return format!("{prefix} (<not function>)");
        };
        let (name, location) = match func {
            JsFunction::Native { name, .. } => ((*name).to_owned(), String::new()),
            JsFunction::User { ast, .. } => {
                let name = ast
                    .name
                    .clone()
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| String::from("anonymous"));
                let location = ast
                    .source
                    .as_ref()
                    .map(|src| {
                        let url = src
                            .origin
                            .resolved_url()
                            .map(shorten_url_tail)
                            .unwrap_or_default();
                        let line = src.origin.line_col(src.start).0;
                        if url.is_empty() {
                            format!(":{}", line)
                        } else {
                            format!("@{url}:{line}")
                        }
                    })
                    .unwrap_or_default();
                (name, location)
            }
            JsFunction::Bound(_) => (String::from("bound"), String::new()),
            JsFunction::WasmExport(w) => (w.export_name.clone(), String::from("@wasm")),
            JsFunction::Forward(_) => (String::from("forward"), String::new()),
        };
        let bound_tag = if bound { "bound:" } else { "" };
        let text = format!("{prefix} ({bound_tag}{name}{location})");
        text.chars().take(160).collect()
    }
}

/// Accounting snapshot of one runtime's JS heap: own objects, out-of-line
/// property tables, string buffers, dense array elements, lexical
/// environments and the deferred-release queue are scanned exactly; dedicated
/// workers contribute their last published snapshot (requested on demand, not
/// blocking on a busy worker). `peak_*` values are high-water marks since
/// runtime creation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeapMemoryStats {
    pub live_objects: usize,
    pub live_envs: usize,
    pub heap_pages: usize,
    pub heap_slots: usize,
    pub heap_span_slots: usize,
    pub peak_live_objects: usize,
    pub peak_heap_pages: usize,
    /// Object-arena pages: slot storage plus chunk metadata.
    pub object_bytes: u64,
    /// Out-of-line property table entries and promoted hash indexes.
    pub prop_bytes: u64,
    /// Out-of-line string buffers, deduplicated per shared allocation.
    pub string_bytes: u64,
    /// Dense array element buffers and sparse-hole index storage.
    pub array_bytes: u64,
    /// Lexical environment slots and binding tables.
    pub env_bytes: u64,
    /// Other accounted payloads: ArrayBuffer/Canvas backing stores, v2
    /// descriptors, boxed kind payloads, retained freelist buffers and the
    /// runtime's bounded GC string-dedup scratch table.
    pub other_bytes: u64,
    /// Retired buffers and page allocations still owned by the deferred
    /// release queue (drained outside the GC pause). Payloads inside wholly
    /// dead pages are destroyed as part of page release and are not charged
    /// separately until the queue drains.
    pub deferred_bytes: u64,
    pub deferred_buffers: usize,
    pub deferred_pages: usize,
    /// Last heap totals published by dedicated workers owned by this runtime.
    /// A refresh is requested on demand when [`JsRuntime::heap_memory_stats`]
    /// runs directly or when the Performance panel refreshes its own cached
    /// snapshot (a cache hit in [`JsRuntime::approx_heap_stats`] does not ask
    /// workers again), so worker totals can lag behind the owning runtime's
    /// exact own-heap scan by a few hundred milliseconds or until a busy
    /// worker's next turn.
    pub worker_objects: usize,
    pub worker_bytes: u64,
    /// Total accounted payload bytes: own components + deferred queue +
    /// workers (allocator metadata is not included).
    pub total_bytes: u64,
}

impl HeapMemoryStats {
    /// Bytes owned by this runtime itself, excluding dedicated workers.
    #[inline]
    pub fn own_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.worker_bytes)
    }
}

/// Accumulator shared by the on-demand scan and the GC mark phase.
pub(crate) struct HeapAccountAcc {
    pub prop_bytes: u64,
    pub string_bytes: u64,
    pub array_bytes: u64,
    pub env_bytes: u64,
    pub other_bytes: u64,
    seen_strings: FxHashSet<usize>,
    seen_buffers: FxHashSet<*const ()>,
}

impl Default for HeapAccountAcc {
    fn default() -> Self {
        Self {
            prop_bytes: 0,
            string_bytes: 0,
            array_bytes: 0,
            env_bytes: 0,
            other_bytes: 0,
            seen_strings: fx_hash_set(),
            seen_buffers: fx_hash_set(),
        }
    }
}

/// Minimum capacity kept by the reusable string-dedup table between scans.
pub(crate) const SEEN_STRINGS_MIN_RETAINED_CAPACITY: usize = 256;

impl HeapAccountAcc {
    /// Clears the accumulators while retaining a bounded `seen_strings` table
    /// so repeated GC cycles reuse its allocation. Clearing is O(capacity),
    /// so a table much larger than the last scan's string count is replaced
    /// instead of cleared, keeping both retained memory and clear cost
    /// proportional to live strings.
    pub(crate) fn reset(&mut self) {
        self.prop_bytes = 0;
        self.string_bytes = 0;
        self.array_bytes = 0;
        self.env_bytes = 0;
        self.other_bytes = 0;
        self.seen_buffers.clear();
        let live = self.seen_strings.len();
        let retain = live.max(SEEN_STRINGS_MIN_RETAINED_CAPACITY);
        if self.seen_strings.capacity() > retain.saturating_mul(4) {
            self.seen_strings = crate::value::fx_hash_set_with_capacity(retain);
        } else {
            self.seen_strings.clear();
        }
    }

    /// Shrinks oversized dedup tables after a scan so a one-off allocation
    /// peak does not stay resident.
    pub(crate) fn shrink_seen_strings(&mut self) {
        if self.seen_buffers.capacity() > 4096 {
            self.seen_buffers.shrink_to(256);
        }
        let live = self.seen_strings.len();
        let retain = live.max(SEEN_STRINGS_MIN_RETAINED_CAPACITY);
        if self.seen_strings.capacity() > retain.saturating_mul(4) {
            self.seen_strings.shrink_to(retain);
        }
    }

    /// Approximate heap bytes retained by the reusable dedup table (bucket
    /// entries plus hashbrown control bytes). The table is bounded by
    /// [`Self::shrink_seen_strings`] and [`Self::reset`], and reported in
    /// [`HeapMemoryStats::other_bytes`].
    pub(crate) fn retained_bytes(&self) -> u64 {
        let capacity = self.seen_strings.capacity();
        (capacity.saturating_mul(std::mem::size_of::<usize>() + 1)) as u64
    }

    /// Number of unique long-string allocations seen in the current scan.
    #[cfg(test)]
    pub(crate) fn seen_strings_len(&self) -> usize {
        self.seen_strings.len()
    }

    /// Capacity of the reusable string-dedup table (diagnostics and tests).
    #[cfg(test)]
    pub(crate) fn seen_strings_capacity(&self) -> usize {
        self.seen_strings.capacity()
    }

    #[inline]
    pub(crate) fn add_string(&mut self, value: &JsString) {
        if let Some(id) = value.allocation_ptr()
            // Raw aligned addresses share low hash bits; mix before dedup.
            && self.seen_strings.insert(crate::value::mix_address(id))
        {
            self.string_bytes = self
                .string_bytes
                .saturating_add(value.buffer_bytes() as u64);
        }
    }

    /// Charges one local ArrayBuffer backing store once per distinct pointer.
    /// Wrappers (`buffer_objects` registry) and standalone typed-array views
    /// may observe the same storage; only the first caller counts it.
    #[inline]
    pub(crate) fn add_buffer(&mut self, key: *const (), len: usize) {
        if self.seen_buffers.insert(key) {
            self.other_bytes = self.other_bytes.saturating_add(len as u64);
        }
    }
}

#[inline]
pub(crate) fn account_value(value: &JsVal, acc: &mut HeapAccountAcc) {
    match value {
        JsVal::Str(s) => acc.add_string(s),
        JsVal::Symbol(s) => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (2 * std::mem::size_of::<usize>() + s.len()) as u64,
            );
        }
        _ => {}
    }
}

/// Per-object out-of-line headers: property-table capacity and sparse index.
pub(crate) fn account_object_header(obj: &JsObject, acc: &mut HeapAccountAcc) {
    acc.prop_bytes = acc
        .prop_bytes
        .saturating_add(obj.props.accounted_bytes() as u64);
    if let Some(sparse) = obj.sparse.as_deref() {
        acc.array_bytes = acc.array_bytes.saturating_add(
            (std::mem::size_of::<SparseArray>()
                + sparse.holes.capacity() * std::mem::size_of::<usize>())
                as u64,
        );
    }
}

/// Kind-specific payload bytes other than dense array elements. Kept separate
/// so the GC mark phase can account arrays inside its existing element walk
/// without visiting them twice.
pub(crate) fn account_kind_extra(kind: &ObjectKind, acc: &mut HeapAccountAcc) {
    match kind {
        ObjectKind::RawJson(s) | ObjectKind::StringIterator { text: s, .. } => acc.add_string(s),
        ObjectKind::Arguments { names, .. } => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (names.len() * std::mem::size_of::<Option<JsString>>()) as u64,
            );
            for name in names.iter().flatten() {
                acc.add_string(name);
            }
        }
        ObjectKind::Function(JsFunction::Bound(b)) => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (std::mem::size_of::<BoundFunction>()
                    + b.bound_args.capacity() * std::mem::size_of::<JsVal>())
                    as u64,
            );
            account_value(&b.bound_this, acc);
            for arg in &b.bound_args {
                account_value(arg, acc);
            }
        }
        ObjectKind::Function(JsFunction::WasmExport(w)) => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (std::mem::size_of::<WasmExportFn>() + w.export_name.capacity()) as u64,
            );
        }
        ObjectKind::Promise(p) => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (std::mem::size_of::<PromiseData>()
                    + p.reactions.capacity() * std::mem::size_of::<PromiseReaction>())
                    as u64,
            );
            if let PromiseState::Fulfilled(v) | PromiseState::Rejected(v) = &p.state {
                account_value(v, acc);
            }
        }
        ObjectKind::PerformanceList(entries) => {
            acc.other_bytes = acc.other_bytes.saturating_add(
                (entries.capacity() * std::mem::size_of::<crate::performance::Entry>()) as u64,
            );
        }
        ObjectKind::WasmMemory(mem) => {
            // A non-shared Wasm memory owns its backing store from creation;
            // the ArrayBuffer wrapper joins the registry only once `.buffer`
            // has been read. `add_buffer` dedups by the same `Rc` pointer the
            // wrapper's `Storage::key` reports.
            if let Some(data) = mem.local_data() {
                let len = data.borrow().len();
                acc.add_buffer(std::rc::Rc::as_ptr(&data).cast(), len);
            }
        }
        ObjectKind::TypedArray { view, .. } | ObjectKind::DataView { view } => {
            // A standalone typed array/DataView owns its backing `Storage`
            // without a separate ArrayBuffer wrapper object. Charge it once
            // per distinct storage pointer; shared blocks are not owned by
            // this runtime. The same storage may also be registered in
            // `buffer_objects` when a wrapper exists, and `add_buffer` dedups.
            if !view.buffer.is_shared() {
                acc.add_buffer(view.buffer.key(), view.buffer.len());
            }
        }
        _ => {}
    }
}

/// Adds the out-of-line storage owned by one dense array to the accumulator.
pub(crate) fn account_array_items(items: &ArrayPayload, acc: &mut HeapAccountAcc) {
    acc.array_bytes = acc.array_bytes.saturating_add(items.heap_bytes() as u64);
    if let ArrayPayload::Values(values) = items {
        for item in values {
            account_value(item, acc);
        }
    }
}

/// Adds the out-of-line storage owned by one object to the accumulator.
pub(crate) fn account_object(obj: &JsObject, acc: &mut HeapAccountAcc) {
    account_object_header(obj, acc);
    obj.props.for_each_entry(|key, slot| {
        acc.add_string(key);
        account_value(&slot.value, acc);
    });
    if let ObjectKind::Array(items) = &obj.kind {
        account_array_items(items, acc);
    } else {
        account_kind_extra(&obj.kind, acc);
    }
}

/// Adds the binding table and string payloads owned by one lexical scope.
pub(crate) fn account_env(env: &LexEnv, acc: &mut HeapAccountAcc) {
    acc.env_bytes = acc
        .env_bytes
        .saturating_add(env.bindings.accounted_bytes() as u64);
    env.bindings.for_each_entry(|key, entry| {
        acc.add_string(key);
        account_value(&entry.val, acc);
    });
}

impl JsRuntime {
    /// Enables or disables the diagnostic timer/idle trace ring
    /// (`FERRUM_TIMER_TRACE=1` enables it for every new runtime).
    pub fn set_timer_trace(&mut self, enabled: bool) {
        self.perf.timer_trace = enabled;
        if !enabled {
            self.perf.timer_records.clear();
        }
    }

    /// Drains the diagnostic timer/idle trace ring (oldest first).
    pub fn take_timer_trace(&mut self) -> Vec<TimerTraceRecord> {
        self.perf.timer_records.drain(..).collect()
    }

    /// Drains and resets the accumulated per-stage JS microsecond counters.
    pub fn take_js_tick_telemetry(&mut self) -> JsTickTelemetry {
        std::mem::take(&mut self.perf.tick)
    }

    /// Appends an externally measured slow stage (e.g. Style, Layout, or Paint
    /// from `Tab`) into the bounded Long Task attribution ring.
    pub fn record_external_long_task(&mut self, stage: PerfStage, duration_us: u32, detail: String) {
        if duration_us < SLOW_FRAME_THRESHOLD_US {
            return;
        }
        let now = Instant::now();
        let at_ms = now.saturating_duration_since(self.start_instant).as_millis() as u64;
        self.perf.push_record(LongTaskRecord {
            at_ms,
            recorded_at: now,
            duration_us,
            stage,
            is_long_task: duration_us >= LONG_TASK_THRESHOLD_US,
            detail,
        });
    }

    /// Returns the monotonic `Instant` origin of this runtime's document clock.
    #[inline]
    pub fn clock_origin(&self) -> Instant {
        self.start_instant
    }

    /// Returns a snapshot of the bounded slow-frame / Long Task ring (oldest first).
    pub fn long_tasks(&self) -> &VecDeque<LongTaskRecord> {
        &self.perf.long_tasks
    }

    /// Clears all recorded slow-frame / Long Task entries.
    pub fn clear_long_tasks(&mut self) {
        self.perf.long_tasks.clear();
    }

    /// Live JS object count (including owned workers) and accounted heap
    /// bytes for the Performance panel and telemetry. This walks occupied
    /// slots and charges the actual out-of-line property tables, string
    /// buffers, array elements, environments, deferred queue and worker
    /// heaps. Own-heap numbers are exact for the moment of the scan; worker
    /// totals are the last snapshot published by each worker (a refresh is
    /// requested when the own-heap cache refreshes).
    ///
    /// The own-heap scan is throttled to `HEAP_STATS_CACHE_MS` (250 ms, 4 Hz)
    /// and a collection invalidates the cache, so an open panel never walks
    /// the whole heap on every frame while still reflecting the swept heap on
    /// its next refresh. [`Self::heap_memory_stats`] remains exact for the
    /// runtime's own heap and unthrottled.
    pub fn approx_heap_stats(&self) -> (u32, u64) {
        let (own_objects, own_bytes) = self.panel_heap_own();
        let (worker_objects, worker_bytes) = self.workers.heap_totals();
        let objects = own_objects
            .saturating_add(worker_objects)
            .min(u32::MAX as usize) as u32;
        (objects, own_bytes.saturating_add(worker_bytes))
    }

    /// Cached `(live_objects, own_bytes)` pair for the Performance panel.
    fn panel_heap_own(&self) -> (usize, u64) {
        // `completed_at` is only called after a scan, so the TTL starts when
        // the snapshot is complete rather than when the scan started.
        self.panel_heap_own_with(Instant::now, Instant::now)
    }

    /// Testable core of [`Self::panel_heap_own`]: `now` decides cache
    /// freshness, and `completed_at` supplies the timestamp stored after a
    /// fresh scan. Production passes both as `Instant::now`.
    fn panel_heap_own_with(
        &self,
        now: impl FnOnce() -> Instant,
        completed_at: impl FnOnce() -> Instant,
    ) -> (usize, u64) {
        let now = now();
        if let Some(cache) = self.perf.heap_cache.get()
            && cache.is_fresh(now)
        {
            return (cache.objects, cache.bytes);
        }
        let own = self.scan_panel_heap_own();
        self.perf.heap_cache.set(Some(HeapStatsCache {
            at: completed_at(),
            objects: own.0,
            bytes: own.1,
        }));
        own
    }

    /// Uncached own-heap scan for the panel. Storing the cache entry (and its
    /// post-scan timestamp) is left to [`Self::panel_heap_own_with`].
    fn scan_panel_heap_own(&self) -> (usize, u64) {
        // A collection invalidates the cache, so the next panel refresh
        // always sees the swept heap instead of a pre-GC snapshot.
        #[cfg(test)]
        self.perf
            .heap_scans
            .set(self.perf.heap_scans.get().saturating_add(1));
        let stats = self.heap_memory_stats();
        (stats.live_objects, stats.own_bytes())
    }

    /// Drops the cached [`Self::approx_heap_stats`] snapshot, forcing the
    /// next call to recompute (called after a collection so the swept heap is
    /// reflected without waiting for the cache interval).
    pub(crate) fn invalidate_heap_stats_cache(&self) {
        self.perf.heap_cache.set(None);
    }
}

/// Cached result of a Performance-panel heap scan: objects and bytes owned by
/// this runtime only (worker totals are appended from their published
/// snapshots).
#[derive(Clone, Copy)]
pub(crate) struct HeapStatsCache {
    at: Instant,
    objects: usize,
    bytes: u64,
}

/// Minimum interval between cached heap scans for the Performance panel.
pub(crate) const HEAP_STATS_CACHE_MS: u64 = 250;

impl HeapStatsCache {
    #[inline]
    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at).as_millis() < HEAP_STATS_CACHE_MS as u128
    }
}

pub(crate) fn shorten_url_tail(raw: &str) -> String {
    let trimmed = raw.split('#').next().unwrap_or(raw);
    let no_query = trimmed.split('?').next().unwrap_or(trimmed);
    if let Some(last) = no_query.rsplit('/').find(|seg| !seg.is_empty())
        && last.len() <= 48
        && !last.ends_with(':')
    {
        return last.to_owned();
    }
    trimmed.chars().take(48).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};
    use std::time::Duration;

    fn runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html("<body></body>"),
            Url::parse("https://test.example/").unwrap(),
            HttpClient::new(),
        )
    }

    #[test]
    fn panel_heap_stats_are_cached_with_ttl_after_scan_and_refresh_after_collection() {
        let mut rt = runtime();
        rt.eval_script(
            "globalThis.keep = []; for (let i = 0; i < 400; i++) keep.push({ i, label: 'item-' + i + '-long-payload' });",
        )
        .unwrap();
        rt.collect_garbage();
        rt.perf.heap_cache.set(None);
        rt.perf.heap_scans.set(0);

        let t0 = Instant::now();
        let scan_done = t0 + Duration::from_millis(50);
        let first = rt.panel_heap_own_with(|| t0, || scan_done);
        assert_eq!(rt.perf.heap_scans.get(), 1, "a cold panel read scans once");
        assert!(first.0 > 0 && first.1 > 0);
        let cache = rt.perf.heap_cache.get().expect("panel snapshot must be cached");
        assert_eq!(
            cache.at, scan_done,
            "cache TTL must start when the scan completes, not when it starts"
        );
        assert_eq!((cache.objects, cache.bytes), first);

        // A read inside the TTL window reuses the stored snapshot.
        let inside = scan_done + Duration::from_millis(HEAP_STATS_CACHE_MS - 1);
        let cached = rt.panel_heap_own_with(|| inside, || panic!("cache hit must not rescan"));
        assert_eq!(cached, first);
        assert_eq!(rt.perf.heap_scans.get(), 1, "cached panel reads must not rescan");

        // At the TTL boundary the snapshot is stale and scanned again.
        let boundary = scan_done + Duration::from_millis(HEAP_STATS_CACHE_MS);
        let refreshed = rt.panel_heap_own_with(|| boundary, || boundary);
        assert_eq!(rt.perf.heap_scans.get(), 2, "expired panel snapshot rescans");
        let exact = rt.heap_memory_stats();
        assert_eq!(refreshed.0, exact.live_objects);
        assert_eq!(refreshed.1, exact.own_bytes());

        // A collection invalidates the cache so the swept heap is reflected
        // on the next panel refresh without waiting for the TTL.
        rt.eval_script("keep.length = 10;").unwrap();
        rt.collect_garbage();
        assert!(
            rt.perf.heap_cache.get().is_none(),
            "a collection must drop the cached panel snapshot"
        );
        let after_gc = rt.panel_heap_own_with(|| boundary, || boundary);
        assert_eq!(rt.perf.heap_scans.get(), 3, "post-GC panel read scans once");
        let exact_after = rt.heap_memory_stats();
        assert_eq!(after_gc.0, exact_after.live_objects);
        assert_eq!(after_gc.1, exact_after.own_bytes());
        assert!(after_gc.0 < first.0, "swept heap must report fewer objects");
    }

    #[test]
    fn buffer_accounting_charges_each_backing_store_once() {
        let mut acc = HeapAccountAcc::default();
        let key = 0x1234usize as *const ();
        acc.add_buffer(key, 4096);
        acc.add_buffer(key, 4096);
        assert_eq!(acc.other_bytes, 4096, "aliases must not double-charge");
        acc.add_buffer(0x5678usize as *const (), 256);
        assert_eq!(acc.other_bytes, 4096 + 256);
        acc.reset();
        assert_eq!(acc.other_bytes, 0);
        acc.add_buffer(key, 4096);
        assert_eq!(acc.other_bytes, 4096, "reset must clear seen buffers");
    }

    #[test]
    fn wasm_memory_backing_is_charged_before_its_buffer_is_read() {
        let mut rt = runtime();
        let before = rt.heap_memory_stats().total_bytes;
        rt.eval_script("globalThis.mem = new WebAssembly.Memory({ initial: 16 });")
            .unwrap();
        let page = 16 * 64 * 1024;
        let created = rt.heap_memory_stats().total_bytes;
        assert!(
            created.saturating_sub(before) >= page,
            "a Wasm memory must be accounted from creation, before `.buffer` is read"
        );
        rt.eval_script("globalThis.view = new Uint8Array(mem.buffer);")
            .unwrap();
        let wrapped = rt.heap_memory_stats().total_bytes;
        assert!(
            wrapped < created.saturating_add(page),
            "the `.buffer` wrapper must not charge the backing store twice"
        );
    }

    #[test]
    fn heap_accounting_reset_clears_all_counters_and_reuses_small_string_table() {
        let mut acc = HeapAccountAcc::default();
        for id in 0..512usize {
            assert!(acc.seen_strings.insert(crate::value::mix_address(id + 1)));
        }
        let capacity = acc.seen_strings_capacity();
        assert!(capacity >= 512);
        acc.prop_bytes = 1;
        acc.string_bytes = 2;
        acc.array_bytes = 3;
        acc.env_bytes = 4;
        acc.other_bytes = 5;
        acc.reset();
        assert_eq!(
            (
                acc.prop_bytes,
                acc.string_bytes,
                acc.array_bytes,
                acc.env_bytes,
                acc.other_bytes
            ),
            (0, 0, 0, 0, 0),
            "reset must clear every accumulator"
        );
        assert_eq!(acc.seen_strings_len(), 0);
        assert_eq!(
            acc.seen_strings_capacity(),
            capacity,
            "a normal-size dedup table is retained for reuse"
        );
        for id in 0..512usize {
            assert!(acc.seen_strings.insert(crate::value::mix_address(id + 1)));
        }
        assert_eq!(
            acc.seen_strings_capacity(),
            capacity,
            "reinserting the same count must reuse the retained table"
        );
    }

    #[test]
    fn seen_strings_table_shrinks_after_a_peak() {
        let mut acc = HeapAccountAcc::default();
        for id in 0..16_384usize {
            acc.seen_strings.insert(crate::value::mix_address(id + 1));
        }
        let peak = acc.seen_strings_capacity();
        assert!(peak > SEEN_STRINGS_MIN_RETAINED_CAPACITY * 8);
        // Simulate a scan where only a handful of strings survive.
        acc.seen_strings.retain(|id| {
            *id == crate::value::mix_address(1) || *id == crate::value::mix_address(2)
        });
        acc.shrink_seen_strings();
        let shrunk = acc.seen_strings_capacity();
        assert!(shrunk < peak / 4, "peak table must shrink: peak={peak} shrunk={shrunk}");
        assert!(shrunk <= SEEN_STRINGS_MIN_RETAINED_CAPACITY * 4);
        assert_eq!(acc.seen_strings_len(), 2);

        // reset() also avoids clearing an oversized table and returns to a
        // bounded capacity.
        for id in 0..16_384usize {
            acc.seen_strings.insert(crate::value::mix_address(id + 100));
        }
        let big = acc.seen_strings_capacity();
        acc.seen_strings.retain(|_| false);
        acc.reset();
        assert_eq!(acc.seen_strings_len(), 0);
        assert!(acc.seen_strings_capacity() < big / 4);
        assert!(acc.seen_strings_capacity() <= SEEN_STRINGS_MIN_RETAINED_CAPACITY * 4);
    }

    #[test]
    fn gc_heap_accounting_keeps_fx_string_table_bounded_and_reusable() {
        let mut rt = runtime();
        rt.eval_script(
            "globalThis.strings = []; for (let i = 0; i < 400; i++) strings.push('accounted-long-string-' + i + '-padding-padding');",
        )
        .unwrap();
        rt.collect_garbage();
        let seen = rt.gc_heap_acc.seen_strings_len();
        assert!(seen > 0, "long strings must enter the dedup table");
        assert!(rt.gc_stats().last_memory.string_bytes > 0);
        let capacity = rt.gc_heap_acc.seen_strings_capacity();
        let bound = seen.max(SEEN_STRINGS_MIN_RETAINED_CAPACITY).saturating_mul(4);
        assert!(
            capacity >= seen && capacity <= bound,
            "dedup capacity {capacity} for {seen} strings exceeds bound {bound}"
        );

        // A second collection with the same live strings stays within the
        // same bound (the retained table is reused).
        rt.collect_garbage();
        assert_eq!(rt.gc_heap_acc.seen_strings_len(), seen);
        assert!(rt.gc_heap_acc.seen_strings_capacity() <= bound);

        // Dropping the strings shrinks the retained scratch table instead of
        // pinning the old peak.
        rt.eval_script("globalThis.strings = [];").unwrap();
        rt.collect_garbage();
        let small_seen = rt.gc_heap_acc.seen_strings_len();
        assert!(small_seen < seen, "collected strings must leave the dedup set");
        let shrunk = rt.gc_heap_acc.seen_strings_capacity();
        let small_bound = small_seen
            .max(SEEN_STRINGS_MIN_RETAINED_CAPACITY)
            .saturating_mul(4);
        assert!(
            shrunk <= small_bound,
            "peak dedup table must shrink after drop: {shrunk} > {small_bound}"
        );
    }

    #[test]
    fn automatic_collection_accounts_long_strings_with_bounded_scratch() {
        let mut rt = runtime();
        rt.eval_script(
            "globalThis.autoLong = []; for (let i = 0; i < 5000; i++) autoLong.push({ i, s: 'auto-long-string-' + i + '-payload-padding' });",
        )
        .unwrap();
        rt.maybe_collect_garbage();
        let stats = rt.gc_stats();
        assert!(stats.collections >= 1, "expected an automatic collection: {stats:?}");
        let seen = rt.gc_heap_acc.seen_strings_len();
        assert!(seen > 0, "automatic GC must account long strings: {stats:?}");
        let capacity = rt.gc_heap_acc.seen_strings_capacity();
        let bound = seen.max(SEEN_STRINGS_MIN_RETAINED_CAPACITY).saturating_mul(4);
        assert!(
            capacity <= bound,
            "automatic GC retained oversized scratch: {capacity} > {bound} (seen {seen})"
        );
    }
}
