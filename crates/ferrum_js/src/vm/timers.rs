//! Timer and frame callback queues. IDs are looked up at delivery time so
//! one callback can cancel another even when both are already due.
use super::*;
use std::collections::BTreeMap;

const CAPACITY: usize = 16_384;
/// Slice length for an interactive visible frame shared by timers, rAF,
/// microtask checkpoints, observers and idle work.
const INTERACTIVE_FRAME_BUDGET_MS: f64 = 8.;
/// Slice length for a visible page that is still loading. The host tick
/// repeats every 12 ms while loading, so drains of the same length hand
/// the frame and input back between portions instead of monopolizing the
/// thread until the whole queue is empty.
const LOADING_FRAME_BUDGET_MS: f64 = 12.;

#[derive(Clone)]
pub struct TimerTask {
    pub callback: ObjId,
    pub fire_at_ms: f64,
    pub interval_ms: Option<f64>,
    pub(super) nesting: u8,
    pub(crate) realm: u16,
}

#[derive(Default)]
pub(super) struct Scheduling {
    nesting: u8,
    /// First regular scroll turn in which frame work displaced timers.
    pub(super) timer_wait_since: Option<f64>,
    idle: BTreeMap<u32, (ObjId, f64, u16)>,
    raf_realms: HashMap<u32, u16>,
    deferred_for_paint: bool,
    idle_deferred: Option<u32>,
}
impl Scheduling {
    /// A long callback may have produced a visible update even when the
    /// turn began with no rAF, animation or video demand. Give the host a
    /// chance to present it before idle work and the extra task drain.
    /// Never defer two successive opportunities, even on a busy page.
    pub(super) fn yield_for_paint(&mut self, changed: bool, elapsed_ms: f64) -> bool {
        self.deferred_for_paint = !self.deferred_for_paint && changed && elapsed_ms >= 8.;
        self.deferred_for_paint
    }

    pub(super) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.idle.values().map(|v| v.0)
    }
    pub(super) fn busy(&self) -> bool {
        !self.idle.is_empty()
    }
    pub(crate) fn raf_realm(&self, id: u32) -> u16 {
        self.raf_realms.get(&id).copied().unwrap_or(0)
    }
    pub(crate) fn discard_realm(&mut self, realm: u16) {
        self.idle.retain(|_, (_, _, r)| *r != realm);
        self.raf_realms.retain(|_, r| *r != realm);
    }
}

fn callback(rt: &mut JsRuntime, a: &[JsVal]) -> Result<ObjId, JsVal> {
    if let Some(&JsVal::Object(id)) = a.first()
        && rt.is_callable(id)
    {
        return Ok(id);
    }
    Err(rt.throw_str("TypeError: expected a function"))
}
impl JsRuntime {
    pub(crate) fn discard_realm_tasks(&mut self, realm: u16) {
        self.timers.retain(|_, task| task.realm != realm);
        if let Some(doc_root) = self.realms.meta(realm).map(|m| m.document_root) {
            // Drop host-created selection state for the discarded document
            // (even when its `Selection` wrapper was never materialized) so
            // `doc_root`/its owned range slot no longer pin the removed node.
            crate::selection::discard_document(self, doc_root);
        }
        self.raf_queue
            .retain(|id, _| self.scheduling.raf_realm(*id) != realm);
        self.scheduling.discard_realm(realm);
        self.modules.discard_realm(realm);
        self.workers.discard_realm(realm);
        self.realtime.discard_realm(realm, &self.heap);
        self.channels.discard_realm(realm, &self.heap);
        self.indexed.discard_realm(realm, &self.heap);
        self.animations.discard_realm(realm, &self.heap);
        self.view_transition.discard_realm(realm, &self.heap);
        self.queries.discard_realm(realm);
        self.view.observers.discard_realm(realm, &self.heap);
        self.image_tasks.discard_realm(realm, &self.heap);
        self.requests
            .discard_realm(realm, &self.heap, &mut self.transfers);
        self.streams.discard_realm(realm, &self.heap);
        crate::file_reader::discard_realm(self, realm);
        crate::events::discard_realm_signals(self, realm);
        self.discard_realm_waiters(realm);
        let doc_root = self.realms.meta(realm).map(|m| m.document_root);
        self.media.discard_realm(realm, &self.doc, doc_root);
    }
    pub(crate) fn install_timers(&mut self) {
        install(self);
    }
    fn task_id(&mut self) -> Result<u32, JsVal> {
        if self.timers.len() + self.raf_queue.len() + self.scheduling.idle.len() >= CAPACITY {
            return Err(self.throw_str("QuotaExceededError: too many scheduled callbacks"));
        }
        loop {
            let id = self.next_timer_id;
            self.next_timer_id = id.wrapping_add(1).max(1);
            if id != 0
                && !self.timers.contains_key(&id)
                && !self.raf_queue.contains_key(&id)
                && !self.scheduling.idle.contains_key(&id)
            {
                return Ok(id);
            }
        }
    }

