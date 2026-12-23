//! Background translation of frequently invoked, non-suspending JS functions.
//! Selection happens before invocation. A declined function always executes
//! wholly in the AST interpreter, never by replaying an effectful prefix.
use super::*;
use std::sync::{
    OnceLock, Weak,
    atomic::{AtomicU8, AtomicU32, AtomicUsize},
    mpsc,
};

pub(crate) mod coverage;
mod access;
mod compiler;
use access::{Field, Outer, Returned};
pub(super) mod pool;
pub(super) mod profile;
pub(crate) mod osr;
use compiler::{compile, eligible};
use profile::FallbackReason as Reject;

/// Execution mode of the quick bytecode tier, selected by FERRUM_QUICK_MODE.
/// `auto` (the default) keeps today's warmup-driven behaviour bit for bit,
/// `off` disables the tier so every user function runs in the AST
/// interpreter, and `force` compiles every compiler-eligible function on its
/// first call with the per-function operation budget lifted (the process-wide
/// cache memory limits still apply; functions the compiler declines for
/// semantic reasons - suspensions, `with`, `eval`, debug hooks and the like -
/// remain interpreted).
///
/// The switch governs only this tier. A future execution path (e.g. the v2
/// register bytecode) joins the differential bench through its own switch
/// and composes with `Off` here, so `Off` stays the pure AST reference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuickMode {
    #[default]
    Auto,
    Off,
    Force,
}

impl QuickMode {
    /// Only the documented spellings are accepted; runners reject unknown
    /// values loudly instead of silently falling back to `auto`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            "force" => Some(Self::Force),
            _ => None,
        }
    }

    fn from_env() -> Self {
        std::env::var("FERRUM_QUICK_MODE")
            .ok()
            .and_then(|value| Self::parse(&value))
            .unwrap_or(Self::Auto)
    }
}

// 0 means "not read from the environment yet"; otherwise QuickMode as u8 + 1.
static MODE: AtomicU8 = AtomicU8::new(0);

/// The effective tier mode for this process. Workers inherit it: the value is
/// read from the environment once and shared by every runtime in the process.
pub fn quick_mode() -> QuickMode {
    match MODE.load(Ordering::Acquire) {
        0 => {
            let selected = QuickMode::from_env();
            MODE.store(selected as u8 + 1, Ordering::Release);
            selected
        }
        1 => QuickMode::Auto,
        2 => QuickMode::Off,
        _ => QuickMode::Force,
    }
}

fn mode() -> QuickMode {
    quick_mode()
}

/// Overrides the environment selection for tests. Mode-dependent unit tests
/// serialize on the test lock because the mode is process-wide.
#[cfg(test)]
pub(crate) fn set_mode_for_test(selected: QuickMode) {
    MODE.store(selected as u8 + 1, Ordering::Release);
}

#[cfg(test)]
mod tests;

const WARMUP: u8 = 6;
const RETRY: u8 = 64;
const MAX_OPS: usize = 256;
const MAX_NAMES: usize = u64::BITS as usize;
const QUEUE: usize = 256;
// Bound live instruction arrays across the renderer and its workers.
const MAX_CACHED_OPS: usize = 128 * 1024;
static CACHED_OPS: AtomicUsize = AtomicUsize::new(0);
// Bound the instruction arrays, local metadata and an allowance for
// identifiers and diagnostic labels copied from each source span.
const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
static CACHE_BYTES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct CacheCharge(usize);

impl CacheCharge {
    // Opcode storage includes only the pointers to these payloads. The
    // underlying function ASTs are already owned by the source program.
    fn payload_bytes(op: &Op) -> usize {
        match op {
            Op::SaveMember(..)
            | Op::ReadMember(..)
            | Op::UpdateMember(..)
            | Op::Method(..)
            | Op::LocalMember(..)
            | Op::Member(..) => std::mem::size_of::<Field>(),
            Op::Closure(plan) => plan.storage_bytes(),
            Op::OsrOuter(..)
            | Op::OsrCallee(..)
            | Op::OsrResolve(..)
            | Op::OsrWriteOuter(..)
            | Op::OsrUpdate(..) => std::mem::size_of::<osr::OsrName>(),
            _ => 0,
        }
    }

    fn reserve(
        ast: &FunctionAst,
        ops: &[Op],
        constants: &[(u8, JsString)],
        handlers: &[Handler],
    ) -> Result<Self, Reject> {
        let source = ast.source.as_ref().ok_or(Reject::Limit)?;
        let bytes = std::mem::size_of::<Program>()
            + std::mem::size_of_val(ops)
            + ops.iter().map(Self::payload_bytes).sum::<usize>()
            + std::mem::size_of_val(constants)
            + std::mem::size_of_val(handlers)
            + 2 * (source.end.saturating_sub(source.start) as usize);
        CACHE_BYTES
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes).filter(|sum| *sum <= MAX_CACHE_BYTES)
            })
            .map_err(|_| Reject::Capacity)?;
        Ok(Self(bytes))
    }
}

