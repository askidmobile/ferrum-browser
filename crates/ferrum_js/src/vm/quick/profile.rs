//! Opt-in execution diagnostics for the embedder. No script source, names,
//! URLs or references into the JS heap are included in a snapshot.
use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FallbackReason {
    Cold,
    Pending,
    QueueFull,
    Capacity,
    Unavailable,
    Parameters,
    Constructor,
    Coroutine,
    DynamicScope,
    Binding,
    Closure,
    Loop,
    Statement,
    Expression,
    Call,
    Limit,
}

impl FallbackReason {
    pub const ALL: [Self; 16] = [
        Self::Cold,
        Self::Pending,
        Self::QueueFull,
        Self::Capacity,
        Self::Unavailable,
        Self::Parameters,
        Self::Constructor,
        Self::Coroutine,
        Self::DynamicScope,
        Self::Binding,
        Self::Closure,
        Self::Loop,
        Self::Statement,
        Self::Expression,
        Self::Call,
        Self::Limit,
    ];
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionCost {
    pub calls: u64,
    /// Exclusive wall time, excluding nested profiled calls.
    pub self_ns: u64,
}

impl FunctionCost {
    fn add(&mut self, ns: u64) {
        self.calls = self.calls.saturating_add(1);
        self.self_ns = self.self_ns.saturating_add(ns);
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct CompileProfile {
    pub submitted: u64,
    pub interactive: u64,
    pub startup: u64,
    pub background: u64,
    pub cancelled: u64,
    /// Completions processed in batches of two or more.
    pub batched: u64,
    pub largest_batch: usize,
    /// One bit per compiler that completed work in this interval.
    pub workers_seen: u8,
    pub published: u64,
    pub expired: u64,
    pub queue_wait_ns: u64,
    pub compile_ns: u64,
    /// Counts compilation decisions, indexed by FallbackReason.
    pub rejected: [u64; FallbackReason::ALL.len()],
}

impl CompileProfile {
    pub(super) fn reject(&mut self, reason: FallbackReason) {
        let n = &mut self.rejected[reason as usize];
        *n = n.saturating_add(1);
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct FunctionProfile {
    /// Distinct JS definitions entered, including the pure numeric path.
    pub functions: usize,
    pub function_limit_reached: bool,
    pub interpreter: FunctionCost,
    pub bytecode: FunctionCost,
    pub builtin: FunctionCost,
    pub numeric: FunctionCost,
    pub other: FunctionCost,
    /// Breakdown of interpreter calls, indexed by FallbackReason.
    pub fallback: [FunctionCost; FallbackReason::ALL.len()],
    /// Background completions are attributed when received, possibly
    /// after the snapshot in which the functions were submitted.
    pub compiler: CompileProfile,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::vm) enum Path {
    Interpreter(FallbackReason),
    Bytecode,
    Builtin,
    Numeric,
    Other,
}

struct Span {
    start: Instant,
    nested_ns: u64,
    path: Path,
}

#[derive(Default)]
pub(in crate::vm) struct Tracker {
    report: FunctionProfile,
    definitions: HashSet<u32>,
    frames: Vec<Span>,
    pub(super) compiler: Arc<Mutex<CompileProfile>>,
}

pub(super) fn ns(d: std::time::Duration) -> u64 {
    d.as_nanos().min(u128::from(u64::MAX)) as u64
}

impl Tracker {
    pub(in crate::vm) fn note(&mut self, ast: &FunctionAst) {
        const MAX_TRACKED: usize = 65_536;
        if self.definitions.len() >= MAX_TRACKED {
            self.report.function_limit_reached = true;
            return;
        }
        self.definitions.insert(ast.quick.id());
    }

    pub(in crate::vm) fn enter(&mut self, path: Path) {
        self.frames.push(Span {
            start: Instant::now(),
            nested_ns: 0,
            path,
        });
    }

    pub(in crate::vm) fn route(&mut self, path: Path) {
        if let Some(last) = self.frames.last_mut() {
            last.path = path;
        }
    }

    pub(in crate::vm) fn leave(&mut self) {
        let span = self.frames.pop().expect("profiled call must have a start");
        self.record(span.path, ns(span.start.elapsed()), span.nested_ns);
    }

    pub(in crate::vm) fn numeric(&mut self, ast: &FunctionAst, start: Instant) {
        self.note(ast);
        self.record(Path::Numeric, ns(start.elapsed()), 0);
    }

    fn record(&mut self, path: Path, total: u64, children: u64) {
        if let Some(parent) = self.frames.last_mut() {
            parent.nested_ns = parent.nested_ns.saturating_add(total);
        }
        let own = total.saturating_sub(children);
        match path {
            Path::Interpreter(reason) => {
                self.report.interpreter.add(own);
                self.report.fallback[reason as usize].add(own);
            }
            Path::Bytecode => self.report.bytecode.add(own),
            Path::Builtin => self.report.builtin.add(own),
            Path::Numeric => self.report.numeric.add(own),
            Path::Other => self.report.other.add(own),
        }
    }
}

impl JsRuntime {
    /// Enable or disable counters at a host turn boundary. No timing spans or
    /// definition tables are allocated by the disabled profiler.
    pub fn set_function_profiling(&mut self, enabled: bool) {
        if self.call_depth == 0 && enabled != self.perf.functions.is_some() {
            self.perf.functions = enabled.then(Box::default);
        }
    }

    /// Return all completed calls and clear counters for the next interval.
    pub fn take_function_profile(&mut self) -> FunctionProfile {
        let Some(p) = self.perf.functions.as_deref_mut() else {
            return FunctionProfile::default();
        };
        let mut result = std::mem::take(&mut p.report);
        result.functions = p.definitions.len();
        p.definitions.clear();
        result.compiler =
            std::mem::take(&mut *p.compiler.lock().unwrap_or_else(|e| e.into_inner()));
        result
    }

    /// Profiles each dispatch separately, including calls in the tail-call
    /// trampoline. The direct builtin and numeric shortcuts bypass this path.
    pub(in crate::vm) fn dispatch_profiled(
        &mut self,
        id: ObjId,
        receiver: JsVal,
        args: &[JsVal],
        new_target: Option<ObjId>,
        next: &mut Option<calls::Call>,
    ) -> Result<JsVal, JsVal> {
        let tracker = self.perf.functions.as_deref_mut().unwrap();
        let path = match &self.heap[id.0].kind {
            ObjectKind::Function(JsFunction::User { ast, .. }) => {
                tracker.note(ast);
                Path::Interpreter(FallbackReason::Cold)
            }
            ObjectKind::Function(JsFunction::Native { .. }) => Path::Builtin,
            _ => Path::Other,
        };
        tracker.enter(path);
        let value = self.call_function_inner(id, receiver, args, new_target, next);
        self.perf.functions.as_deref_mut().unwrap().leave();
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_spans_are_subtracted_exactly_once() {
        let mut p = Tracker::default();
        p.enter(Path::Bytecode);
        p.enter(Path::Interpreter(FallbackReason::Cold));
        p.record(Path::Builtin, 10, 0);
        let frame = p.frames.pop().unwrap();
        p.record(frame.path, 30, frame.nested_ns);
        let frame = p.frames.pop().unwrap();
        p.record(frame.path, 70, frame.nested_ns);
        assert_eq!(p.report.builtin.self_ns, 10);
        assert_eq!(p.report.interpreter.self_ns, 20);
        assert_eq!(p.report.bytecode.self_ns, 40);
    }
}