    fn run_scheduled(&mut self, cb: ObjId, args: &[JsVal], label: &str) -> ScheduledTiming {
        let traced = self.perf.timer_trace;
        let t0 = traced.then(Instant::now);
        // An animation frame can materialize an entire component tree in
        // one callback. Preserve a finite limit on all scheduled scripts.
        self.install_budget(self.task_budget());
        let this = if label == "Timer" {
            JsVal::Object(self.global_obj)
        } else {
            JsVal::Undefined
        };
        if let Err(err) = self.call_function(cb, this, args)
            && !crate::interrupt::requested()
        {
            let msg = match crate::errors::console_stack(self, &err) {
                Some(stack) if !stack.is_empty() => stack,
                _ => self.format_console_val(&err, 0),
            };
            self.push_console_entry(ConsoleEntry {
                level: LogLevel::Error,
                text: format!("{label} Error: {msg}"),
            });
        }
        let t1 = traced.then(Instant::now);
        if !crate::interrupt::requested() {
            self.drain_microtasks_reclaiming();
            if self.allocs_since_gc >= 65_536 {
                self.maybe_collect_garbage();
            }
        }
        let t2 = traced.then(Instant::now);
        let mut timing = ScheduledTiming::default();
        if let (Some(t0), Some(t1), Some(t2)) = (t0, t1, t2) {
            let us = |d: std::time::Duration| d.as_micros().min(u128::from(u32::MAX)) as u32;
            timing.callback_us = us(t1.saturating_duration_since(t0));
            timing.settle_us = us(t2.saturating_duration_since(t1));
        }
        timing
    }

    // Leave time for rendering and input on every visible page, even when
    // no rAF, animation or media demand exists yet: timers and microtasks
    // can still mutate and paint the document. Keep the throughput-oriented
    // drain only for hidden/background pages. No JS callback is interrupted
    // by this budget.
    pub(super) fn frame_deadline(&self, start: f64) -> f64 {
        let base = if self.page_visible {
            let slice = if self.page_loading && self.raf_queue.is_empty() {
                LOADING_FRAME_BUDGET_MS
            } else {
                // A frame callback can be bracketed by the preceding
                // turn's post-frame drain and the next turn's pre-frame
                // dispatch.
                INTERACTIVE_FRAME_BUDGET_MS
            };
            start + slice
        } else {
            f64::INFINITY
        };
        let deadline = self.scroll_deadline.map_or(base, |d| base.min(d));
        self.turn_deadline.map_or(deadline, |d| deadline.min(d))
    }

    /// Remaining budget of the current host frame turn. During a tick the
    /// turn deadline is shared by timers, rAF, microtask checkpoints,
    /// observers and idle callbacks so no drain grants itself a fresh slice.
    pub(crate) fn frame_budget_ms(&self) -> f64 {
        let now = self.now_ms();
        let base = if self.page_visible {
            if self.page_loading && self.raf_queue.is_empty() {
                LOADING_FRAME_BUDGET_MS
            } else {
                INTERACTIVE_FRAME_BUDGET_MS
            }
        } else {
            f64::INFINITY
        };
        let mut remaining = base;
        if let Some(d) = self.scroll_deadline {
            remaining = remaining.min((d - now).max(0.0));
        }
        if let Some(d) = self.turn_deadline {
            remaining = remaining.min((d - now).max(0.0));
        }
        remaining
    }