impl Drop for CacheCharge {
    fn drop(&mut self) {
        CACHE_BYTES.fetch_sub(self.0, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Site {
    calls: AtomicU8,
    reason: AtomicU8,
    id: AtomicU32,
    code: OnceLock<Box<Program>>,
    // 0 = not analyzed, 1 = false, 2 = true (cached tiny_body verdict).
    tiny: AtomicU8,
}

impl Clone for Site {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Site {
    // An anonymous stable identity is only assigned when profiling. Holding
    // the identity across a GC never keeps an AST or a closure alive.
    fn id(&self) -> u32 {
        static SERIAL: AtomicU32 = AtomicU32::new(1);
        match self.id.load(Ordering::Relaxed) {
            0 => {
                let next = SERIAL.fetch_add(1, Ordering::Relaxed);
                self.id
                    .compare_exchange(0, next, Ordering::Relaxed, Ordering::Relaxed)
                    .map_or_else(|id| id, |_| next)
            }
            id => id,
        }
    }

    pub(super) fn reason(&self) -> Reject {
        Reject::ALL[self.reason.load(Ordering::Relaxed) as usize]
    }

    fn declined(&self, reason: Reject) {
        self.reason.store(reason as u8, Ordering::Relaxed);
        coverage::note_rejected(reason);
        // Retrying a syntax error on each invocation would saturate the
        // compiler. Only transient resource pressure gets another chance.
        if matches!(
            reason,
            Reject::QueueFull | Reject::Capacity | Reject::Unavailable
        ) {
            self.calls.store(0, Ordering::Release);
        } else {
            self.calls.store(u8::MAX, Ordering::Release);
        }
    }

    #[inline]
    pub(super) fn ready(&self) -> Option<&Program> {
        self.code.get().map(Box::as_ref)
    }

    #[inline]
    pub(super) fn tiny(&self, ast: &FunctionAst) -> bool {
        match self.tiny.load(Ordering::Relaxed) {
            0 => {
                let value = tiny_body(ast);
                self.tiny.store(if value { 2 } else { 1 }, Ordering::Relaxed);
                value
            }
            1 => false,
            _ => true,
        }
    }

    #[inline]
    pub(super) fn request<'a>(
        ast: &'a Arc<FunctionAst>,
        rt: &JsRuntime,
        probe: &mut Option<Probe<'a>>,
    ) {
        match mode() {
            QuickMode::Off => {}
            QuickMode::Force => Self::force_compile(ast),
            QuickMode::Auto => {
                let calls = ast.quick.calls.load(Ordering::Acquire);
                if calls < WARMUP
                    || (calls < RETRY
                        && matches!(
                            ast.quick.reason(),
                            Reject::QueueFull | Reject::Capacity | Reject::Unavailable
                        ))
                {
                    Self::warmup(ast, rt, probe);
                }
            }
        }
    }

    /// Force mode compiles synchronously on the calling thread, so every
    /// eligible function runs bytecode from its second call and the tier
    /// stays deterministic for differential runs. Panics are routed to
    /// `Unavailable` exactly like the background pool does.
    #[cold]
    fn force_compile(ast: &Arc<FunctionAst>) {
        let site = &ast.quick;
        if site.code.get().is_some() {
            return;
        }
        match site.reason() {
            Reject::Cold | Reject::Pending => {}
            // Transient resource pressure is retried on the same cadence as
            // auto warmup: `declined` restarts the counter after each miss.
            Reject::QueueFull | Reject::Capacity | Reject::Unavailable => {
                if site.calls.fetch_add(1, Ordering::Relaxed) + 1 < RETRY {
                    return;
                }
            }
            // A deterministic rejection cannot succeed on a retry.
            _ => return,
        }
        let lowered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compile(ast)))
            .unwrap_or(Err(Reject::Unavailable));
        match lowered {
            Ok(program) => {
                let _ = site.code.set(Box::new(program));
            }
            Err(reason) => site.declined(reason),
        }
    }

    #[inline(never)]
    fn warmup<'a>(ast: &'a Arc<FunctionAst>, rt: &JsRuntime, probe: &mut Option<Probe<'a>>) {
        let site = &ast.quick;
        let limit = match site.reason() {
            Reject::Cold => WARMUP,
            Reject::QueueFull | Reject::Capacity | Reject::Unavailable => RETRY,
            _ => return,
        };
        let count = site
            .calls
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < limit).then(|| n + 1)
            });
        if count == Ok(limit - 1) {
            schedule(ast, rt);
        } else if count == Ok(1) && limit == WARMUP && ast.body.len() > 1 && eligible(ast).is_ok() {
            // One sample for a repeated, non-trivial candidate. Avoid a
            // clock read on every call just for deciding when to compile.
            *probe = Some(Probe {
                site,
                start: Instant::now(),
            });
        }
    }
}

pub(super) struct Probe<'a> {
    site: &'a Site,
    start: Instant,
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        if self.start.elapsed() >= std::time::Duration::from_micros(100) {
            // Don't overwrite decisions made by a nested or concurrent call.
            let _ = self.site.calls.compare_exchange(
                2,
                WARMUP - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }
}

type Reporter = Arc<std::sync::Mutex<profile::CompileProfile>>;

struct Job {
    ast: Weak<FunctionAst>,
    ticket: pool::Ticket,
    report: Option<(Reporter, Instant)>,
}

impl Job {
    fn cancel(&self, site: &Site) {
        // Compilations for the same immutable definition never overlap.
        // A later runtime reusing it may warm the site from scratch.
        site.reason.store(Reject::Cold as u8, Ordering::Relaxed);
        site.calls.store(0, Ordering::Release);
        if let Some((report, _)) = &self.report {
            let mut p = report.lock().unwrap_or_else(|e| e.into_inner());
            p.cancelled = p.cancelled.saturating_add(1);
        }
    }

    fn run(self, worker: usize, batch: usize) {
        self.run_with(worker, batch, compile);
    }

    fn run_with(
        self,
        worker: usize,
        batch: usize,
        lower: impl FnOnce(&FunctionAst) -> Result<Program, Reject>,
    ) {
        let Some(ast) = self.ast.upgrade() else {
            if let Some((report, _)) = self.report {
                let mut state = report.lock().unwrap_or_else(|e| e.into_inner());
                state.expired = state.expired.saturating_add(1);
            }
            return;
        };
        if self.ticket.cancelled() {
            self.cancel(&ast.quick);
            return;
        }
        let started = self.report.as_ref().map(|_| Instant::now());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lower(&ast)))
            .unwrap_or(Err(Reject::Unavailable));
        // A navigation during lowering discards the unpublished program.
        // Dropping it returns its cache reservation.
        if self.ticket.cancelled() {
            drop(result);
            self.cancel(&ast.quick);
            return;
        }
        let rejection = match result {
            Ok(program) => {
                let _ = ast.quick.code.set(Box::new(program));
                None
            }
            Err(reason) => {
                ast.quick.declined(reason);
                Some(reason)
            }
        };
        if let Some((report, submitted)) = self.report
            && let Some(start) = started
        {
            let elapsed = profile::ns(start.elapsed());
            let mut p = report.lock().unwrap_or_else(|e| e.into_inner());
            p.compile_ns = p.compile_ns.saturating_add(elapsed);
            p.workers_seen |= 1u8 << worker;
            if batch > 1 {
                p.batched = p.batched.saturating_add(1);
            }
            p.largest_batch = p.largest_batch.max(batch);
            p.queue_wait_ns = p
                .queue_wait_ns
                .saturating_add(profile::ns(start.saturating_duration_since(submitted)));
            if let Some(reason) = rejection {
                p.reject(reason);
            } else {
                p.published = p.published.saturating_add(1);
            }
        }
    }
}

