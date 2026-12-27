//! One immutable numeric template per loop site. The plan borrows its
//! instructions and keeps all mutable state in the current invocation.
use super::table::{ClosureArrayDesc, ClosureTableTemplate};
use super::*;
use std::sync::{OnceLock, atomic::AtomicUsize};

#[derive(Default)]
pub(crate) struct Inputs<'a> {
    pub(super) names: Vec<(usize, &'a str)>,
    pub(super) lengths: Vec<(usize, Reg)>,
}

struct Slot {
    name: Box<str>,
    entry: Reg,
    current: Reg,
}

enum TemplateArray {
    Named { name: Box<str>, kind: Option<TypedKind> },
    GuardLen { guard: usize },
    GuardClass { guard: usize },
    GuardField { guard: usize, field: usize },
}

struct GuardTemplate {
    base: Box<str>,
    method: Box<str>,
    len: usize,
    branches: Box<[Branch]>,
    fields: Box<[Box<str>]>,
}

struct GuardData {
    classes: Vec<f64>,
    fields: Vec<Vec<f64>>,
    inspected: usize,
}

pub(crate) struct Template {
    /// Runtime that captured this template; templates embed runtime-local
    /// `ObjId`/`EnvId`/shape indices and must never bind in another runtime.
    runtime_id: u16,
    slots: Box<[Slot]>,
    arrays: Box<[TemplateArray]>,
    guards: Box<[GuardTemplate]>,
    lengths: Box<[(usize, Reg)]>,
    initial: Box<[f64]>,
    code: Box<[Op]>,
    stores: Box<[Store]>,
    completion: Completion,
    closure: Option<Box<ClosureTableTemplate>>,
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

fn validate_guard(rt: &JsRuntime, array_id: ObjId, g: &GuardTemplate) -> Option<GuardData> {
    if !rt.frames.proxies.is_empty() {
        return None;
    }
    let o = &rt.heap[array_id.0];
    let ObjectKind::Array(a) = &o.kind else {
        return None;
    };
    if o.sparse_len() != 0
        || o.has_holes()
        || o.props.len() >= 64
        || o.props.keys().any(|k| array::index(k).is_some())
        || a.len() != g.len
        || !(1..=8192).contains(&g.len)
    {
        return None;
    }
    let n = g.len;
    let mut classes = vec![0.0; n];
    let mut fields: Vec<Vec<f64>> = g.fields.iter().map(|_| Vec::with_capacity(n)).collect();
    for (i, v) in a.iter().enumerate() {
        let JsVal::Object(oid) = v else {
            return None;
        };
        let obj = &rt.heap[oid.0];
        if !matches!(obj.kind, ObjectKind::Ordinary) {
            return None;
        }
        let shape = obj.shape_id();
        if shape == 0 {
            return None;
        }
        let proto = obj.proto();
        let fnid = super::lookup_method_user(rt, oid, &g.method)?;
        let class = g
            .branches
            .iter()
            .position(|b| b.fnid == fnid && b.proto == proto && b.shape == shape)?;
        classes[i] = class as f64;
        for (fi, name) in g.fields.iter().enumerate() {
            let slot = obj.props.get(name)?;
            if slot.accessor {
                return None;
            }
            let JsVal::Number(val) = slot.value else {
                return None;
            };
            fields[fi].push(val);
        }
    }
    let inspected = n.checked_mul(1 + g.fields.len())?;
    if inspected > 8192 {
        return None;
    }
    Some(GuardData {
        classes,
        fields,
        inspected,
    })
}

impl Template {
    fn capture_table(plan: &Plan<'_>, runtime_id: u16) -> Option<Self> {
        let meta = plan.table.as_ref()?;
        if !plan.closures.is_empty()
            || plan.append.is_some()
            || !plan.method_guards.is_empty()
            || plan.inspected > 8192
            || plan.arrays.len() > 8
            || plan.scalars.len() > 24
            || plan.code.len() > 96
            || plan.stores.len() > MAX_STORES
            || plan.scalars.iter().any(|s| s.name.len() > 128)
        {
            return None;
        }
        let mut arrays = Vec::with_capacity(plan.arrays.len());
        for (i, a) in plan.arrays.iter().enumerate() {
            match &a.elements {
                Elements::Properties(data) => {
                    let col = meta.columns.iter().position(|c| c.seq == i)?;
                    if data.len() != meta.len {
                        return None;
                    }
                    arrays.push(ClosureArrayDesc::Column {
                        col,
                        values: data.clone().into_boxed_slice(),
                    });
                }
                Elements::FieldTable(t) => {
                    if !meta
                        .fields
                        .iter()
                        .any(|f| f.seq == i && f.prop == t.prop)
                    {
                        return None;
                    }
                    if t.objects
                        .iter()
                        .zip(&meta.objects)
                        .any(|(o, id)| o.is_some_and(|x| x != *id))
                    {
                        return None;
                    }
                    arrays.push(ClosureArrayDesc::Field {
                        prop: t.prop.clone().into_boxed_str(),
                        present: t
                            .objects
                            .iter()
                            .map(Option::is_some)
                            .collect::<Vec<_>>()
                            .into_boxed_slice(),
                        kinds: t.kinds.clone().into_boxed_slice(),
                        written: t.written,
                    });
                }
                _ => return None,
            }
        }
        if arrays.len() != meta.columns.len() + meta.fields.len() {
            return None;
        }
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
            .collect::<Vec<_>>()
            .into_boxed_slice();
        LIVE.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < MAX_SITES).then_some(n + 1)
        })
        .ok()?;
        Some(Self {
            runtime_id,
            slots,
            arrays: Box::new([]),
            guards: Box::new([]),
            lengths: Box::new([]),
            initial: initial.into_boxed_slice(),
            code: plan.code.as_ref().into(),
            stores: plan.stores.as_ref().into(),
            completion: plan.completion,
            closure: Some(Box::new(ClosureTableTemplate {
                meta: meta.clone(),
                arrays: arrays.into_boxed_slice(),
            })),
            lowered: OnceLock::new(),
        })
    }

    fn capture(plan: &Plan<'_>, runtime_id: u16) -> Option<Self> {
        if plan.table.is_some() {
            return Self::capture_table(plan, runtime_id);
        }
        let inputs = plan.inputs.as_ref()?;
        if !plan.closures.is_empty()
            || plan.append.is_some()
            || (plan.inspected != 0 && plan.method_guards.is_empty())
            || plan.inspected > 8192
            || plan.arrays.len() > 8
            || plan.scalars.len() > 24
            || plan.code.len() > 96
            || plan.scalars.iter().any(|s| s.name.len() > 128)
            || inputs.names.iter().any(|(_, s)| s.len() > 128)
        {
            return None;
        }
        let mut arrays = Vec::with_capacity(plan.arrays.len());
        for (i, a) in plan.arrays.iter().enumerate() {
            if plan.arrays[..i].iter().any(|other| a.aliases(other)) {
                return None;
            }
            if let Some((_, name)) = inputs.names.iter().find(|(seq, _)| *seq == i) {
                arrays.push(TemplateArray::Named {
                    name: (*name).into(),
                    kind: shape(a)?,
                });
                continue;
            }
            let mut desc = None;
            for (gi, g) in plan.method_guards.iter().enumerate() {
                if g.guard_seq == i {
                    desc = Some(TemplateArray::GuardLen { guard: gi });
                    break;
                }
                if g.class_seq == Some(i) {
                    desc = Some(TemplateArray::GuardClass { guard: gi });
                    break;
                }
                if let Some((fi, _)) = g
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, (_, seq))| *seq == i)
                {
                    desc = Some(TemplateArray::GuardField {
                        guard: gi,
                        field: fi,
                    });
                    break;
                }
            }
            let desc = desc?;
            if !matches!(a.elements, Elements::Properties(_)) || a.writable || a.growable {
                return None;
            }
            arrays.push(desc);
        }
        let guards = plan
            .method_guards
            .iter()
            .map(|g| GuardTemplate {
                base: g.base.as_str().into(),
                method: g.method.as_str().into(),
                len: g.len,
                branches: g.branches.clone().into_boxed_slice(),
                fields: g
                    .fields
                    .iter()
                    .map(|(name, _)| name.as_str().into())
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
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
            runtime_id,
            slots,
            arrays: arrays.into_boxed_slice(),
            guards,
            lengths: inputs.lengths.clone().into_boxed_slice(),
            initial: initial.into_boxed_slice(),
            code: plan.code.as_ref().into(),
            stores: plan.stores.as_ref().into(),
            completion: plan.completion,
            closure: None,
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
            table: None,
            loop_locals: Vec::new(),
            inner_loops: Vec::new(),
            inner_completion: None,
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
        let mut guard_data = Vec::with_capacity(self.guards.len());
        for g in &self.guards {
            let array_id = match c.binding(&g.base)?.1 {
                JsVal::Object(id) => *id,
                _ => return None,
            };
            guard_data.push(validate_guard(&*c.rt, array_id, g)?);
        }
        for data in &guard_data {
            c.plan.inspected = c.plan.inspected.checked_add(data.inspected)?;
        }
        if c.plan.inspected > 8192 {
            return None;
        }
        for (i, desc) in self.arrays.iter().enumerate() {
            match desc {
                TemplateArray::Named { name, kind } => {
                    let (_, &JsVal::Object(id), _, _) = c.binding(name)? else {
                        return None;
                    };
                    // Rebuild descriptors and alias sets even when a previous call
                    // used this same object. Detach/resize can invalidate a view.
                    if c.sequence_for(id)? != i {
                        return None;
                    }
                    let a = &c.plan.arrays[i];
                    if shape(a)? != *kind
                        || c.plan.arrays[..i].iter().any(|other| a.aliases(other))
                    {
                        return None;
                    }
                }
                TemplateArray::GuardLen { guard } => {
                    let len = self.guards[*guard].len;
                    c.plan.arrays.push(Sequence {
                        id: None,
                        elements: Elements::Properties(vec![0.0; len]),
                        length: len,
                        writable: false,
                        growable: false,
                    });
                }
                TemplateArray::GuardClass { guard } => {
                    let len = self.guards[*guard].len;
                    let values = guard_data[*guard].classes.clone();
                    c.plan.arrays.push(Sequence {
                        id: None,
                        elements: Elements::Properties(values),
                        length: len,
                        writable: false,
                        growable: false,
                    });
                }
                TemplateArray::GuardField { guard, field } => {
                    let len = self.guards[*guard].len;
                    let values = guard_data[*guard].fields[*field].clone();
                    c.plan.arrays.push(Sequence {
                        id: None,
                        elements: Elements::Properties(values),
                        length: len,
                        writable: false,
                        growable: false,
                    });
                }
            }
            if c.plan.arrays.len() != i + 1 {
                return None;
            }
        }
        for &(array, reg) in &self.lengths {
            c.plan.regs[reg as usize] = c.checked_length(array)? as f64;
        }
        if let Some(ct) = &self.closure {
            let (_, &JsVal::Object(arr_id), _, _) = c.binding(&ct.meta.array_name)? else {
                return None;
            };
            if arr_id != ct.meta.array_id {
                return None;
            }
            for (name, oid) in &ct.meta.direct_bindings {
                let (_, &JsVal::Object(id), _, _) = c.binding(name)? else {
                    return None;
                };
                if id != *oid {
                    return None;
                }
            }
            let (arrays, inspected) = c.bind_table_template(arr_id, ct)?;
            c.plan.arrays = arrays;
            c.plan.inspected = inspected;
            let mut updates = Vec::with_capacity(ct.meta.initial_store_regs.len());
            for (oid, prop, reg) in &ct.meta.initial_store_regs {
                let slot = c.rt.heap[oid.0].props.get(prop.as_str())?;
                if slot.accessor {
                    return None;
                }
                let JsVal::Number(v) = slot.value else {
                    return None;
                };
                updates.push((*reg, v));
            }
            for (reg, value) in updates {
                c.plan.regs[reg as usize] = value;
            }
        }
        for store in &self.stores {
            let array = &c.plan.arrays[store.sequence];
            if !array.writable {
                return None;
            }
            if let Elements::Typed(_, _, _, slot) = array.elements {
                c.plan.buffer_written[slot] = true;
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
            && t.runtime_id == rt.runtime_id
        {
            if let Some(p) = t.bind(rt, env) {
                return Some(p);
            }
            if !t.guards.is_empty() || t.closure.is_some() {
                // A changed prototype, shape, method or length invalidates
                // the compiled receiver dispatch; let the ordinary path run.
                return None;
            }
        }
        let mut plan = Self::compile(rt, env, test, body, step, this_val)?;
        if hot.template.get().is_none()
            && let Some(template) = Template::capture(&plan, rt.runtime_id)
            && hot.template.set(Box::new(template)).is_ok()
        {
            plan.template = hot.template.get().map(Box::as_ref);
        }
        Some(plan)
    }
}