    pub(super) fn run_timers(&mut self, now: f64, frame_deadline: f64) -> bool {
        self.run_timers_bounded(now, frame_deadline, 1024, true)
    }

    /// Runs due timers strictly within `deadline` and at most `max_count` callbacks.
    /// When `allow_at_least_one` is `false`, skips even the first timer if `now >= deadline`
    /// or soft-yield has been requested by urgent wheel input.
    pub(super) fn run_timers_bounded(
        &mut self,
        now: f64,
        frame_deadline: f64,
        max_count: usize,
        allow_at_least_one: bool,
    ) -> bool {
        if self.timers.is_empty()
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            return false;
        }
        if !allow_at_least_one && self.now_ms() >= frame_deadline {
            return false;
        }
        let mut batch: Vec<_> = self
            .timers
            .iter()
            .filter(|(_, t)| t.fire_at_ms <= now)
            .map(|(&id, t)| (t.fire_at_ms, id))
            .collect();
        batch.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let end = (self.now_ms() + 24.).min(frame_deadline);
        let trace = self.perf.timer_trace;
        let due_count = batch.len() as u32;
        let mut ran = false;
        for (_, id) in batch.into_iter().take(max_count) {
            if crate::interrupt::requested() || crate::interrupt::yield_requested() {
                break;
            }
            // Deliver at least one due timer even if a posted-message
            // callback consumed this turn's entire frame budget (unless strictly budgeted).
            if (ran || !allow_at_least_one)
                && (self.agent_checkpoint_pending() || self.now_ms() >= end)
            {
                break;
            }
            let Some(task) = self.timers.get(&id).cloned() else {
                continue;
            };
            if !self.is_live_context_realm(task.realm) {
                self.timers.remove(&id);
                continue;
            }
            let pending = self.timers.len() as u32;
            if task.interval_ms.is_none() {
                self.timers.remove(&id);
            }
            let saved = std::mem::replace(&mut self.scheduling.nesting, task.nesting);
            let timer_kind = if task.interval_ms.is_some() {
                "setInterval"
            } else {
                "setTimeout"
            };
            let cb = task.callback;
            let trace_label = trace.then(|| self.fn_trace_label(cb, timer_kind));
            let trace_start_ms = trace.then(|| self.now_ms());
            let trace_tick_before = trace.then_some(self.perf.tick);
            let trace_t0 = trace.then(Instant::now);
            let timing = self.with_perf_stage(
                PerfStage::JsTimers,
                move |rt| rt.fn_perf_detail(cb, timer_kind),
                |rt| {
                    rt.with_realm(task.realm, |rt| {
                        rt.run_scheduled(cb, &[], "Timer")
                    })
                },
            );
            if let (Some(label), Some(start_ms), Some(before), Some(t0)) =
                (trace_label, trace_start_ms, trace_tick_before, trace_t0)
            {
                let after = self.perf.tick;
                let us = |d: std::time::Duration| d.as_micros().min(u128::from(u32::MAX)) as u32;
                let wall_us = us(t0.elapsed());
                self.perf.push_timer_record(TimerTraceRecord {
                    kind: timer_kind,
                    label,
                    due_ms: task.fire_at_ms,
                    start_ms,
                    due_latency_ms: (start_ms - task.fire_at_ms).max(0.),
                    wall_us,
                    callback_us: timing.callback_us,
                    settle_us: timing.settle_us,
                    microtasks_us: after
                        .microtasks_obs_us
                        .saturating_sub(before.microtasks_obs_us),
                    gc_us: after.gc_us.saturating_sub(before.gc_us),
                    style_us: after
                        .forced_style_us
                        .saturating_sub(before.forced_style_us),
                    layout_us: after
                        .forced_layout_us
                        .saturating_sub(before.forced_layout_us),
                    events_us: after.events_us.saturating_sub(before.events_us),
                    eval_us: after.eval_us.saturating_sub(before.eval_us),
                    pending,
                    due_count,
                    idle_timeout: false,
                    idle_remaining_ms: f64::NAN,
                });
            }
            self.scheduling.nesting = saved;
            ran = true;
            let fired = self.now_ms();
            if let Some(delay) = task.interval_ms
                && let Some(t) = self.timers.get_mut(&id)
            {
                t.fire_at_ms = fired + if t.nesting > 5 { delay.max(4.) } else { delay };
                t.nesting = t.nesting.saturating_add(1);
            }
        }
        ran
    }
    pub(super) fn run_frame_with_budget(&mut self, now: f64, budget_ms: Option<f64>) -> bool {
        if self.raf_queue.is_empty() || crate::interrupt::requested() {
            return false;
        }
        let start = self.now_ms();
        let batch: Vec<_> = self.raf_queue.keys().copied().collect();
        let due_count = batch.len() as u32;
        let trace = self.perf.timer_trace;
        let mut ran = false;
        for id in batch {
            if crate::interrupt::requested() || crate::interrupt::yield_requested() {
                break;
            }
            // Check the shared frame budget before starting the next
            // callback. The first callback may run to avoid starving rAF
            // when an earlier task spent the turn; an already started JS
            // callback is never interrupted.
            if ran
                && (budget_ms.is_some_and(|limit| self.now_ms() - start >= limit)
                    || self.frame_budget_ms() <= 0.0)
            {
                break;
            }
            if let Some(cb) = self.raf_queue.remove(&id) {
                let realm = self.scheduling.raf_realms.remove(&id).unwrap_or(0);
                if !self.is_live_context_realm(realm) {
                    continue;
                }
                let pending = self.raf_queue.len() as u32;
                let trace_label = trace.then(|| self.fn_trace_label(cb, "requestAnimationFrame"));
                let trace_start_ms = trace.then(|| self.now_ms());
                let trace_tick_before = trace.then_some(self.perf.tick);
                let trace_t0 = trace.then(Instant::now);
                let timing = self.with_perf_stage(
                    PerfStage::JsRaf,
                    move |rt| rt.fn_perf_detail(cb, "requestAnimationFrame"),
                    |rt| {
                        rt.with_realm(realm, |rt| {
                            rt.run_scheduled(cb, &[JsVal::Number(now)], "rAF")
                        })
                    },
                );
                if let (Some(label), Some(start_ms), Some(before), Some(t0)) =
                    (trace_label, trace_start_ms, trace_tick_before, trace_t0)
                {
                    let after = self.perf.tick;
                    let us =
                        |d: std::time::Duration| d.as_micros().min(u128::from(u32::MAX)) as u32;
                    self.perf.push_timer_record(TimerTraceRecord {
                        kind: "requestAnimationFrame",
                        label,
                        due_ms: now,
                        start_ms,
                        due_latency_ms: (start_ms - now).max(0.),
                        wall_us: us(t0.elapsed()),
                        callback_us: timing.callback_us,
                        settle_us: timing.settle_us,
                        microtasks_us: after
                            .microtasks_obs_us
                            .saturating_sub(before.microtasks_obs_us),
                        gc_us: after.gc_us.saturating_sub(before.gc_us),
                        style_us: after
                            .forced_style_us
                            .saturating_sub(before.forced_style_us),
                        layout_us: after
                            .forced_layout_us
                            .saturating_sub(before.forced_layout_us),
                        events_us: after.events_us.saturating_sub(before.events_us),
                        eval_us: after.eval_us.saturating_sub(before.eval_us),
                        pending,
                        due_count,
                        idle_timeout: false,
                        idle_remaining_ms: f64::NAN,
                    });
                }
                ran = true;
                if self.agent_checkpoint_pending() || crate::interrupt::requested() {
                    break;
                }
            }
        }
        ran
    }
    pub(super) fn run_idle(&mut self, _now: f64, frame_deadline: f64) -> bool {
        if self.scheduling.idle.is_empty() || self.suppress_idle {
            return false;
        }
        // Snapshot this period. A callback may cancel another one (including
        // from a microtask), but requests it posts wait until the next turn.
        let start = self.now_ms();
        // Idle work shares the turn's frame deadline instead of granting a
        // fresh 12 ms slice after the frame budget is already spent.
        let end_of_turn = frame_deadline.min(start + 12.);
        let deferred = std::mem::take(&mut self.scheduling.idle_deferred);
        // Expiry can fall *during* a previous callback or one of its
        // microtasks. Snapshot all finite timeouts sorted, then recheck the
        // earliest one between independent tasks so an expired handle gets
        // didTimeout=true even when it expires after the snapshot.
        let mut due = Vec::new();
        let mut ordinary = Vec::new();
        for (&id, &(_, timeout, _)) in &self.scheduling.idle {
            if timeout.is_finite() {
                due.push((timeout, id));
            }
            if timeout > start && ordinary.len() < 128 {
                ordinary.push(id);
            }
        }
        due.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let mut due = due.into_iter().peekable();
        let mut ordinary = ordinary.into_iter();
        let mut count = 0;
        while count < 128 {
            let time = self.now_ms();
            if self.agent_checkpoint_pending()
                || (count > 0 && time >= end_of_turn)
                || crate::interrupt::requested()
                || crate::interrupt::yield_requested()
            {
                break;
            }
            let (id, late, end) = if let Some((_, id)) = due.next_if(|&(t, _)| t <= time) {
                (id, true, 0.)
            } else if let Some(id) = ordinary.next() {
                let timer_due = self.timers.values().any(|t| t.fire_at_ms <= time);
                let deadline = self
                    .timers
                    .values()
                    .map(|t| t.fire_at_ms)
                    .fold(end_of_turn, f64::min);
                if timer_due || self.channels.busy() {
                    // A runnable timer/message precedes ordinary idle work.
                    // Defer once, then allow one zero-budget callback so a
                    // continuous task stream cannot starve idle work forever.
                    if deferred != Some(id) {
                        self.scheduling.idle_deferred = Some(id);
                        break;
                    }
                    (id, false, time)
                } else if deadline <= time {
                    // Frame budget spent: allow at most one starved idle
                    // callback with a zero deadline, then stop this turn.
                    (id, false, time)
                } else {
                    (id, false, deadline)
                }
            } else {
                break;
            };
            // Both snapshots may mention this handle. Delivery or
            // cancellation removes it from the sole live registry.
            let Some((cb, expiry, realm)) = self.scheduling.idle.remove(&id) else {
                continue;
            };
            if !self.is_live_context_realm(realm) {
                continue;
            }
            // `IdleDeadline(end)` uses zero to mean didTimeout; ordinary
            // zero-budget callbacks use a tiny positive value so they keep
            // didTimeout=false while timeRemaining() reports zero.
            let idle_deadline = if late {
                0.
            } else {
                end.max(time).max(f64::MIN_POSITIVE)
            };
            let idle_remaining = if late {
                0.
            } else {
                (idle_deadline - time).clamp(0., 50.)
            };
            let trace_label = self
                .perf
                .timer_trace
                .then(|| self.fn_trace_label(cb, "requestIdleCallback"));
            let trace_tick_before = self
                .perf
                .timer_trace
                .then_some(self.perf.tick);
            let trace_t0 = self.perf.timer_trace.then(Instant::now);
            let timing = self.with_perf_stage(
                PerfStage::JsTimers,
                move |rt| rt.fn_perf_detail(cb, "requestIdleCallback"),
                |rt| {
                    rt.with_realm(realm, |rt| {
                        let d = rt.alloc_obj(
                            Some(rt.dom_interfaces["IdleDeadline"]),
                            ObjectKind::IdleDeadline(idle_deadline),
                        );
                        rt.run_scheduled(cb, &[JsVal::Object(d)], "Idle callback")
                    })
                },
            );
            if let (Some(label), Some(before), Some(t0)) =
                (trace_label, trace_tick_before, trace_t0)
            {
                let after = self.perf.tick;
                let us = |d: std::time::Duration| d.as_micros().min(u128::from(u32::MAX)) as u32;
                self.perf.push_timer_record(TimerTraceRecord {
                    kind: "requestIdleCallback",
                    label,
                    due_ms: expiry,
                    start_ms: time,
                    due_latency_ms: if expiry.is_finite() {
                        (time - expiry).max(0.)
                    } else {
                        0.
                    },
                    wall_us: us(t0.elapsed()),
                    callback_us: timing.callback_us,
                    settle_us: timing.settle_us,
                    microtasks_us: after
                        .microtasks_obs_us
                        .saturating_sub(before.microtasks_obs_us),
                    gc_us: after.gc_us.saturating_sub(before.gc_us),
                    style_us: after
                        .forced_style_us
                        .saturating_sub(before.forced_style_us),
                    layout_us: after
                        .forced_layout_us
                        .saturating_sub(before.forced_layout_us),
                    events_us: after.events_us.saturating_sub(before.events_us),
                    eval_us: after.eval_us.saturating_sub(before.eval_us),
                    pending: self.scheduling.idle.len() as u32,
                    due_count: 0,
                    idle_timeout: late,
                    idle_remaining_ms: idle_remaining,
                });
            }
            count += 1;
            if !late && end <= time {
                break;
            }
        }
        count > 0
    }
}
fn schedule(rt: &mut JsRuntime, _: JsVal, args: &[JsVal], repeat: bool) -> Result<JsVal, JsVal> {
    let Some(handler) = args.first() else {
        return Err(rt.throw_str("TypeError: timer handler is required"));
    };
    // Convert the Web IDL arguments from left to right. A throwing
    // valueOf on the delay cannot register a timer or run its policy.
    let converted;
    let handler = match handler {
        JsVal::Object(f) if rt.is_callable(*f) => handler,
        _ if rt
            .trusted
            .get(handler, crate::trusted::Type::Script)
            .is_some() =>
        {
            handler
        }
        _ => {
            converted = JsVal::Str(rt.checked_text(handler)?);
            &converted
        }
    };
    let mut delay = match args.get(1) {
        Some(value) => (integer_bits(rt.number_checked(value)?) as i32).max(0) as f64,
        None => 0.,
    };
    let (target, bound_args) = if let &JsVal::Object(f) = handler
        && rt.is_callable(f)
    {
        (f, args.get(2..).unwrap_or_default().to_vec())
    } else {
        let sink = match (rt.workers.dedicated(), repeat) {
            (true, false) => "WorkerGlobalScope setTimeout",
            (true, true) => "WorkerGlobalScope setInterval",
            (false, false) => "Window setTimeout",
            (false, true) => "Window setInterval",
        };
        let code = crate::trusted::input(rt, handler, crate::trusted::Type::Script, sink)?;
        if rt.csp.as_ref().is_some_and(|p| !p.allows_eval()) || !rt.scripting_enabled {
            return Ok(JsVal::Number(0.));
        }
        let f = rt.alloc_native_fn("timer", |rt, _, a| {
            if let Some(JsVal::Str(s)) = a.first()
                && rt.scripting_enabled
                && rt.csp.as_ref().is_none_or(|p| p.allows_eval())
            {
                rt.eval_script(s).map_err(|e| rt.throw_str(&e))?;
            }
            Ok(JsVal::Undefined)
        });
        (f, vec![JsVal::Str(code)])
    };
    if rt.scheduling.nesting > 5 {
        delay = delay.max(4.)
    }
    let id = rt.task_id()?;
    let cb = if bound_args.is_empty() {
        target
    } else {
        rt.alloc_obj(
            Some(rt.function_proto),
            ObjectKind::Function(JsFunction::bound(
                target,
                JsVal::Object(rt.global_obj),
                bound_args,
            )),
        )
    };
    rt.timers.insert(
        id,
        TimerTask {
            callback: cb,
            fire_at_ms: rt.now_ms() + delay,
            interval_ms: repeat.then_some(delay),
            nesting: rt.scheduling.nesting.saturating_add(1),
            realm: rt.realms.current,
        },
    );
    Ok(JsVal::Number(id as f64))
}
pub(super) fn install(rt: &mut JsRuntime) {
    rt.set_global_fn("setTimeout", |rt, t, a| schedule(rt, t, a, false));
    rt.set_global_fn("setInterval", |rt, t, a| schedule(rt, t, a, true));
    for name in ["clearTimeout", "clearInterval"] {
        rt.set_global_fn(name, |rt, _, args| {
            if let Some(v) = args.first() {
                let id = integer_bits(rt.number_checked(v)?);
                if rt
                    .timers
                    .get(&id)
                    .is_some_and(|t| t.realm == rt.realms.current)
                {
                    rt.timers.remove(&id);
                }
            }
            Ok(JsVal::Undefined)
        })
    }
    rt.set_global_fn("requestAnimationFrame", |rt, _, args| {
        let cb = callback(rt, args)?;
        let id = rt.task_id()?;
        rt.raf_queue.insert(id, cb);
        rt.scheduling.raf_realms.insert(id, rt.realms.current);
        Ok(JsVal::Number(id as f64))
    });
    rt.set_global_fn("cancelAnimationFrame", |rt, _, args| {
        let Some(value) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a handle"));
        };
        let id = integer_bits(rt.number_checked(value)?);
        if rt.scheduling.raf_realms.get(&id).copied().unwrap_or(0) == rt.realms.current {
            rt.raf_queue.remove(&id);
            rt.scheduling.raf_realms.remove(&id);
        }
        Ok(JsVal::Undefined)
    });
    if rt.workers.dedicated() {
        return;
    }
    let (_, proto) = crate::channels::interface(
        rt,
        "IdleDeadline",
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor")),
        false,
    );
    rt.heap[proto.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    rt.native_getter(proto, "didTimeout", "get didTimeout", |rt, t, _| {
        if let JsVal::Object(o) = t
            && let ObjectKind::IdleDeadline(end) = rt.heap[o.0].kind
        {
            return Ok(JsVal::Bool(end == 0.));
        }
        Err(rt.throw_str("TypeError: invalid IdleDeadline"))
    });
    rt.heap[proto.0]
        .props
        .get_mut("didTimeout")
        .unwrap()
        .enumerable = true;
    rt.set_native_method(proto, "timeRemaining", |rt, t, _| {
        if let JsVal::Object(o) = t
            && let ObjectKind::IdleDeadline(end) = rt.heap[o.0].kind
        {
            return Ok(JsVal::Number(
                ((end - rt.now_ms()).clamp(0., 50.) * 10.).floor() / 10.,
            ));
        }
        Err(rt.throw_str("TypeError: invalid IdleDeadline"))
    });
    rt.heap[proto.0]
        .props
        .get_mut("timeRemaining")
        .unwrap()
        .enumerable = true;
    rt.set_global_fn("requestIdleCallback", |rt, _, a| {
        let cb = callback(rt, a)?;
        let mut end = f64::INFINITY;
        if let Some(options) = a.get(1).filter(|v| !v.is_nullish()) {
            if !matches!(options, JsVal::Object(_)) {
                return Err(rt.throw_str("TypeError: expected IdleRequestOptions"));
            }
            let timeout = rt.get_prop(options, "timeout")?;
            let delay = integer_bits(rt.number_checked(&timeout)?);
            if delay > 0 {
                end = rt.now_ms() + f64::from(delay);
            }
        }
        let id = rt.task_id()?;
        rt.scheduling.idle.insert(id, (cb, end, rt.realms.current));
        Ok(JsVal::Number(id as f64))
    });
    rt.set_global_fn("cancelIdleCallback", |rt, _, args| {
        let Some(id) = args.first() else {
            return Err(rt.throw_str("TypeError: expected a handle"));
        };
        let id = integer_bits(rt.number_checked(id)?);
        if rt
            .scheduling
            .idle
            .get(&id)
            .is_some_and(|(_, _, r)| *r == rt.realms.current)
        {
            rt.scheduling.idle.remove(&id);
        }
        Ok(JsVal::Undefined)
    });
}

