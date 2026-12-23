//! One immutable numeric template per loop site. The plan borrows its
//! instructions and keeps all mutable state in the current invocation.
use super::*;
use std::sync::{OnceLock, atomic::AtomicUsize};

#[derive(Default)]
pub(crate) struct Inputs<'a> {
    pub(super) names: Vec<&'a str>,
    pub(super) lengths: Vec<(usize, Reg)>,
}

struct Slot {
    name: Box<str>,
    entry: Reg,
    current: Reg,
}

pub(crate) struct Template {
    slots: Box<[Slot]>,
    arrays: Box<[(Box<str>, Option<TypedKind>)]>,
    lengths: Box<[(usize, Reg)]>,
    initial: Box<[f64]>,
    code: Box<[Op]>,
    stores: Box<[Store]>,
    completion: Completion,
    pub(in crate::vm::numeric_loop) lowered: OnceLock<Option<Lowered>>,
}

// Keep the total amount of cached code bounded, even for generated loops.
// The limit also covers sites retained by live closures in other runtimes.
const MAX_SITES: usize = 1024;
static LIVE: AtomicUsize = AtomicUsize::new(0);

impl Drop for Template {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn shape(a: &Sequence) -> Option<Option<TypedKind>> {
    match a.elements {
        Elements::Dense(_) if !a.growable => Some(None),
        Elements::Typed(k, ..) => Some(Some(k)),
        _ => None,
    }
}

impl Template {
    fn capture(plan: &Plan<'_>) -> Option<Self> {
        let inputs = plan.inputs.as_ref()?;
        if plan.append.is_some()
            || plan.inspected != 0
            || inputs.names.len() != plan.arrays.len()
            || plan.arrays.len() > 8
            || plan.scalars.len() > 24
            || plan.code.len() > 96
            || plan.scalars.iter().any(|s| s.name.len() > 128)
            || inputs.names.iter().any(|s| s.len() > 128)
        {
            return None;
        }
        let mut arrays = Vec::with_capacity(plan.arrays.len());
        for (i, a) in plan.arrays.iter().enumerate() {
            if plan.arrays[..i].iter().any(|other| a.aliases(other)) {
                return None;
            }
            arrays.push((inputs.names[i].into(), shape(a)?));
        }
        // The nonzero initializers are literals, update deltas and booleans.
        // Never retain the current values of lexical bindings or view lengths.
        let mut initial = plan.regs[..plan.count].to_vec();
        let slots = plan
            .scalars
            .iter()
            .map(|s| {
                initial[s.entry as usize] = 0.;
                Slot {
                    name: s.name.into(),
                    entry: s.entry,
                    current: s.current,
                }
            })
            .collect();
        for &(_, reg) in &inputs.lengths {
            initial[reg as usize] = 0.;
        }
        LIVE.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX_SITES).then_some(n + 1)
        })
        .ok()?;
        Some(Self {
            slots,
            arrays: arrays.into_boxed_slice(),
            lengths: inputs.lengths.clone().into_boxed_slice(),
            initial: initial.into_boxed_slice(),
            code: plan.code.as_ref().into(),
            stores: plan.stores.as_ref().into(),
            completion: plan.completion,
            lowered: OnceLock::new(),
        })
    }

    fn bind(&self, rt: &mut JsRuntime, env: EnvId) -> Option<Plan<'_>> {
        let mut p = Plan::empty();
        p.count = self.initial.len();
        p.regs[..p.count].copy_from_slice(&self.initial);
        p.code = Cow::Borrowed(&self.code);
        p.stores = Cow::Borrowed(&self.stores);
        p.completion = self.completion;
        p.template = Some(self);
        p.scalars.reserve_exact(self.slots.len());
        p.arrays.reserve_exact(self.arrays.len());
        let mut c = Compiler {
            rt,
            env,
            this_obj: None,
            plan: &mut p,
            nodes: 0,
            frames: Vec::new(),
            frozen: Vec::new(),
            try_ctx: Vec::new(),
            catch_params: Vec::new(),
        };
        for s in &self.slots {
            let (env, &JsVal::Number(value), global, writable) = c.binding(&s.name)? else {
                return None;
            };
            if s.current != s.entry && !writable {
                return None;
            }
            c.plan.regs[s.entry as usize] = value;
            c.plan.scalars.push(Scalar {
                name: &s.name,
                env,
                global,
                writable,
                entry: s.entry,
                current: s.current,
            });
        }
        for (i, (name, kind)) in self.arrays.iter().enumerate() {
            let (_, &JsVal::Object(id), _, _) = c.binding(name)? else {
                return None;
            };
            // Rebuild descriptors and alias sets even when a previous call
            // used this same object. Detach/resize can invalidate a view.
            if c.sequence_for(id)? != i {
                return None;
            }
            let a = &c.plan.arrays[i];
            if shape(a)? != *kind || c.plan.arrays[..i].iter().any(|other| a.aliases(other)) {
                return None;
            }
        }
        for &(array, reg) in &self.lengths {
            c.plan.regs[reg as usize] = c.checked_length(array)? as f64;
        }
        for store in &self.stores {
            let array = &p.arrays[store.sequence];
            if !array.writable {
                return None;
            }
            if let Elements::Typed(_, _, _, slot) = array.elements {
                p.buffer_written[slot] = true;
            }
        }
        Some(p)
    }
}

impl<'a> Plan<'a> {
    pub(in crate::vm::numeric_loop) fn prepare(
        rt: &mut JsRuntime,
        env: EnvId,
        test: &'a JsExpr,
        body: &'a JsStmt,
        step: Option<&'a JsExpr>,
        this_val: &JsVal,
        hot: &'a LoopHot,
    ) -> Option<Self> {
        if let Some(t) = hot.template.get()
            && let Some(p) = t.bind(rt, env)
        {
            return Some(p);
        }
        let mut plan = Self::compile(rt, env, test, body, step, this_val)?;
        if hot.template.get().is_none()
            && let Some(template) = Template::capture(&plan)
            && hot.template.set(Box::new(template)).is_ok()
        {
            plan.template = hot.template.get().map(Box::as_ref);
        }
        Some(plan)
    }
}