#[cold]
fn schedule(ast: &Arc<FunctionAst>, rt: &JsRuntime) {
    let tracker = rt.perf.functions.as_deref();
    let reject = |reason| {
        ast.quick.declined(reason);
        if let Some(t) = tracker {
            t.compiler
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reject(reason);
        }
    };
    if let Err(reason) = eligible(ast) {
        reject(reason);
        return;
    }
    let report = tracker.map(|t| (t.compiler.clone(), Instant::now()));
    ast.quick
        .reason
        .store(Reject::Pending as u8, Ordering::Relaxed);
    let job = Job {
        ast: Arc::downgrade(ast),
        ticket: pool::Ticket::current(rt),
        report,
    };
    match pool::submit(job, ast, rt) {
        Ok(priority) => {
            if let Some(t) = tracker {
                let mut p = t.compiler.lock().unwrap_or_else(|e| e.into_inner());
                p.submitted = p.submitted.saturating_add(1);
                let bucket = match priority {
                    pool::Priority::Interactive => &mut p.interactive,
                    pool::Priority::Startup => &mut p.startup,
                    pool::Priority::Background => &mut p.background,
                };
                *bucket = bucket.saturating_add(1);
            }
        }
        Err(reason) => reject(reason),
    }
}

// Only for plain calls with simple parameters and no home object. The
// AST and compiled paths must agree on the leading statement's budget.
pub(super) fn tiny_body(ast: &FunctionAst) -> bool {
    if ast.has_declarations
        || ast
            .source
            .as_ref()
            .is_none_or(|s| s.needs_arguments || s.needs_target)
    {
        return false;
    }
    match ast.body.as_slice() {
        [] | [JsStmt::Empty | JsStmt::Return(None) | JsStmt::Expr(_)] => true,
        [JsStmt::Return(Some(expr))] => !ast.strict || !needs_tail_path(expr),
        _ => false,
    }
}

// Parentheses and the last operand of a comma expression must not hide
// strict tail calls or cause an extra statement step.
fn needs_tail_path(mut expr: &JsExpr) -> bool {
    loop {
        match expr {
            JsExpr::Sequence(list) if !list.is_empty() => expr = list.last().unwrap(),
            JsExpr::Binary(JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish, _, right) => expr = right,
            JsExpr::OptionalChain(chain) => return matches!(&**chain, JsExpr::Call(_)),
            JsExpr::Call(_) | JsExpr::Ternary(..) | JsExpr::TaggedTemplate(_) => return true,
            _ => return false,
        }
    }
}

#[derive(Debug)]
pub(super) struct Program {
    pub(super) tiny: bool,
    _charge: CacheCharge,
    ops: Box<[Op]>,
    params: usize,
    locals: usize,
    constants: Box<[(u8, JsString)]>,
    handlers: Box<[Handler]>,
}

impl Drop for Program {
    fn drop(&mut self) {
        CACHED_OPS.fetch_sub(self.ops.len(), Ordering::Relaxed);
    }
}

#[derive(Debug)]
enum Op {
    Step,
    Enter(u64),
    Load(u8, u32),
    Store(u8),
    Set(u8),
    Read(u8),
    Update(u8, f64, bool),
    SaveIndex(bool),
    SaveMember(Box<Field>, bool),
    ReadMember(Box<Field>),
    UpdateMember(Box<Field>, f64, bool, bool),
    Resolve(JsString, bool, bool),
    WriteOuter(JsString, bool),
    UpdateOuter(JsString, f64, bool, bool),
    Define(JsString),
    Array(usize),
    Closure(Box<Returned>),
    Mark(u32),
    Pop,
    Return,
    ReturnUndefined,
    Throw,
    ThrowSlot(u8),
    EmptyValue,
    Logical(JsBinOp, usize),
    Object,
    Outer(Outer, u32),
    OsrOuter(Arc<osr::OsrName>, u32),
    OsrCallee(Arc<osr::OsrName>, u32),
    OsrResolve(Arc<osr::OsrName>, bool, bool),
    OsrWriteOuter(Arc<osr::OsrName>, bool),
    OsrUpdate(Arc<osr::OsrName>, f64, bool, bool),
    Callee(Option<u8>, Outer, u32),
    Method(Box<Field>, u32),
    MethodDynamic(u32),
    Call(usize, u32, JsString, bool),
    This,
    Number(f64),
    Bool(bool),
    Str(JsString),
    Null,
    Undefined,
    Member(Box<Field>, u32),
    LocalMember(Box<Field>, u8, u32, u32),
    Index(u32),
    TypeOf(u8),
    Unary(JsUnaryOp),
    Binary(JsBinOp),
    BinaryLocal(JsBinOp, u8, u32),
    BinaryNumber(JsBinOp, f64),
    Branch(usize),
    Jump(usize),
    IterOpen,
    IterNext(usize),
    IterClose,
    TryPush(usize),
    TryPop,
    GrantGrace,
}

/// One exception table entry. `start..end` is the protected op range;
/// `target` is the entry op of the catch body or of the duplicated finally
/// rethrow path. Catch handlers push the pending error on the operand stack
/// (their target starts with `Op::Store`); finally handlers stash it in the
/// hidden slot their rethrow copy ends with (`Op::ThrowSlot`).
#[derive(Debug)]
struct Handler {
    start: usize,
    end: usize,
    target: usize,
    slot: Option<u8>,
    err_slot: Option<u8>,
}

/// Runtime bookkeeping for one entered try block.
#[derive(Clone, Copy)]
struct Tracked {
    handler: usize,
    frame: usize,
    refs: usize,
    iters: usize,
    tdz: u64,
}

enum Step {
    Value(JsVal),
    Continue,
    Jump(usize),
    Return(JsVal),
    Tail(calls::Call),
}

impl Program {
    fn writable(&self, rt: &mut JsRuntime, slot: u8, tdz: u64) -> Result<(), JsVal> {
        Self::initialized(rt, slot, tdz)?;
        if let Some((_, name)) = self.constants.iter().find(|(id, _)| *id == slot) {
            return Err(rt.throw_str(format!("TypeError: Assignment to constant '{name}'")));
        }
        Ok(())
    }