impl JsRuntime {
    pub(crate) fn queue_callback(&mut self, cb: JsVal, value: JsVal) -> Result<(), JsVal> {
        if !matches!(&cb, JsVal::Object(id) if self.is_callable(*id)) {
            return Err(self.throw_str("TypeError: Expected a callback"));
        }
        schedule(
            self,
            JsVal::Undefined,
            &[cb, JsVal::Number(0.), value],
            false,
        )?;
        Ok(())
    }
}

/// Drain ready event-loop work after the frame's first pass. Browsers run
/// ready posted-message, timer and network tasks back-to-back; running only
/// one turn per animation frame made task chains (React Scheduler, site
/// schedulers) wait a frame per hop and let timers or lazy loads race ahead
/// of hydration. The host loop already sleeps between frames, so continue
/// draining ready work within a bounded budget and stop as soon as no task
/// is runnable.
pub(super) fn pump_ready_tasks(rt: &mut JsRuntime, start: f64, frame_deadline: f64) -> bool {
    // A single turn shares its deadline across all rounds. Re-starting a
    // 16 ms budget for each MessageChannel drain could occupy >100 ms
    // before returning a completed animation or video frame to the host.
    let mut end = (rt.now_ms() + 100.).min(frame_deadline);
    let mut ran = false;
    for _ in 0..64 {
        // A callback in the first pass may have started playback or
        // requested a frame since we first inspected the queues.
        end = end.min(rt.frame_deadline(start));
        let now = rt.now_ms();
        if now >= end || crate::interrupt::requested() || crate::interrupt::yield_requested() {
            break;
        }
        let mut did = crate::channels::tick(rt, end);
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            return true;
        }
        if rt.now_ms() < end {
            did |= rt.run_timers(now, end);
        }
        if rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            return true;
        }
        if rt.now_ms() < end {
            did |= crate::events::tick(rt, now);
            if crate::interrupt::requested() || crate::interrupt::yield_requested() {
                return true;
            }
            did |= crate::requests::drain(rt);
        }
        if crate::interrupt::requested() || crate::interrupt::yield_requested() {
            return ran || did;
        }
        if did {
            rt.drain_microtasks_reclaiming();
            if rt.allocs_since_gc >= 65_536 {
                rt.maybe_collect_garbage();
            }
            ran = true;
        }
        if !did
            || rt.agent_checkpoint_pending()
            || crate::interrupt::requested()
            || crate::interrupt::yield_requested()
        {
            break;
        }
    }
    ran
}

#[cfg(test)]
mod loading_budget_tests {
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
    fn every_visible_page_gets_a_finite_frame_budget() {
        let mut rt = runtime();
        rt.page_visible = true;
        // A loaded, idle visible page still shares the thread with paint
        // and input, so timers and microtasks get the interactive slice.
        assert_eq!(rt.frame_budget_ms(), 8.0);
        assert_eq!(rt.frame_deadline(100.), 108.);
        rt.page_loading = true;
        assert_eq!(rt.frame_budget_ms(), LOADING_FRAME_BUDGET_MS);
        assert_eq!(rt.frame_deadline(100.), 100. + LOADING_FRAME_BUDGET_MS);
        // With rAF demand the interactive 8 ms slice stays in force.
        let id = rt.task_id().unwrap();
        let JsVal::Object(f) = rt.eval_script("function f(){}; f").unwrap() else {
            panic!("a callable was expected");
        };
        rt.raf_queue.insert(id, f);
        rt.scheduling.raf_realms.insert(id, 0);
        assert_eq!(rt.frame_budget_ms(), 8.0);
        assert_eq!(rt.frame_deadline(100.), 108.);
        // An invisible page keeps the throughput-oriented unbounded drain.
        rt.page_visible = false;
        assert!(rt.frame_budget_ms().is_infinite());
        assert_eq!(rt.frame_deadline(100.), f64::INFINITY);
    }