    #[inline]
    fn initialized(rt: &mut JsRuntime, slot: u8, tdz: u64) -> Result<(), JsVal> {
        if tdz & (1u64 << slot) != 0 {
            return Err(rt.throw_str("ReferenceError: binding is not initialized"));
        }
        Ok(())
    }

    #[inline(never)]
    pub(super) fn run(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        args: &[JsVal],
        tiny: bool,
        next: &mut Option<calls::Call>,
    ) -> Result<JsVal, JsVal> {
        // One enabled-check counts the dispatch and marks its tier: step
        // charges of this invocation, including those of nested non-user
        // dispatches, belong to the bytecode tier.
        let _tier = coverage::enter_bytecode_call();
        // Match the normal call's GC boundary. Getters and coercions can
        // reenter the VM, so each invocation owns its scratch storage.
        let mut frame = rt
            .free_args
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(self.locals + 4));
        let copied = args.len().min(self.params);
        if copied != 0 {
            frame.extend_from_slice(&args[..copied]);
        }
        if frame.len() != self.locals {
            frame.resize(self.locals, JsVal::Undefined);
        }
        // A return or a throw can leave several for-of loops. Unwind their
        // iterators in reverse order, preserving the original exception.
        let mut iterators = Vec::new();
        let mut result = self.execute(rt, closure, this, &mut frame, tiny, next, &mut iterators);
        while let Some(mut iter) = iterators.pop() {
            result = iter.finish(rt, result);
        }
        rt.recycle_args(frame);
        result
    }

    fn execute_tracked(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        frame: &mut Vec<JsVal>,
        tiny: bool,
        next: &mut Option<calls::Call>,
        iterators: &mut Vec<iteration::Record>,
    ) -> Result<JsVal, JsVal> {
        // Tiny bodies skip the leading statement charge in the AST tier.
        debug_assert!(!tiny || matches!(self.ops.first(), Some(Op::Step)));
        let mut pc = usize::from(tiny);
        let mut tdz = 0u64;
        let mut references: Vec<super::assignment::NameRef> = Vec::new();
        let mut tracked: Vec<Tracked> = Vec::new();
        // Per-iterator handler depth at `Op::IterOpen` time: an iterator's
        // close is protected by the handlers that wrapped its loop.
        let mut iter_handlers: Vec<usize> = Vec::new();
        while let Some(op) = self.ops.get(pc) {
            pc += 1;
            let step = self.step_op(
                rt, closure, this, frame, &mut references, iterators, &mut iter_handlers,
                &mut tracked, &mut tdz, op,
            );
            match step {
                Ok(Step::Value(v)) => frame.push(v),
                Ok(Step::Continue) => {}
                Ok(Step::Jump(target)) => pc = target,
                Ok(Step::Return(v)) => {
                    // IteratorClose for iterators exited by the return runs
                    // before the return completes. Handlers entered inside a
                    // loop body end with that body, so they retire before the
                    // loop's iterator closes; a throwing `return()` then
                    // reaches the handlers that actually wrap the loop, like
                    // the interpreter's `it.finish`.
                    let value = v;
                    let mut cancelled = false;
                    while let Some(&opened_at) = iter_handlers.last() {
                        if tracked.len() > opened_at {
                            tracked.truncate(opened_at);
                        }
                        let mut iter = iterators.pop().unwrap();
                        iter_handlers.pop();
                        match iter.finish(rt, Ok(())) {
                            Ok(_) => {}
                            Err(close_err) => {
                                match self.unwind(
                                    rt,
                                    close_err.clone(),
                                    pc - 1,
                                    frame,
                                    &mut references,
                                    iterators,
                                    &mut iter_handlers,
                                    &mut tracked,
                                    &mut tdz,
                                )? {
                                    Some(target) => {
                                        pc = target;
                                        cancelled = true;
                                    }
                                    None => return Err(close_err),
                                }
                            }
                        }
                        if cancelled {
                            break;
                        }
                    }
                    if cancelled {
                        continue;
                    }
                    return Ok(value);
                }
                Ok(Step::Tail(call)) => {
                    *next = Some(call);
                    return Ok(JsVal::Undefined);
                }
                Err(err) => {
                    match self.unwind(
                        rt,
                        err.clone(),
                        pc - 1,
                        frame,
                        &mut references,
                        iterators,
                        &mut iter_handlers,
                        &mut tracked,
                        &mut tdz,
                    )? {
                        Some(target) => pc = target,
                        None => return Err(err),
                    }
                }
            }
        }
        debug_assert_eq!(frame.len(), self.locals);
        Ok(JsVal::Undefined)
    }

    fn execute(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        frame: &mut Vec<JsVal>,
        tiny: bool,
        next: &mut Option<calls::Call>,
        iterators: &mut Vec<iteration::Record>,
    ) -> Result<JsVal, JsVal> {
        if self.handlers.is_empty() {
            self.execute_straight(rt, closure, this, frame, tiny, next, iterators)
        } else {
            self.execute_tracked(rt, closure, this, frame, tiny, next, iterators)
        }
    }

    /// The dispatch loop for try-free functions: the original direct
    /// control flow, unchanged, so per-op cost is untouched.
    fn execute_straight(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        frame: &mut Vec<JsVal>,
        tiny: bool,
        next: &mut Option<calls::Call>,
        iterators: &mut Vec<iteration::Record>,
    ) -> Result<JsVal, JsVal> {
        // Tiny bodies skip the leading statement charge in the AST tier.
        debug_assert!(!tiny || matches!(self.ops.first(), Some(Op::Step)));
        let mut pc = usize::from(tiny);
        let mut tdz = 0u64;
        let mut references = Vec::new();
        while let Some(op) = self.ops.get(pc) {
            pc += 1;
            let value = match op {
                Op::Step => {
                    rt.check_budget()?;
                    continue;
                }
                Op::ReturnUndefined => return Ok(JsVal::Undefined),
                Op::Return => return Ok(frame.pop().unwrap()),
                Op::Throw => return Err(frame.pop().unwrap()),
                Op::EmptyValue => JsVal::Undefined,
                Op::Enter(mask) => {
                    tdz |= mask;
                    continue;
                }
                Op::Pop => {
                    frame.pop();
                    continue;
                }
                Op::Set(i) => {
                    self.writable(rt, *i, tdz)?;
                    frame[*i as usize] = frame.last().unwrap().clone();
                    continue;
                }
                Op::Read(i) => {
                    Self::initialized(rt, *i, tdz)?;
                    frame[*i as usize].clone()
                }
                Op::Update(i, delta, prefix) => {
                    Self::initialized(rt, *i, tdz)?;
                    let (prev, value) = rt.increment(&frame[*i as usize], *delta)?;
                    self.writable(rt, *i, tdz)?;
                    frame[*i as usize] = value.clone();
                    if *prefix { value } else { prev }
                }
                Op::Store(i) => {
                    tdz &= !(1u64 << *i);
                    frame[*i as usize] = frame.pop().unwrap();
                    continue;
                }
                Op::Mark(pos) => {
                    rt.set_frame_pos(*pos);
                    continue;
                }
                Op::Closure(plan) => plan.create(rt, closure, this, frame, tdz, self)?,
                Op::Array(count) => {
                    let values = frame.split_off(frame.len() - count);
                    JsVal::Object(rt.alloc_array(values))
                }
                Op::Define(key) => {
                    let v = frame.pop().unwrap();
                    let Some(JsVal::Object(obj)) = frame.last() else {
                        unreachable!()
                    };
                    rt.set_prop_raw(*obj, key, v);
                    continue;
                }
                Op::ReadMember(site) => site.get(rt, frame.last().unwrap())?,
                Op::SaveMember(site, strict) => {
                    let rhs = frame.pop().unwrap();
                    let obj = frame.pop().unwrap();
                    site.put(rt, &obj, rhs.clone(), *strict)?;
                    rhs
                }
                Op::UpdateMember(site, delta, prefix, strict) => {
                    let obj = frame.pop().unwrap();
                    let v = site.get(rt, &obj)?;
                    let (old, new) = rt.increment(&v, *delta)?;
                    site.put(rt, &obj, new.clone(), *strict)?;
                    if *prefix { new } else { old }
                }
                Op::Resolve(name, strict, read) => {
                    let reference = rt.resolve_name_ref(closure, name)?;
                    if *read {
                        frame.push(reference.read(rt, name, *strict)?);
                    }
                    references.push(reference);
                    continue;
                }
                Op::OsrResolve(name, _strict, read) => {
                    let reference = name.resolve(rt, closure)?;
                    if *read {
                        frame.push(name.read(rt, closure)?);
                    }
                    references.push(reference);
                    continue;
                }
                Op::WriteOuter(name, strict) => {
                    let v = frame.last().unwrap().clone();
                    references.pop().unwrap().write(rt, name, v, *strict)?;
                    continue;
                }
                Op::OsrWriteOuter(name, strict) => {
                    let v = frame.last().unwrap().clone();
                    references.pop().unwrap().write_fast(
                        rt,
                        name.name_str(),
                        v,
                        *strict,
                        name.key(),
                    )?;
                    continue;
                }
                Op::UpdateOuter(name, delta, prefix, strict) => {
                    let reference = rt.resolve_name_ref(closure, name)?;
                    let old = reference.read(rt, name, *strict)?;
                    let (old, new) = rt.increment(&old, *delta)?;
                    reference.write(rt, name, new.clone(), *strict)?;
                    if *prefix { new } else { old }
                }
                Op::OsrUpdate(name, delta, prefix, strict) => {
                    let reference = name.resolve(rt, closure)?;
                    let old = name.read(rt, closure)?;
                    let (old, new) = rt.increment(&old, *delta)?;
                    reference.write_fast(
                        rt,
                        name.name_str(),
                        new.clone(),
                        *strict,
                        name.key(),
                    )?;
                    if *prefix { new } else { old }
                }
                Op::SaveIndex(strict) => {
                    let rhs = frame.pop().unwrap();
                    let key = frame.pop().unwrap();
                    let obj = frame.pop().unwrap();
                    let key = rt.reference_key(&obj, key, true)?;
                    rt.write_property(&obj, &key, rhs.clone(), true, *strict)?;
                    rhs
                }
                Op::Logical(op, end) => {
                    let left = frame.last().unwrap();
                    let done = match op {
                        JsBinOp::And => !left.to_bool(),
                        JsBinOp::Or => left.to_bool(),
                        _ => !left.is_nullish(),
                    };
                    if done {
                        pc = *end;
                    } else {
                        frame.pop();
                    }
                    continue;
                }
                Op::Branch(target) => {
                    if !frame.pop().unwrap().to_bool() {
                        pc = *target;
                    }
                    continue;
                }
                Op::Jump(target) => {
                    pc = *target;
                    continue;
                }
                Op::IterOpen => {
                    let value = frame.pop().unwrap();
                    iterators.push(iteration::Record::get(rt, &value)?);
                    continue;
                }
                Op::IterNext(end) => {
                    let Some(item) = iterators.last_mut().unwrap().step(rt, true)? else {
                        iterators.pop();
                        pc = *end;
                        continue;
                    };
                    item
                }
                Op::IterClose => {
                    iterators.pop().unwrap().finish(rt, Ok(()))?;
                    continue;
                }
                Op::Callee(slot, name, pos) => {
                    rt.set_frame_pos(*pos);
                    frame.push(JsVal::Undefined);
                    match slot {
                        Some(i) => {
                            Self::initialized(rt, *i, tdz)?;
                            frame[*i as usize].clone()
                        }
                        None => name.load(rt, closure)?,
                    }
                }
                Op::OsrCallee(name, pos) => {
                    rt.set_frame_pos(*pos);
                    frame.push(JsVal::Undefined);
                    name.read(rt, closure)?
                }
                Op::Method(site, pos) => {
                    let obj = frame.last().unwrap();
                    rt.set_frame_pos(*pos);
                    if obj.is_nullish() {
                        return Err(rt.nullish_property_error(
                            obj,
                            &JsVal::Str(site.key.clone()),
                            false,
                        ));
                    }
                    site.get(rt, obj)?
                }
                Op::MethodDynamic(pos) => {
                    let key = frame.pop().unwrap();
                    rt.set_frame_pos(*pos);
                    let obj = frame.last().unwrap();
                    rt.get_computed(obj, key)?
                }
                Op::Call(count, pos, hint, tail) => {
                    let start = frame.len() - count;
                    let JsVal::Object(id) = frame[start - 1] else {
                        rt.set_frame_pos(*pos);
                        return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                    };
                    if !rt.is_callable(id) {
                        rt.set_frame_pos(*pos);
                        return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                    }
                    let receiver = std::mem::replace(&mut frame[start - 2], JsVal::Undefined);
                    if *tail {
                        rt.set_frame_pos(*pos);
                        let mut args = rt.free_args.pop().unwrap_or_default();
                        args.extend(frame.drain(start..));
                        *next = Some(calls::Call {
                            function: id,
                            receiver,
                            args,
                        });
                        return Ok(JsVal::Undefined);
                    }
                    let result = rt.invoke_simple(id, receiver, &frame[start..], *pos)?;
                    frame.truncate(start - 2);
                    result
                }
                Op::Member(site, pos) => {
                    let obj = frame.pop().unwrap();
                    rt.set_frame_pos(*pos);
                    site.get(rt, &obj)?
                }
                Op::LocalMember(site, slot, name_pos, pos) => {
                    // Same two steps and exception positions as Step, Load,
                    // Member. No temporary copy of the receiver is needed.
                    rt.check_budget()?;
                    rt.check_budget()?;
                    rt.set_frame_pos(*name_pos);
                    Self::initialized(rt, *slot, tdz)?;
                    rt.set_frame_pos(*pos);
                    site.get(rt, &frame[*slot as usize])?
                }
                Op::Index(pos) => {
                    let key = frame.pop().unwrap();
                    let obj = frame.pop().unwrap();
                    rt.set_frame_pos(*pos);
                    rt.get_computed(&obj, key)?
                }
                Op::Unary(op) => {
                    let v = frame.pop().unwrap();
                    match op {
                        JsUnaryOp::Not => JsVal::Bool(!v.to_bool()),
                        JsUnaryOp::Typeof => JsVal::str(v.typeof_str(&rt.heap)),
                        JsUnaryOp::Void => JsVal::Undefined,
                        _ => rt.numeric_unary(*op, &v)?,
                    }
                }
                Op::BinaryLocal(op, slot, pos) => {
                    rt.check_budget()?;
                    rt.set_frame_pos(*pos);
                    Self::initialized(rt, *slot, tdz)?;
                    let right = frame[*slot as usize].clone();
                    rt.eval_bin_op(*op, frame.pop().unwrap(), right)?
                }
                Op::BinaryNumber(op, n) => {
                    rt.check_budget()?;
                    rt.eval_bin_op(*op, frame.pop().unwrap(), JsVal::Number(*n))?
                }
                Op::Binary(op) => {
                    let r = frame.pop().unwrap();
                    let l = frame.pop().unwrap();
                    rt.eval_bin_op(*op, l, r)?
                }
                _ => {
                    rt.check_budget()?;
                    match op {
                        Op::Load(i, pos) => {
                            rt.set_frame_pos(*pos);
                            Self::initialized(rt, *i, tdz)?;
                            frame[*i as usize].clone()
                        }
                        Op::Outer(name, pos) => {
                            rt.set_frame_pos(*pos);
                            name.load(rt, closure)?
                        }
                        Op::OsrOuter(name, pos) => {
                            rt.set_frame_pos(*pos);
                            name.read(rt, closure)?
                        }
                        Op::TypeOf(i) => {
                            Self::initialized(rt, *i, tdz)?;
                            JsVal::str(frame[*i as usize].typeof_str(&rt.heap))
                        }
                        Op::This => rt.resolve_this(this)?,
                        Op::Number(n) => JsVal::Number(*n),
                        Op::Bool(b) => JsVal::Bool(*b),
                        Op::Str(s) => JsVal::Str(s.clone()),
                        Op::Null => JsVal::Null,
                        Op::Object => JsVal::Object(rt.alloc_plain_obj()),
                        Op::Undefined => JsVal::Undefined,
                        _ => unreachable!(),
                    }
                }
            };
            frame.push(value);
        }
        debug_assert_eq!(frame.len(), self.locals);
        Ok(JsVal::Undefined)
    }

    /// Executes one instruction. Errors surface as `Err` so `execute` can
    /// route them through the exception table before propagating. Inlined so
    /// the dispatch loop keeps the original per-op code shape.
    #[inline(always)]
    fn step_op(
        &self,
        rt: &mut JsRuntime,
        closure: EnvId,
        this: &JsVal,
        frame: &mut Vec<JsVal>,
        references: &mut Vec<super::assignment::NameRef>,
        iterators: &mut Vec<iteration::Record>,
        iter_handlers: &mut Vec<usize>,
        tracked: &mut Vec<Tracked>,
        tdz: &mut u64,
        op: &Op,
    ) -> Result<Step, JsVal> {
        Ok(match op {
            Op::Step => {
                rt.check_budget()?;
                Step::Continue
            }
            Op::ReturnUndefined => return Ok(Step::Return(JsVal::Undefined)),
            Op::Return => return Ok(Step::Return(frame.pop().unwrap())),
            Op::Throw => return Err(frame.pop().unwrap()),
            Op::ThrowSlot(slot) => return Err(frame[*slot as usize].clone()),
            Op::EmptyValue => Step::Value(JsVal::Undefined),
            Op::Enter(mask) => {
                *tdz |= mask;
                Step::Continue
            }
            Op::Pop => {
                frame.pop();
                Step::Continue
            }
            Op::Set(i) => {
                self.writable(rt, *i, *tdz)?;
                frame[*i as usize] = frame.last().unwrap().clone();
                Step::Continue
            }
            Op::Read(i) => {
                Self::initialized(rt, *i, *tdz)?;
                Step::Value(frame[*i as usize].clone())
            }
            Op::Update(i, delta, prefix) => {
                Self::initialized(rt, *i, *tdz)?;
                let (prev, value) = rt.increment(&frame[*i as usize], *delta)?;
                self.writable(rt, *i, *tdz)?;
                frame[*i as usize] = value.clone();
                Step::Value(if *prefix { value } else { prev })
            }
            Op::Store(i) => {
                *tdz &= !(1u64 << *i);
                frame[*i as usize] = frame.pop().unwrap();
                Step::Continue
            }
            Op::Mark(pos) => {
                rt.set_frame_pos(*pos);
                Step::Continue
            }
            Op::Closure(plan) => Step::Value(plan.create(rt, closure, this, frame, *tdz, self)?),
            Op::Array(count) => {
                let values = frame.split_off(frame.len() - count);
                Step::Value(JsVal::Object(rt.alloc_array(values)))
            }
            Op::Define(key) => {
                let v = frame.pop().unwrap();
                let Some(JsVal::Object(obj)) = frame.last() else {
                    unreachable!()
                };
                rt.set_prop_raw(*obj, key, v);
                Step::Continue
            }
            Op::ReadMember(site) => Step::Value(site.get(rt, frame.last().unwrap())?),
            Op::SaveMember(site, strict) => {
                let rhs = frame.pop().unwrap();
                let obj = frame.pop().unwrap();
                site.put(rt, &obj, rhs.clone(), *strict)?;
                Step::Value(rhs)
            }
            Op::UpdateMember(site, delta, prefix, strict) => {
                let obj = frame.pop().unwrap();
                let v = site.get(rt, &obj)?;
                let (old, new) = rt.increment(&v, *delta)?;
                site.put(rt, &obj, new.clone(), *strict)?;
                Step::Value(if *prefix { new } else { old })
            }
            Op::Resolve(name, strict, read) => {
                let reference = rt.resolve_name_ref(closure, name)?;
                if *read {
                    frame.push(reference.read(rt, name, *strict)?);
                }
                references.push(reference);
                Step::Continue
            }
            Op::OsrResolve(name, _strict, read) => {
                let reference = name.resolve(rt, closure)?;
                if *read {
                    frame.push(name.read(rt, closure)?);
                }
                references.push(reference);
                Step::Continue
            }
            Op::WriteOuter(name, strict) => {
                let v = frame.last().unwrap().clone();
                references.pop().unwrap().write(rt, name, v, *strict)?;
                Step::Continue
            }
            Op::OsrWriteOuter(name, strict) => {
                let v = frame.last().unwrap().clone();
                references.pop().unwrap().write_fast(
                    rt,
                    name.name_str(),
                    v,
                    *strict,
                    name.key(),
                )?;
                Step::Continue
            }
            Op::UpdateOuter(name, delta, prefix, strict) => {
                let reference = rt.resolve_name_ref(closure, name)?;
                let old = reference.read(rt, name, *strict)?;
                let (old, new) = rt.increment(&old, *delta)?;
                reference.write(rt, name, new.clone(), *strict)?;
                Step::Value(if *prefix { new } else { old })
            }
            Op::OsrUpdate(name, delta, prefix, strict) => {
                let reference = name.resolve(rt, closure)?;
                let old = name.read(rt, closure)?;
                let (old, new) = rt.increment(&old, *delta)?;
                reference.write_fast(
                    rt,
                    name.name_str(),
                    new.clone(),
                    *strict,
                    name.key(),
                )?;
                Step::Value(if *prefix { new } else { old })
            }
            Op::SaveIndex(strict) => {
                let rhs = frame.pop().unwrap();
                let key = frame.pop().unwrap();
                let obj = frame.pop().unwrap();
                let key = rt.reference_key(&obj, key, true)?;
                rt.write_property(&obj, &key, rhs.clone(), true, *strict)?;
                Step::Value(rhs)
            }
            Op::Logical(op, end) => {
                let left = frame.last().unwrap();
                let done = match op {
                    JsBinOp::And => !left.to_bool(),
                    JsBinOp::Or => left.to_bool(),
                    _ => !left.is_nullish(),
                };
                if done {
                    Step::Jump(*end)
                } else {
                    frame.pop();
                    Step::Continue
                }
            }
            Op::Branch(target) => {
                if !frame.pop().unwrap().to_bool() {
                    Step::Jump(*target)
                } else {
                    Step::Continue
                }
            }
            Op::Jump(target) => Step::Jump(*target),
            Op::IterOpen => {
                let value = frame.pop().unwrap();
                iterators.push(iteration::Record::get(rt, &value)?);
                iter_handlers.push(tracked.len());
                Step::Continue
            }
            Op::IterNext(end) => {
                let item = match iterators.last_mut().unwrap().step(rt, true)? {
                    Some(item) => item,
                    None => {
                        iterators.pop();
                        iter_handlers.pop();
                        return Ok(Step::Jump(*end));
                    }
                };
                Step::Value(item)
            }
            Op::IterClose => {
                // The metadata pops before the fallible finish: an error from
                // the iterator's `return()` must not leave stale entries.
                iter_handlers.pop();
                iterators.pop().unwrap().finish(rt, Ok(()))?;
                Step::Continue
            }
            Op::TryPush(handler) => {
                tracked.push(Tracked {
                    handler: *handler,
                    frame: frame.len(),
                    refs: references.len(),
                    iters: iterators.len(),
                    tdz: *tdz,
                });
                Step::Continue
            }
            Op::TryPop => {
                tracked.pop();
                Step::Continue
            }
            Op::GrantGrace => {
                rt.grant_catch_grace();
                Step::Continue
            }
            Op::Callee(slot, name, pos) => {
                rt.set_frame_pos(*pos);
                frame.push(JsVal::Undefined);
                Step::Value(match slot {
                    Some(i) => {
                        Self::initialized(rt, *i, *tdz)?;
                        frame[*i as usize].clone()
                    }
                    None => name.load(rt, closure)?,
                })
            }
            Op::OsrCallee(name, pos) => {
                rt.set_frame_pos(*pos);
                frame.push(JsVal::Undefined);
                Step::Value(name.read(rt, closure)?)
            }
            Op::Method(site, pos) => {
                let obj = frame.last().unwrap();
                rt.set_frame_pos(*pos);
                if obj.is_nullish() {
                    return Err(rt.nullish_property_error(
                        obj,
                        &JsVal::Str(site.key.clone()),
                        false,
                    ));
                }
                Step::Value(site.get(rt, obj)?)
            }
            Op::MethodDynamic(pos) => {
                let key = frame.pop().unwrap();
                rt.set_frame_pos(*pos);
                let obj = frame.last().unwrap();
                Step::Value(rt.get_computed(obj, key)?)
            }
            Op::Call(count, pos, hint, tail) => {
                let start = frame.len() - count;
                let JsVal::Object(id) = frame[start - 1] else {
                    rt.set_frame_pos(*pos);
                    return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                };
                if !rt.is_callable(id) {
                    rt.set_frame_pos(*pos);
                    return Err(rt.throw_str(format!("TypeError: {hint} is not a function")));
                }
                let receiver = std::mem::replace(&mut frame[start - 2], JsVal::Undefined);
                if *tail {
                    rt.set_frame_pos(*pos);
                    let mut args = rt.free_args.pop().unwrap_or_default();
                    args.extend(frame.drain(start..));
                    Step::Tail(calls::Call {
                        function: id,
                        receiver,
                        args,
                    })
                } else {
                    let result = rt.invoke_simple(id, receiver, &frame[start..], *pos)?;
                    frame.truncate(start - 2);
                    Step::Value(result)
                }
            }
            Op::Member(site, pos) => {
                let obj = frame.pop().unwrap();
                rt.set_frame_pos(*pos);
                Step::Value(site.get(rt, &obj)?)
            }
            Op::LocalMember(site, slot, name_pos, pos) => {
                // Same two steps and exception positions as Step, Load,
                // Member. No temporary copy of the receiver is needed.
                rt.check_budget()?;
                rt.check_budget()?;
                rt.set_frame_pos(*name_pos);
                Self::initialized(rt, *slot, *tdz)?;
                rt.set_frame_pos(*pos);
                Step::Value(site.get(rt, &frame[*slot as usize])?)
            }
            Op::Index(pos) => {
                let key = frame.pop().unwrap();
                let obj = frame.pop().unwrap();
                rt.set_frame_pos(*pos);
                Step::Value(rt.get_computed(&obj, key)?)
            }
            Op::Unary(op) => {
                let v = frame.pop().unwrap();
                Step::Value(match op {
                    JsUnaryOp::Not => JsVal::Bool(!v.to_bool()),
                    JsUnaryOp::Typeof => JsVal::str(v.typeof_str(&rt.heap)),
                    JsUnaryOp::Void => JsVal::Undefined,
                    _ => rt.numeric_unary(*op, &v)?,
                })
            }
            Op::BinaryLocal(op, slot, pos) => {
                rt.check_budget()?;
                rt.set_frame_pos(*pos);
                Self::initialized(rt, *slot, *tdz)?;
                let right = frame[*slot as usize].clone();
                Step::Value(rt.eval_bin_op(*op, frame.pop().unwrap(), right)?)
            }
            Op::BinaryNumber(op, n) => {
                rt.check_budget()?;
                Step::Value(rt.eval_bin_op(*op, frame.pop().unwrap(), JsVal::Number(*n))?)
            }
            Op::Binary(op) => {
                let r = frame.pop().unwrap();
                let l = frame.pop().unwrap();
                Step::Value(rt.eval_bin_op(*op, l, r)?)
            }
            _ => {
                rt.check_budget()?;
                match op {
                    Op::Load(i, pos) => {
                        rt.set_frame_pos(*pos);
                        Self::initialized(rt, *i, *tdz)?;
                        Step::Value(frame[*i as usize].clone())
                    }
                    Op::Outer(name, pos) => {
                        rt.set_frame_pos(*pos);
                        Step::Value(name.load(rt, closure)?)
                    }
                    Op::OsrOuter(name, pos) => {
                        rt.set_frame_pos(*pos);
                        Step::Value(name.read(rt, closure)?)
                    }
                    Op::TypeOf(i) => {
                        Self::initialized(rt, *i, *tdz)?;
                        Step::Value(JsVal::str(frame[*i as usize].typeof_str(&rt.heap)))
                    }
                    Op::This => Step::Value(rt.resolve_this(this)?),
                    Op::Number(n) => Step::Value(JsVal::Number(*n)),
                    Op::Bool(b) => Step::Value(JsVal::Bool(*b)),
                    Op::Str(s) => Step::Value(JsVal::Str(s.clone())),
                    Op::Null => Step::Value(JsVal::Null),
                    Op::Object => Step::Value(JsVal::Object(rt.alloc_plain_obj())),
                    Op::Undefined => Step::Value(JsVal::Undefined),
                    _ => unreachable!(),
                }
            }
        })
    }

    /// Routes an exception thrown by the op at `at` to the innermost covering
    /// handler. Crossed iterators close with the original error preserved;
    /// the matched handler is popped so the catch or finally body itself runs
    /// unprotected. `Ok(None)` propagates: `run` then closes the remaining
    /// iterators of this invocation.
    fn unwind(
        &self,
        rt: &mut JsRuntime,
        err: JsVal,
        at: usize,
        frame: &mut Vec<JsVal>,
        references: &mut Vec<super::assignment::NameRef>,
        iterators: &mut Vec<iteration::Record>,
        iter_handlers: &mut Vec<usize>,
        tracked: &mut Vec<Tracked>,
        tdz: &mut u64,
    ) -> Result<Option<usize>, JsVal> {
        let Some(pos) = tracked.iter().rposition(|t| {
            let h = &self.handlers[t.handler];
            h.start <= at && at < h.end
        }) else {
            return Ok(None);
        };
        let entry = tracked[pos];
        let handler = &self.handlers[entry.handler];
        frame.truncate(entry.frame);
        references.truncate(entry.refs);
        *tdz = entry.tdz;
        // The original thrown completion wins over any error a closing
        // iterator's return method throws, as in the interpreter.
        let mut outcome: Result<JsVal, JsVal> = Err(err);
        while iterators.len() > entry.iters {
            let mut iter = iterators.pop().unwrap();
            iter_handlers.pop();
            outcome = iter.finish(rt, outcome);
        }
        tracked.truncate(pos);
        // An exhausted budget throws before the handler's first statement;
        // hand the handler one bounded budget so recovery code runs once,
        // like the interpreter's catch entry (see grant_catch_grace).
        if handler.err_slot.is_none() {
            rt.grant_catch_grace();
        }
        match (&outcome, handler.err_slot, handler.slot) {
            (Err(pending), Some(err_slot), _) => {
                frame[err_slot as usize] = pending.clone();
            }
            (Err(pending), None, Some(_)) => frame.push(pending.clone()),
            _ => {}
        }
        Ok(Some(handler.target))
    }
}