    #[test]
    fn active_turn_deadline_caps_the_shared_frame_budget() {
        let mut rt = runtime();
        rt.page_visible = true;
        let before = rt.now_ms();
        rt.turn_deadline = Some(before + 3.0);
        let remaining = rt.frame_budget_ms();
        let after = rt.now_ms();
        // The budget is the turn deadline minus a clock read taken somewhere
        // between `before` and `after`. A loaded machine may deschedule this
        // thread between those reads, so bound the budget by both of them
        // instead of assuming the reads are adjacent. `deadline - now` is not
        // exactly 3.0 even for adjacent reads: adding 3.0 to the clock value
        // rounds, so the bounds carry a nanosecond of slack.
        const SLACK: f64 = 1e-6;
        assert!(
            3.0 - (after - before) - SLACK <= remaining && remaining <= 3.0 + SLACK,
            "turn deadline must bound the remaining budget, got {remaining}"
        );
        assert!(rt.frame_deadline(before) <= before + 3.0 + SLACK);
        // A spent turn deadline yields a zero budget instead of a fresh slice.
        rt.turn_deadline = Some(before - 1.0);
        assert_eq!(rt.frame_budget_ms(), 0.0);
        // Outside a host tick the interactive slice is used again.
        rt.turn_deadline = None;
        assert_eq!(rt.frame_budget_ms(), 8.0);
    }
}
