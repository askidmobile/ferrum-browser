//! Compile straight-line numeric code in SSA form. The execution plan
//! resolves all names and storage afresh, even on a template hit.
use super::*;
mod cache;
mod closure;
mod table;
pub(crate) use cache::{Inputs, Template};
pub(super) use table::TableMeta;

impl<'a> Plan<'a> {
    fn empty() -> Self {
        Self {
            scalars: Vec::new(),
            arrays: Vec::new(),
            buffers: Vec::new(),
            buffer_written: Vec::new(),
            code: Cow::default(),
            const_regs: Vec::new(),
            stores: Cow::default(),
            regs: Box::new([0.; REGISTERS]),
            count: 0,
            inspected: 0,
            completion: Completion::Empty,
            append: None,
            method_guards: Vec::new(),
            closures: Vec::new(),
            table: None,
            template: None,
            inputs: None,
        }
    }
    pub(super) fn compile(
        rt: &mut JsRuntime,
        env: EnvId,
        test: &'a JsExpr,
        body: &'a JsStmt,
        step: Option<&'a JsExpr>,
        this_val: &JsVal,
    ) -> Option<Self> {
        let mut p = Self::empty();
        p.inputs = Some(Inputs::default());
        let mut c = Compiler {
            rt,
            env,
            this_obj: match this_val {
                JsVal::Object(id) => Some(*id),
                _ => None,
            },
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
        c.prepare_closures(body)?;
        c.prepare_closure_table(body)?;
        let suffix = c.append_target(body);
        let cond = c.test(test, 0)?;
        c.emit(Op::Test(cond))?;
        if let Some(expr) = suffix {
            let unit = c.append_unit(expr)?;
            c.plan.append.as_mut()?.unit = unit;
        } else {
            c.statement(body, 0)?;
        }
        if let Some(step) = step {
            c.expression(step, 0)?;
        }
        p.table = c.finish_table()?;
        Some(p)
    }
}
struct Compiler<'r, 'a> {
    rt: &'r mut JsRuntime,
    env: EnvId,
    this_obj: Option<ObjId>,
    plan: &'r mut Plan<'a>,
    nodes: usize,
    frames: Vec<InlineFrame>,
    frozen: Vec<ObjId>,
    try_ctx: Vec<TryCtx>,
    catch_params: Vec<(String, Reg)>,
    table: Option<table::TableBuild>,
    loop_locals: Vec<table::LoopLocal>,
    inner_loops: Vec<table::InnerLoop>,
    inner_completion: Option<Reg>,
}

struct TryCtx {
    exc_reg: Reg,
    entry_scalars: Vec<Reg>,
    throws: Vec<usize>,
    dead: bool,
}

#[derive(Clone)]
struct Receiver {
    index_reg: Reg,
    objs: Vec<ObjId>,
    // Branches of one polymorphic call share the same element order, so a
    // field snapshot is read by every branch with the same index register.
    fields: std::rc::Rc<std::cell::RefCell<Vec<(String, usize)>>>,
}

struct InlineLocal {
    name: String,
    current: Option<Reg>,
    writable: bool,
    initialized: bool,
}

struct InlineFrame {
    closure: EnvId,
    locals: Vec<InlineLocal>,
    receiver: Option<Receiver>,
    ret_reg: Reg,
    returns: Vec<usize>,
    terminated: bool,
}

fn global_function(rt: &JsRuntime, name: &str) -> Option<ObjId> {
    let prop = rt.heap[rt.global_obj.0].props.get(name)?;
    if prop.accessor {
        return None;
    }
    match prop.value {
        JsVal::Object(fnid) => Some(fnid),
        _ => None,
    }
}

fn resolve_fn_object(rt: &JsRuntime, env: EnvId, name: &str) -> Option<ObjId> {
    let mut scope = Some(env);
    while let Some(id) = scope {
        let e = &rt.envs[id.0];
        if e.with_object || e.with_active || e.may_eval || rt.modules.alias(id, name) {
            return None;
        }
        if let Some(b) = e.bindings.get(name) {
            if b.uninitialized {
                return None;
            }
            return match b.val {
                JsVal::Object(fnid) => Some(fnid),
                _ => None,
            };
        }
        scope = e.parent;
    }
    global_function(rt, name)
}

fn lookup_method_user(rt: &JsRuntime, obj: ObjId, name: &str) -> Option<ObjId> {
    let mut cur = Some(obj);
    let mut depth = 0usize;
    while let Some(id) = cur {
        let o = &rt.heap[id.0];
        if !matches!(o.kind, ObjectKind::Ordinary) {
            return None;
        }
        if let Some(prop) = o.props.get(name) {
            if prop.accessor {
                return None;
            }
            let JsVal::Object(fnid) = prop.value else {
                return None;
            };
            let fobj = &rt.heap[fnid.0];
            if !matches!(&fobj.kind, ObjectKind::Function(JsFunction::User { .. })) {
                return None;
            }
            return Some(fnid);
        }
        cur = o.proto();
        depth += 1;
        if depth > 16 {
            return None;
        }
    }
    None
}

fn stmt_has_throw(list: &[JsStmt]) -> bool {
    for st in list {
        match st {
            JsStmt::Throw(_) => return true,
            JsStmt::Block(list) if stmt_has_throw(list) => return true,
            JsStmt::If(if_stmt) => {
                if stmt_has_throw(std::slice::from_ref(&if_stmt.then_branch)) {
                    return true;
                }
                if let Some(b) = &if_stmt.else_branch
                    && stmt_has_throw(std::slice::from_ref(b))
                {
                    return true;
                }
            }
            JsStmt::Try(t) => {
                if stmt_has_throw(&t.try_block) {
                    return true;
                }
                if t.catch_block.as_deref().is_some_and(stmt_has_throw) {
                    return true;
                }
                if t.finally_block.as_deref().is_some_and(stmt_has_throw) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn single_throw(s: &JsStmt) -> Option<&JsExpr> {
    match s {
        JsStmt::Throw(e) => Some(e),
        JsStmt::Block(list) if list.len() == 1 => single_throw(&list[0]),
        _ => None,
    }
}

fn collect_local_decls(
    list: &[JsStmt],
    out: &mut Vec<(String, bool, bool)>,
    nested: bool,
) -> Option<()> {
    for st in list {
        match st {
            JsStmt::VarDecl { kind, decls } => {
                let (writable, lexical) = match kind {
                    VarKind::Var => (true, false),
                    VarKind::Let | VarKind::Const if !nested => (*kind != VarKind::Const, true),
                    VarKind::Let | VarKind::Const => return None,
                    VarKind::Using | VarKind::AwaitUsing => return None,
                };
                for (pat, _) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return None;
                    };
                    if out.iter().any(|(n, _, _)| n == name.as_str()) {
                        return None;
                    }
                    out.push((name.clone(), writable, lexical));
                }
            }
            JsStmt::Block(list) => collect_local_decls(list, out, true)?,
            JsStmt::If(if_stmt) => {
                collect_local_decls(std::slice::from_ref(&if_stmt.then_branch), out, true)?;
                if let Some(eb) = &if_stmt.else_branch {
                    collect_local_decls(std::slice::from_ref(eb), out, true)?;
                }
            }
            JsStmt::Empty | JsStmt::Strict | JsStmt::Expr(_) | JsStmt::Return(_) => {}
            _ => return None,
        }
    }
    Some(())
}

fn compile_fast_function(
    rt: &JsRuntime,
    closure: EnvId,
    ast: &crate::ast::FunctionAst,
    depth: usize,
) -> Option<crate::fastnum::NumCode> {
    if depth > 8 || ast.constructor.is_some() || ast.is_async || ast.is_generator {
        return None;
    }
    if let Some(code) = &ast.fast_num {
        return Some(code.clone());
    }
    crate::fastnum::compile_resolved(&ast.params, &ast.body, &mut |name| {
        let fnid = resolve_fn_object(rt, closure, name)?;
        let obj = &rt.heap[fnid.0];
        let ObjectKind::Function(JsFunction::User {
            ast: nested,
            closure: nested_closure,
            ..
        }) = &obj.kind
        else {
            return None;
        };
        compile_fast_function(rt, *nested_closure, nested, depth + 1)
    })
}

impl<'a> Compiler<'_, 'a> {
    // Storing into a hole can invoke an inherited setter or be rejected.
    // A cached dense plan must reevaluate this on each activation.
    fn can_create_elements(&self, id: ObjId) -> bool {
        let receiver = &self.rt.heap[id.0];
        if !receiver.extensible || receiver.sealed_elements {
            return false;
        }
        let mut parent = receiver.proto();
        for _ in 0..16 {
            let Some(id) = parent else { return true };
            let p = &self.rt.heap[id.0];
            if !matches!(&p.kind, ObjectKind::Ordinary)
                && !matches!(&p.kind, ObjectKind::Array(a) if a.is_empty() && p.sparse_len() == 0)
            {
                return false;
            }
            if p.props.len() > 256 || p.props.keys().any(|name| array::index(name).is_some()) {
                return false;
            }
            parent = p.proto();
        }
        false
    }

    fn enter(&mut self, depth: usize) -> Option<()> {
        self.nodes += 1;
        (self.nodes <= 256 && depth <= 24).then_some(())
    }
    fn reg(&mut self, n: f64) -> Option<Reg> {
        let i = self.plan.count;
        *self.plan.regs.get_mut(i)? = n;
        self.plan.count += 1;
        Some(i as Reg)
    }
    fn emit(&mut self, op: Op) -> Option<()> {
        if self.plan.code.len() == MAX_CODE {
            return None;
        }
        self.plan.code.to_mut().push(op);
        Some(())
    }
    fn binary(&mut self, op: JsBinOp, l: Reg, r: Reg) -> Option<Reg> {
        let d = self.reg(0.)?;
        self.emit(Op::Arithmetic(op, l, r, d))?;
        Some(d)
    }
    fn const_reg(&mut self, v: f64) -> Option<Reg> {
        if let Some((_, r)) = self
            .plan
            .const_regs
            .iter()
            .find(|(x, _)| x.to_bits() == v.to_bits())
        {
            return Some(*r);
        }
        let r = self.reg(v)?;
        self.plan.const_regs.push((v, r));
        Some(r)
    }
    fn unary(&mut self, op: JsUnaryOp, r: Reg) -> Option<Reg> {
        let d = self.reg(0.)?;
        self.emit(Op::Unary(op, r, d))?;
        Some(d)
    }
    fn binding(&self, name: &str) -> Option<(EnvId, &JsVal, bool, bool)> {
        if self.catch_params.iter().any(|(n, _)| n == name)
            || self.plan.closures.iter().any(|v| v.name == name)
        {
            return None;
        }
        let mut scope = Some(self.env);
        let rt = &*self.rt;
        while let Some(id) = scope {
            let e = &rt.envs[id.0];
            if e.with_object || rt.modules.alias(id, name) {
                return None;
            }
            if let Some(b) = e.bindings.get(name) {
                if b.uninitialized {
                    return None;
                }
                let global = id == rt.global_env && !b.lexical;
                let mut writable = !b.is_const && !b.readonly_silent;
                if global {
                    let prop = rt.heap[rt.global_obj.0].props.get(name)?;
                    if prop.accessor {
                        return None;
                    }
                    writable &= prop.writable
                        && !name.starts_with("on")
                        && !matches!(name, "location" | "name" | "status" | "window" | "document");
                }
                return Some((id, &b.val, global, writable));
            }
            scope = e.parent;
        }
        None
    }
    fn scalar(&mut self, name: &'a str) -> Option<usize> {
        if let Some(i) = self.plan.scalars.iter().position(|s| s.name == name) {
            return Some(i);
        }
        let (env, &JsVal::Number(n), global, writable) = self.binding(name)? else {
            return None;
        };
        let entry = self.reg(n)?;
        let i = self.plan.scalars.len();
        self.plan.scalars.push(Scalar {
            name,
            env,
            global,
            entry,
            current: entry,
            writable,
        });
        Some(i)
    }
    fn var_scalar(&mut self, name: &'a str) -> Option<usize> {
        if let Some(i) = self.plan.scalars.iter().position(|s| s.name == name) {
            return Some(i);
        }
        let (env, val, global, writable) = self.binding(name)?;
        let n = match val {
            JsVal::Number(n) => *n,
            JsVal::Undefined if !global => 0.0,
            _ => return None,
        };
        let entry = self.reg(n)?;
        let i = self.plan.scalars.len();
        self.plan.scalars.push(Scalar {
            name,
            env,
            global,
            entry,
            current: entry,
            writable,
        });
        Some(i)
    }
    fn assign(&mut self, i: usize, mut src: Reg) -> Option<Reg> {
        if !self.plan.scalars[i].writable {
            return None;
        }
        // Avoid a parallel-copy hazard at the back edge (e.g. a=b; b=t).
        if self.plan.scalars.iter().any(|v| v.entry == src) {
            let dest = self.reg(0.)?;
            self.emit(Op::Copy(src, dest))?;
            src = dest;
        }
        self.plan.scalars[i].current = src;
        Some(src)
    }
    fn inline_num(
        &mut self,
        code: &crate::fastnum::NumCode,
        args: &[Reg],
        stack: &mut Vec<Reg>,
        depth: usize,
    ) -> Option<()> {
        if depth > 10 || stack.len() > 48 {
            return None;
        }
        use crate::fastnum::NumOp;
        for op in &code.ops {
            match op {
                NumOp::Const(v) => stack.push(self.const_reg(*v)?),
                NumOp::Param(i) => stack.push(*args.get(*i as usize)?),
                NumOp::Unary(JsUnaryOp::Plus) => {}
                NumOp::Unary(op) => {
                    let a = stack.pop()?;
                    let d = self.unary(*op, a)?;
                    stack.push(d);
                }
                NumOp::Bin(op) => {
                    let r = stack.pop()?;
                    let l = stack.pop()?;
                    let d = self.binary(*op, l, r)?;
                    stack.push(d);
                }
                NumOp::Call(idx) => {
                    let callee = code.callees.get(*idx as usize)?;
                    let n = callee.arity;
                    if stack.len() < n {
                        return None;
                    }
                    let start = stack.len() - n;
                    let cargs: Vec<Reg> = stack.drain(start..).collect();
                    self.inline_num(callee, &cargs, stack, depth + 1)?;
                }
            }
        }
        Some(())
    }
    fn resolve_function(&self, name: &str) -> Option<ObjId> {
        if self.catch_params.iter().any(|(n, _)| n == name)
            || self.plan.closures.iter().any(|v| v.name == name)
        {
            return None;
        }
        let base = self.frames.last().map_or(self.env, |f| f.closure);
        resolve_fn_object(&*self.rt, base, name)
    }
    fn fast_function(&self, name: &str) -> Option<crate::fastnum::NumCode> {
        let id = self.resolve_function(name)?;
        let obj = &self.rt.heap[id.0];
        let ObjectKind::Function(JsFunction::User { ast, closure, .. }) = &obj.kind else {
            return None;
        };
        compile_fast_function(&*self.rt, *closure, ast, 0)
    }
    fn sequence(&mut self, object: &'a JsExpr) -> Option<usize> {
        let id = match object {
            JsExpr::Ident(name) => {
                let (_, &JsVal::Object(id), _, _) = self.binding(name)? else {
                    return None;
                };
                id
            }
            JsExpr::Member(m) if !m.optional && matches!(m.object, JsExpr::This) => {
                self.plan.inputs = None;
                let tid = self.this_obj?;
                let parent = &self.rt.heap[tid.0];
                if !matches!(&parent.kind, ObjectKind::Ordinary | ObjectKind::Array(_)) {
                    return None;
                }
                let prop = parent.props.get(&m.prop)?;
                if prop.accessor {
                    return None;
                }
                let JsVal::Object(id) = prop.value else {
                    return None;
                };
                id
            }
            _ => return None,
        };
        let n = self.sequence_for(id)?;
        let mut clear = false;
        if let Some(inputs) = &mut self.plan.inputs
            && let JsExpr::Ident(name) = object
        {
            match inputs.names.iter_mut().find(|(seq, _)| *seq == n) {
                Some((_, existing)) => {
                    if *existing != name.as_str() {
                        // Two different names currently denote the same object.
                        clear = true;
                    }
                }
                None => inputs.names.push((n, name.as_str())),
            }
        }
        if clear {
            self.plan.inputs = None;
        }
        Some(n)
    }

    fn sequence_for(&mut self, id: ObjId) -> Option<usize> {
        if let Some(n) = self.plan.arrays.iter().position(|s| s.id == Some(id)) {
            return Some(n);
        }
        {
            let o = &self.rt.heap[id.0];
            let normalize = match &o.kind {
                ObjectKind::Array(a) => {
                    let sp = o.sparse_len() as usize;
                    sp > 0
                        && sp <= 8192
                        && a.len() < sp
                        && o.props.len() < 64
                        && !o.props.keys().any(|k| array::index(k).is_some())
                }
                _ => false,
            };
            if normalize {
                let obj = &mut self.rt.heap[id.0];
                let sp = obj.sparse_len() as usize;
                let start = {
                    let ObjectKind::Array(a) = &mut obj.kind else {
                        unreachable!()
                    };
                    let start = a.len();
                    a.resize(sp, JsVal::Undefined);
                    start
                };
                if start < sp {
                    let holes = obj.array_holes_mut();
                    for h in start..sp {
                        if let Err(at) = holes.binary_search(&h) {
                            holes.insert(at, h);
                        }
                    }
                }
                obj.set_sparse_len(0);
            }
        }
        let rt = &*self.rt;
        let o = &rt.heap[id.0];
        let (elements, length, writable) = match &o.kind {
            ObjectKind::Array(a)
                if o.sparse_len() == 0
                    && o.props.len() < 64
                    && !o.props.keys().any(|k| array::index(k).is_some()) =>
            {
                let writable = !o.frozen_elements
                    && (!a.is_empty() || !o.length_readonly)
                    && (!a.is_empty() && !o.has_holes() || self.can_create_elements(id));
                (Elements::Dense(id), a.len(), writable)
            }

            // A dense, read-only view of ordinary objects with exactly
            // 0..len as own keys. No getters, host objects or inherited
            // properties are observed. There are no calls or callbacks in
            // this plan and every write to this object must deoptimize.
            ObjectKind::Ordinary
                if id != rt.global_obj
                    && rt.frames.proxies.is_empty()
                    && (1..=4096).contains(&o.props.len())
                    && o.props.capacity() <= 8192 =>
            {
                let n = o.props.len();
                self.plan.inspected = self.plan.inspected.checked_add(n)?;
                if self.plan.inspected > 8192 {
                    return None;
                }
                let mut data = vec![0.; n];
                for (k, prop) in &o.props {
                    if prop.accessor {
                        return None;
                    }
                    let JsVal::Number(v) = prop.value else {
                        return None;
                    };
                    *data.get_mut(array::index(k)?)? = v;
                }
                (Elements::Properties(data), n, false)
            }
            ObjectKind::TypedArray { .. } => {
                let (kind, data, offset, len) = rt.typed_info(id)?;
                if data.is_shared() || kind.is_big() || rt.buffer_limits(&data).detached {
                    return None;
                }
                let rc = data.local_rc()?.clone();
                let slot = self
                    .plan
                    .buffers
                    .iter()
                    .position(|existing| Rc::ptr_eq(existing, &rc))
                    .unwrap_or_else(|| {
                        let i = self.plan.buffers.len();
                        self.plan.buffers.push(rc);
                        self.plan.buffer_written.push(false);
                        i
                    });
                let writable = !rt.immutable(&data);
                (Elements::Typed(kind, data, offset, slot), len, writable)
            }
            _ => return None,
        };
        let index = self.plan.arrays.len();
        let growable = match elements {
            Elements::Dense(_) => length == 0,
            _ => false,
        };
        self.plan.arrays.push(Sequence {
            id: Some(id),
            elements,
            length,
            writable,
            growable,
        });
        Some(index)
    }
    fn length(&mut self, object: &'a JsExpr) -> Option<Reg> {
        if let Some(text) = self.str_const(object) {
            self.plan.inputs = None;
            return self.const_reg(text.utf16_len() as f64);
        }
        let n = self.sequence(object)?;
        let reg = self.reg(self.checked_length(n)? as f64)?;
        if let Some(inputs) = &mut self.plan.inputs {
            inputs.lengths.push((n, reg));
        }
        Some(reg)
    }

    fn checked_length(&self, n: usize) -> Option<usize> {
        let array = &self.plan.arrays[n];
        let rt = &*self.rt;
        if array.growable || matches!(array.elements, Elements::Properties(_)) {
            return None;
        }
        if let Elements::Typed(_, _, _, _) = array.elements {
            // "length" can be shadowed or replaced on a typed array. Only
            // the original built-in getter is free of observable JS effects.
            let obj = &rt.heap[array.id?.0];
            if obj.props.contains_key("length") {
                return None;
            }
            let mut proto = obj.proto();
            let mut depth = 0usize;
            while proto != Some(rt.typed_array_proto) {
                let id = proto?;
                let p = &rt.heap[id.0];
                if p.props.contains_key("length") || !matches!(p.kind, ObjectKind::Ordinary) {
                    return None;
                }
                proto = p.proto();
                depth += 1;
                if depth > 16 {
                    return None;
                }
            }
            let getter = rt.heap[rt.typed_array_proto.0]
                .props
                .get("length")?
                .getter()?;
            if !matches!(rt.heap[getter.0].kind,ObjectKind::Function(JsFunction::Native{func,..})
                if std::ptr::fn_addr_eq(func,binary::typed_length as NativeFn))
            {
                return None;
            }
        }
        Some(array.length)
    }
    fn read(&mut self, n: usize, i: Reg) -> Option<Reg> {
        // A fixed bit set records only earlier writes to the same storage.
        const {
            assert!(MAX_STORES <= u8::BITS as usize);
        }
        let mut mask = 0u8;
        for (j, s) in self.plan.stores.iter().enumerate() {
            if self.plan.arrays[s.sequence].aliases(&self.plan.arrays[n]) {
                mask |= 1 << j;
            }
        }
        let result = self.reg(0.)?;
        self.emit(if mask == 0 {
            Op::Read(n, i, result)
        } else {
            Op::Forward(n, i, result, mask)
        })?;
        Some(result)
    }
    fn str_const(&self, x: &JsExpr) -> Option<crate::value::JsString> {
        match x {
            JsExpr::Str(s) => Some(s.clone()),
            JsExpr::Ident(name) if self.plan.append.as_ref().is_some_and(|a| a.name == name) => None,
            JsExpr::Ident(name) => match self.binding(name)?.1 {
                JsVal::Str(s) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn intrinsic(&self, object: ObjId, name: &str, expected: NativeFn) -> Option<()> {
        let slot = self.rt.heap[object.0].props.get(name)?;
        if slot.accessor {
            return None;
        }
        let JsVal::Object(method) = slot.value else { return None };
        matches!(self.rt.heap[method.0].kind, ObjectKind::Function(JsFunction::Native { func, .. })
            if std::ptr::fn_addr_eq(func, expected)).then_some(())
    }

    fn append_target(&mut self, body: &'a JsStmt) -> Option<&'a JsExpr> {
        let stmt = match body {
            JsStmt::Block(list) if list.len() == 1 => &list[0],
            _ => body,
        };
        let JsStmt::Expr(JsExpr::Assign { op, target, value, .. }) = stmt else { return None };
        let JsExpr::Ident(name) = &**target else { return None };
        let expr = match op {
            JsAssignOp::Add => &**value,
            JsAssignOp::Assign => {
                let JsExpr::Binary(JsBinOp::Add, left, right) = &**value else { return None };
                if !matches!(&**left, JsExpr::Ident(n) if n == name) { return None; }
                &**right
            }
            _ => return None,
        };
        let (env, JsVal::Str(text), global, true) = self.binding(name)? else { return None };
        if global && !matches!(&self.rt.heap[self.rt.global_obj.0].props.get(name)?.value,
            JsVal::Str(other) if text == other)
        {
            return None;
        }
        self.plan.append = Some(Append {
            name, env, global, original: text.clone(), unit: 0, suffix: Vec::new(),
        });
        Some(expr)
    }

    fn append_unit(&mut self, expr: &'a JsExpr) -> Option<Reg> {
        match expr {
            JsExpr::Index { object, index, optional: false, .. } => self.character_code(object, index, 0),
            JsExpr::Call(call) if !call.optional => {
                let JsExpr::Member(m) = &call.callee else { return None };
                if m.optional { return None; }
                let [ArrayElem::Single(index)] = &*call.args else { return None };
                match m.prop.as_str() {
                    "charAt" => {
                        self.intrinsic(self.rt.string_proto, &m.prop, strings::char_at_method)?;
                        self.character_code(&m.object, index, 0)
                    }
                    "fromCharCode" => {
                        let JsExpr::Ident(name) = &m.object else { return None };
                        let JsVal::Object(ctor) = *self.binding(name)?.1 else { return None };
                        if !matches!(self.rt.heap[ctor.0].kind, ObjectKind::Function(JsFunction::Native { .. })) {
                            return None;
                        }
                        self.intrinsic(ctor, &m.prop, strings::from_char_code)?;
                        self.number(index, 0)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn character_code(&mut self, receiver: &JsExpr, index: &'a JsExpr, d: usize) -> Option<Reg> {
        let text = self.str_const(receiver)?;
        let length = text.utf16_len();
        let elements = if text.ascii_len().is_some() {
            Elements::Ascii(text)
        } else {
            // Bound the cost of converting non-ASCII UTF-8 even if a later
            // expression makes us abandon this plan before the first read.
            self.plan.inspected = self.plan.inspected.checked_add(length)?;
            if self.plan.inspected > 8192 {
                return None;
            }
            Elements::Utf16(text.units().collect())
        };
        let at = self.number(index, d + 1)?;
        let sequence = self.plan.arrays.len();
        self.plan.arrays.push(Sequence {
            id: None,
            elements,
            length,
            writable: false,
            growable: false,
        });
        // A fractional, negative or out-of-range index exits before stores
        // are committed. The interpreter replays it with JS coercion/NaN.
        self.read(sequence, at)
    }
    fn bool_const(&mut self, x: &'a JsExpr, d: usize) -> Option<bool> {
        self.enter(d)?;
        match x {
            JsExpr::Bool(v) => Some(*v),
            JsExpr::Unary(JsUnaryOp::Not, v) => Some(!self.bool_const(v, d + 1)?),
            JsExpr::Binary(op @ (JsBinOp::Eq | JsBinOp::StrictEq | JsBinOp::Ne | JsBinOp::StrictNe), l, r) => {
                let a = self.str_const(l)?;
                let b = self.str_const(r)?;
                let eq = a == b;
                Some(match op {
                    JsBinOp::Eq | JsBinOp::StrictEq => eq,
                    _ => !eq,
                })
            }
            _ => None,
        }
    }
    fn number(&mut self, x: &'a JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Number(n) => self.const_reg(*n),
            JsExpr::Ident(name) => {
                if let Some(l) = self.loop_locals.iter().rev().find(|l| l.name == name.as_str()) {
                    return Some(l.reg);
                }
                if let Some((_, reg)) = self.catch_params.iter().rev().find(|(n, _)| n == name.as_str()) {
                    return Some(*reg);
                }
                let s = self.scalar(name)?;
                Some(self.plan.scalars[s].current)
            }
            JsExpr::Unary(op @ (JsUnaryOp::Minus | JsUnaryOp::BitNot | JsUnaryOp::Plus), v) => {
                let n = self.number(v, d + 1)?;
                if *op == JsUnaryOp::Plus {
                    Some(n)
                } else {
                    self.unary(*op, n)
                }
            }
            JsExpr::Ternary(cond, a, b) => {
                self.plan.inputs = None;
                if self.bool_const(cond, d + 1)? {
                    self.number(a, d + 1)
                } else {
                    self.number(b, d + 1)
                }
            }
            JsExpr::Binary(op, l, r)
                if matches!(
                    op,
                    JsBinOp::Add
                        | JsBinOp::Sub
                        | JsBinOp::Div
                        | JsBinOp::Mul
                        | JsBinOp::Rem
                        | JsBinOp::Pow
                        | JsBinOp::Shl
                        | JsBinOp::Shr
                        | JsBinOp::UShr
                        | JsBinOp::BitAnd
                        | JsBinOp::BitOr
                        | JsBinOp::BitXor
                ) =>
            {
                let a = self.number(l, d + 1)?;
                let b = self.number(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Call(call) if !call.optional => {
                let args = &call.args;
                if matches!(call.callee, JsExpr::Index { .. }) {
                    return self.table_call(call, d);
                }
                if let JsExpr::Member(m) = &call.callee
                    && !m.optional
                    && m.prop == "charCodeAt"
                    && let [ArrayElem::Single(index)] = &**args
                {
                    self.plan.inputs = None;
                    self.intrinsic(self.rt.string_proto, &m.prop, strings::char_code_at)?;
                    return self.character_code(&m.object, index, d);
                }
                if let JsExpr::Member(m) = &call.callee
                    && !m.optional
                {
                    return self.method_call(m, args, d);
                }
                self.plan.inputs = None;
                let JsExpr::Ident(name) = &call.callee else {
                    return None;
                };
                if let Some(vi) = self
                    .plan
                    .closures
                    .iter()
                    .position(|v| v.name == name.as_str())
                {
                    if !args.is_empty() {
                        return None;
                    }
                    return self.virtual_call(vi, d + 1);
                }
                if args.len() > 8 || !args.iter().all(|a| matches!(a, ArrayElem::Single(_))) {
                    return None;
                }
                if let Some(code) = self.fast_function(name) {
                    if args.len() != code.arity {
                        return None;
                    }
                    let mut regs = Vec::with_capacity(args.len());
                    for a in args {
                        let ArrayElem::Single(e) = a else {
                            return None;
                        };
                        regs.push(self.number(e, d + 1)?);
                    }
                    let mut stack = Vec::new();
                    self.inline_num(&code, &regs, &mut stack, 0)?;
                    return (stack.len() == 1).then_some(stack[0]);
                }
                let fnid = self.resolve_function(name)?;
                let mut regs = Vec::with_capacity(args.len());
                for a in args {
                    let ArrayElem::Single(e) = a else {
                        return None;
                    };
                    regs.push(self.number(e, d + 1)?);
                }
                let result = self.inline_call(fnid, &regs, None, d + 1)?;
                self.trim_trailing_jump();
                Some(result)
            }
            JsExpr::Member(m) if !m.optional && m.prop == "length" => self.length(&m.object),
            JsExpr::Member(m) if !m.optional => self.main_field_read(&m.object, &m.prop),
            JsExpr::Index {
                object,
                index,
                optional: false,
                ..
            } => {
                let seq = self.sequence(object)?;
                let key = self.number(index, d + 1)?;
                self.read(seq, key)
            }
            _ => None,
        }
    }
    fn test(&mut self, x: &'a JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        use JsBinOp::*;
        match x {
            JsExpr::Binary(op @ (Eq | StrictEq | Ne | StrictNe), l, r)
                if let (Some(a), Some(b)) = (self.str_const(l), self.str_const(r)) =>
            {
                self.plan.inputs = None;
                let eq = a == b;
                let value = match op {
                    Eq | StrictEq => eq,
                    _ => !eq,
                };
                self.reg(f64::from(value))
            }
            JsExpr::Binary(op @ (Eq | StrictEq | Ne | StrictNe | Le | Lt | Ge | Gt), l, r) => {
                let a = self.number(l, d + 1)?;
                let b = self.number(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Binary(op @ (And | Or), l, r) => {
                // Both predicates must be pure, so speculative evaluation
                // may only cause a safe exit to the ordinary interpreter.
                let a = self.test(l, d + 1)?;
                let b = self.test(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Unary(JsUnaryOp::Not, v) => {
                let n = self.test(v, d + 1)?;
                self.unary(JsUnaryOp::Not, n)
            }
            JsExpr::Bool(v) => self.reg(f64::from(*v)),
            _ => self.number(x, d + 1),
        }
    }
    fn expression(&mut self, x: &'a JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                if let JsExpr::Member(m) = &**target {
                    if m.optional {
                        return None;
                    }
                    return self.main_field_update(m, *delta, *prefix, d);
                }
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                if let Some(l) = self.loop_locals.iter().rev().find(|l| l.name == name.as_str()) {
                    let reg = l.reg;
                    if !l.writable {
                        return None;
                    }
                    let by = self.const_reg(*delta)?;
                    let next = self.binary(JsBinOp::Add, reg, by)?;
                    self.emit(Op::Copy(next, reg))?;
                    return Some(if *prefix { next } else { reg });
                }
                if self.catch_params.iter().any(|(n, _)| n == name.as_str()) {
                    return None;
                }
                let s = self.scalar(name)?;
                let original = self.plan.scalars[s].current;
                let by = self.reg(*delta)?;
                let next = self.binary(JsBinOp::Add, original, by)?;
                self.assign(s, next)?;
                Some(if *prefix { next } else { original })
            }
            JsExpr::Assign {
                op, target, value, ..
            } => {
                let op = match op {
                    JsAssignOp::Assign => None,
                    op => Some(op.arithmetic()?),
                };
                match &**target {
                    JsExpr::Member(m) if !m.optional => {
                        self.main_field_assign(m, op, value, d + 1)
                    }
                    JsExpr::Ident(name) => {
                        if let Some(l) = self.loop_locals.iter().rev().find(|l| l.name == name.as_str()) {
                            let reg = l.reg;
                            if !l.writable {
                                return None;
                            }
                            let val = self.number(value, d + 1)?;
                            let val = match op {
                                Some(op) => {
                                    self.emit(Op::Arithmetic(op, reg, val, reg))?;
                                    reg
                                }
                                None => {
                                    if val != reg {
                                        self.emit(Op::Copy(val, reg))?;
                                    }
                                    val
                                }
                            };
                            return Some(val);
                        }
                        if self.catch_params.iter().any(|(n, _)| n == name.as_str()) {
                            return None;
                        }
                        let s = if op.is_none() {
                            self.var_scalar(name)?
                        } else {
                            self.scalar(name)?
                        };
                        let original = self.plan.scalars[s].current;
                        let val = self.number(value, d + 1)?;
                        let val = if let Some(op) = op {
                            self.binary(op, original, val)?
                        } else {
                            val
                        };
                        self.assign(s, val)
                    }
                    JsExpr::Index {
                        object,
                        index,
                        optional: false,
                        ..
                    } => {
                        let seq = self.sequence(object)?;
                        if let Some(id) = self.plan.arrays[seq].id
                            && self.frozen.contains(&id)
                        {
                            return None;
                        }
                        if !self.plan.arrays[seq].writable || self.plan.stores.len() == MAX_STORES {
                            return None;
                        }
                        let key = self.number(index, d + 1)?;
                        let val = self.number(value, d + 1)?;
                        let value = if let Some(op) = op {
                            let current = self.read(seq, key)?;
                            self.binary(op, current, val)?
                        } else {
                            self.emit(Op::CheckIndex(seq, key))?;
                            val
                        };
                        // A method call compiled inside the value may have
                        // frozen this receiver array as a read-only snapshot.
                        if let Some(id) = self.plan.arrays[seq].id
                            && self.frozen.contains(&id)
                        {
                            return None;
                        }
                        if let Elements::Typed(_, _, _, slot) = self.plan.arrays[seq].elements {
                            self.plan.buffer_written[slot] = true;
                        }
                        self.plan.stores.to_mut().push(Store {
                            sequence: seq,
                            index: key,
                            value,
                        });
                        Some(value)
                    }
                    _ => None,
                }
            }
            JsExpr::Sequence(items) => {
                let mut last = None;
                for item in items {
                    last = Some(self.expression(item, d + 1)?)
                }
                last
            }
            _ => self.number(x, d + 1),
        }
    }
    fn statement(&mut self, s: &'a JsStmt, d: usize) -> Option<()> {
        self.enter(d)?;
        match s {
            JsStmt::Block(list) => {
                for st in list {
                    if self.try_ctx.last().is_some_and(|c| c.dead) {
                        break;
                    }
                    self.statement(st, d + 1)?
                }
            }
            JsStmt::Expr(x) => {
                let value = self.expression(x, d + 1)?;
                if let Some(target) = self.inner_completion {
                    if value != target {
                        self.emit(Op::Copy(value, target))?;
                    }
                    self.plan.completion = Completion::Number(target);
                } else {
                    self.plan.completion = Completion::Number(value);
                }
            }
            JsStmt::VarDecl { kind, decls } => {
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return None;
                    };
                    if let Some(vi) = self
                        .plan
                        .closures
                        .iter()
                        .position(|v| v.name == name.as_str())
                    {
                        self.declare_virtual_closure(vi, s, init.as_ref(), d + 1)?;
                        continue;
                    }
                    if *kind != VarKind::Var {
                        return None;
                    }
                    if self.catch_params.iter().any(|(n, _)| n == name.as_str()) {
                        return None;
                    }
                    if let Some(init) = init {
                        let scalar = self.var_scalar(name.as_str())?;
                        let value = self.expression(init, d + 1)?;
                        self.assign(scalar, value)?;
                    }
                }
                self.plan.completion = Completion::Undefined;
            }
            JsStmt::Empty => {}
            JsStmt::If(if_stmt)
                if if_stmt.else_branch.is_none()
                    && !self.try_ctx.is_empty()
                    && single_throw(&if_stmt.then_branch).is_some() =>
            {
                let exc = self.try_ctx.last()?.exc_reg;
                let entry = self.try_ctx.last()?.entry_scalars.clone();
                for (i, s) in self.plan.scalars.iter().enumerate() {
                    let at = entry.get(i).copied().unwrap_or(s.entry);
                    if s.current != at {
                        return None;
                    }
                }
                let cond = self.test(&if_stmt.cond, d + 1)?;
                let jfalse = self.emit_jump_if_false(cond)?;
                let expr = single_throw(&if_stmt.then_branch)?;
                let value = self.number(expr, d + 1)?;
                if value != exc {
                    self.emit(Op::Copy(value, exc))?;
                }
                let jump = self.emit_jump()?;
                self.try_ctx.last_mut()?.throws.push(jump);
                self.patch_jump(jfalse)?;
                self.plan.completion = Completion::Undefined;
            }
            JsStmt::Throw(expr) if !self.try_ctx.is_empty() => {
                let exc = self.try_ctx.last()?.exc_reg;
                let entry = self.try_ctx.last()?.entry_scalars.clone();
                for (i, s) in self.plan.scalars.iter().enumerate() {
                    let at = entry.get(i).copied().unwrap_or(s.entry);
                    if s.current != at {
                        return None;
                    }
                }
                let value = self.number(expr, d + 1)?;
                if value != exc {
                    self.emit(Op::Copy(value, exc))?;
                }
                let jump = self.emit_jump()?;
                let ctx = self.try_ctx.last_mut()?;
                ctx.throws.push(jump);
                ctx.dead = true;
            }
            JsStmt::If(if_stmt) if if_stmt.else_branch.is_none() => {
                // A rarely taken branch may contain arbitrary calls or a
                // break. Commit nothing and let the full VM take it.
                let predicate = self.test(&if_stmt.cond, d + 1)?;
                self.emit(Op::SideExit(predicate))?;
                self.plan.completion = Completion::Undefined;
            }
            JsStmt::Try(t) if t.finally_block.is_none() => {
                if stmt_has_throw(&t.try_block) {
                    self.compile_try_catch(t, d + 1)?;
                } else {
                    self.plan.completion = Completion::Empty;
                    for st in &t.try_block {
                        self.statement(st, d + 1)?;
                    }
                    if matches!(self.plan.completion, Completion::Empty) {
                        self.plan.completion = Completion::Undefined;
                    }
                }
            }
            JsStmt::For(f) => self.compile_nested_for(f, d + 1)?,
            _ => return None,
        }
        Some(())
    }

    fn compile_try_catch(&mut self, t: &'a TryStmt, d: usize) -> Option<()> {
        if !self.try_ctx.is_empty() || !self.frames.is_empty() {
            return None;
        }
        let catch_block = t.catch_block.as_deref()?;
        let catch_name: Option<String> = match &t.catch_param {
            None => None,
            Some(p) => match &**p {
                BindingPattern::Ident(name) => Some(name.clone()),
                _ => return None,
            },
        };
        self.enter(d)?;
        self.plan.inputs = None;
        let store_base = self.plan.stores.len();
        let nscalars = self.plan.scalars.len();
        let entry_scalars: Vec<Reg> = self.plan.scalars.iter().map(|s| s.current).collect();
        let exc_reg = self.reg(0.0)?;
        let mut merges = Vec::with_capacity(nscalars);
        for i in 0..nscalars {
            let init = self.plan.regs[self.plan.scalars[i].entry as usize];
            merges.push(self.reg(init)?);
        }
        let comp_merge = self.reg(0.0)?;
        self.plan.completion = Completion::Empty;
        self.try_ctx.push(TryCtx {
            exc_reg,
            entry_scalars: entry_scalars.clone(),
            throws: Vec::new(),
            dead: false,
        });
        let try_result = (|| -> Option<()> {
            for st in &t.try_block {
                if self.try_ctx.last()?.dead {
                    break;
                }
                self.statement(st, d + 1)?;
            }
            Some(())
        })();
        let ctx = self.try_ctx.pop()?;
        try_result?;
        if self.plan.stores.len() != store_base {
            return None;
        }
        let try_dead = ctx.dead;
        let try_scalars: Vec<Reg> = self.plan.scalars.iter().map(|s| s.current).collect();
        for i in nscalars..try_scalars.len() {
            let init = self.plan.regs[self.plan.scalars[i].entry as usize];
            merges.push(self.reg(init)?);
        }
        let try_completion = self.plan.completion;
        let try_jump = if try_dead {
            None
        } else {
            let Completion::Number(r) = try_completion else {
                return None;
            };
            if r != comp_merge {
                self.emit(Op::Copy(r, comp_merge))?;
            }
            for i in 0..try_scalars.len() {
                if try_scalars[i] != merges[i] {
                    self.emit(Op::Copy(try_scalars[i], merges[i]))?;
                }
            }
            Some(self.emit_jump()?)
        };
        let catch_target = self.here();
        for at in ctx.throws {
            self.patch_jump_to(at, catch_target)?;
        }
        for i in 0..self.plan.scalars.len() {
            let at = if i < entry_scalars.len() {
                entry_scalars[i]
            } else {
                self.plan.scalars[i].entry
            };
            self.plan.scalars[i].current = at;
        }
        if let Some(name) = &catch_name {
            self.catch_params.push((name.clone(), exc_reg));
        }
        self.plan.completion = Completion::Empty;
        let catch_result = (|| -> Option<()> {
            for st in catch_block {
                self.statement(st, d + 1)?;
            }
            Some(())
        })();
        if catch_name.is_some() {
            self.catch_params.pop();
        }
        catch_result?;
        if self.plan.stores.len() != store_base {
            return None;
        }
        let catch_scalars: Vec<Reg> = self.plan.scalars.iter().map(|s| s.current).collect();
        let try_len = try_scalars.len();
        for i in try_len..catch_scalars.len() {
            let init = self.plan.regs[self.plan.scalars[i].entry as usize];
            merges.push(self.reg(init)?);
        }
        let catch_completion = self.plan.completion;
        let Completion::Number(cr) = catch_completion else {
            return None;
        };
        if cr != comp_merge {
            self.emit(Op::Copy(cr, comp_merge))?;
        }
        for i in 0..catch_scalars.len() {
            if catch_scalars[i] != merges[i] {
                self.emit(Op::Copy(catch_scalars[i], merges[i]))?;
            }
        }
        // Scalars first seen in catch were not known when the successful try
        // path emitted its copies; refresh their merges from the entry
        // register on that path so later statements never see a stale value.
        let refresh = try_jump.is_some() && catch_scalars.len() > try_len;
        let skip_refresh = if refresh { Some(self.emit_jump()?) } else { None };
        let refresh_target = self.here();
        if refresh {
            for i in try_len..catch_scalars.len() {
                let src = self.plan.scalars[i].entry;
                if src != merges[i] {
                    self.emit(Op::Copy(src, merges[i]))?;
                }
            }
        }
        let end_target = self.here();
        if let Some(j) = try_jump {
            let target = if refresh { refresh_target } else { end_target };
            self.patch_jump_to(j, target)?;
        }
        if let Some(j) = skip_refresh {
            self.patch_jump_to(j, end_target)?;
        }
        for i in 0..self.plan.scalars.len() {
            self.plan.scalars[i].current = merges[i];
        }
        self.plan.completion = Completion::Number(comp_merge);
        Some(())
    }
    fn here(&self) -> usize {
        self.plan.code.len()
    }
    fn emit_jump(&mut self) -> Option<usize> {
        let at = self.here();
        self.emit(Op::Jump(0))?;
        Some(at)
    }
    fn emit_jump_if_false(&mut self, cond: Reg) -> Option<usize> {
        let at = self.here();
        self.emit(Op::JumpIfFalse(cond, 0))?;
        Some(at)
    }
    fn patch_jump_to(&mut self, at: usize, to: usize) -> Option<()> {
        match self.plan.code.to_mut().get_mut(at)? {
            Op::Jump(t) | Op::JumpIfFalse(_, t) => {
                *t = to;
                Some(())
            }
            _ => None,
        }
    }
    fn patch_jump(&mut self, at: usize) -> Option<()> {
        let to = self.here();
        self.patch_jump_to(at, to)
    }
    fn local_pos(&self, name: &str) -> Option<usize> {
        self.frames
            .last()?
            .locals
            .iter()
            .position(|l| l.name == name)
    }
    fn local_reg(&self, name: &str) -> Option<Reg> {
        self.frames
            .last()?
            .locals
            .iter()
            .find(|l| l.name == name)?
            .current
    }
    fn receiver_objects(&mut self, id: ObjId) -> Option<Vec<ObjId>> {
        if !self.rt.frames.proxies.is_empty() {
            return None;
        }
        let o = &self.rt.heap[id.0];
        let ObjectKind::Array(a) = &o.kind else {
            return None;
        };
        if o.sparse_len() != 0
            || o.has_holes()
            || o.props.len() >= 64
            || o.props.keys().any(|k| array::index(k).is_some())
        {
            return None;
        }
        let n = a.len();
        if !(1..=8192).contains(&n) {
            return None;
        }
        let mut objs = Vec::with_capacity(n);
        for v in a.iter() {
            let JsVal::Object(oid) = v else {
                return None;
            };
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary) || obj.shape_id() == 0 {
                return None;
            }
            objs.push(oid);
        }
        self.plan.inspected = self.plan.inspected.checked_add(n)?;
        if self.plan.inspected > 8192 {
            return None;
        }
        Some(objs)
    }
    fn method_branches(&self, objs: &[ObjId], prop: &str) -> Option<(Vec<Branch>, Vec<f64>)> {
        let mut branches: Vec<Branch> = Vec::new();
        let mut classes = Vec::with_capacity(objs.len());
        for &oid in objs {
            let obj = &self.rt.heap[oid.0];
            let shape = obj.shape_id();
            if shape == 0 {
                return None;
            }
            let proto = obj.proto();
            let fnid = lookup_method_user(&self.rt, oid, prop)?;
            let class = match branches
                .iter()
                .position(|b| b.fnid == fnid && b.proto == proto && b.shape == shape)
            {
                Some(i) => i,
                None => {
                    if branches.len() == 8 {
                        return None;
                    }
                    branches.push(Branch { fnid, proto, shape });
                    branches.len() - 1
                }
            };
            classes.push(class as f64);
        }
        Some((branches, classes))
    }
    fn trim_trailing_jump(&mut self) {
        let len = self.plan.code.len();
        if len == 0 {
            return;
        }
        if let Op::Jump(target) = self.plan.code[len - 1]
            && target == len
            && !self.plan.code[..len - 1].iter().any(|op| match *op {
                Op::Jump(t) | Op::JumpIfFalse(_, t) => t == len - 1,
                _ => false,
            })
        {
            let code = self.plan.code.to_mut();
            code.pop();
            let end = code.len();
            for op in code.iter_mut() {
                if let Op::Jump(t) | Op::JumpIfFalse(_, t) = op
                    && *t == len
                {
                    *t = end;
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn emit_switch(
        &mut self,
        branches: &[Branch],
        lo: usize,
        hi: usize,
        cls: Reg,
        objs: &[ObjId],
        key: Reg,
        args: &[Reg],
        fields: std::rc::Rc<std::cell::RefCell<Vec<(String, usize)>>>,
        ret: Reg,
        ends: &mut Vec<usize>,
        d: usize,
    ) -> Option<()> {
        if hi - lo == 1 {
            let receiver = Receiver {
                index_reg: key,
                objs: objs.to_vec(),
                fields,
            };
            self.inline_call_with_ret(branches[lo].fnid, args, Some(receiver), d + 1, Some(ret))?;
            self.trim_trailing_jump();
            if lo + 1 != branches.len() {
                let j = self.emit_jump()?;
                ends.push(j);
            }
            return Some(());
        }
        let mid = (lo + hi) / 2;
        let mid_reg = self.const_reg(mid as f64)?;
        let cond = self.binary(JsBinOp::Lt, cls, mid_reg)?;
        let jf = self.emit_jump_if_false(cond)?;
        self.emit_switch(branches, lo, mid, cls, objs, key, args, fields.clone(), ret, ends, d)?;
        self.patch_jump(jf)?;
        self.emit_switch(branches, mid, hi, cls, objs, key, args, fields, ret, ends, d)
    }
    fn method_call(&mut self, m: &'a MemberExpr, args: &'a [ArrayElem], d: usize) -> Option<Reg> {
        if !self.frames.is_empty() {
            return None;
        }
        let JsExpr::Index {
            object,
            index,
            optional: false,
            ..
        } = &m.object
        else {
            return None;
        };
        let JsExpr::Ident(base) = &**object else {
            return None;
        };
        let (_, &JsVal::Object(array_id), _, _) = self.binding(base)? else {
            return None;
        };
        let objs = self.receiver_objects(array_id)?;
        if self
            .plan
            .stores
            .iter()
            .any(|st| self.plan.arrays[st.sequence].id == Some(array_id))
        {
            return None;
        }
        let key = self.number(index, d + 1)?;
        let (branches, classes) = self.method_branches(&objs, &m.prop)?;
        let guard_seq = self.plan.arrays.len();
        self.plan.arrays.push(Sequence {
            id: None,
            elements: Elements::Properties(vec![0.0; objs.len()]),
            length: objs.len(),
            writable: false,
            growable: false,
        });
        self.emit(Op::CheckIndex(guard_seq, key))?;
        let class_seq = if branches.len() > 1 {
            let seq = self.plan.arrays.len();
            self.plan.arrays.push(Sequence {
                id: None,
                elements: Elements::Properties(classes),
                length: objs.len(),
                writable: false,
                growable: false,
            });
            Some(seq)
        } else {
            None
        };
        if args.len() > 8 || !args.iter().all(|a| matches!(a, ArrayElem::Single(_))) {
            return None;
        }
        let mut regs = Vec::with_capacity(args.len());
        for a in args {
            let ArrayElem::Single(e) = a else {
                return None;
            };
            regs.push(self.number(e, d + 1)?);
        }
        self.frozen.push(array_id);
        let fields = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let result = if branches.len() == 1 {
            let receiver = Receiver {
                index_reg: key,
                objs: objs.clone(),
                fields: fields.clone(),
            };
            let result = self.inline_call(branches[0].fnid, &regs, Some(receiver), d + 1)?;
            self.trim_trailing_jump();
            result
        } else {
            let cls = self.read(class_seq?, key)?;
            let shared = self.reg(0.0)?;
            let mut ends = Vec::new();
            self.emit_switch(
                &branches,
                0,
                branches.len(),
                cls,
                &objs,
                key,
                &regs,
                fields.clone(),
                shared,
                &mut ends,
                d,
            )?;
            let end = self.here();
            for at in ends {
                self.patch_jump_to(at, end)?;
            }
            shared
        };
        self.plan.method_guards.push(MethodGuard {
            base: base.name.to_string(),
            method: m.prop.clone(),
            len: objs.len(),
            branches,
            guard_seq,
            class_seq,
            fields: fields.borrow().clone(),
        });
        Some(result)
    }
    fn this_field(&mut self, prop: &str) -> Option<Reg> {
        let (index_reg, objs, fields) = {
            let f = self.frames.last()?;
            let r = f.receiver.as_ref()?;
            (r.index_reg, r.objs.clone(), r.fields.clone())
        };
        let found = fields
            .borrow()
            .iter()
            .find(|(n, _)| n == prop)
            .map(|(_, seq)| *seq);
        if let Some(seq) = found {
            return self.read(seq, index_reg);
        }
        if objs.len() > 8192
            || self.plan.inspected.checked_add(objs.len())? > 8192
        {
            return None;
        }
        let mut vals = Vec::with_capacity(objs.len());
        for &oid in &objs {
            let o = &self.rt.heap[oid.0];
            if !matches!(o.kind, ObjectKind::Ordinary) {
                return None;
            }
            let slot = o.props.get(prop)?;
            if slot.accessor {
                return None;
            }
            let JsVal::Number(v) = slot.value else {
                return None;
            };
            vals.push(v);
        }
        self.plan.inspected += objs.len();
        let seq = self.plan.arrays.len();
        self.plan.arrays.push(Sequence {
            id: None,
            elements: Elements::Properties(vals),
            length: objs.len(),
            writable: false,
            growable: false,
        });
        fields.borrow_mut().push((prop.to_string(), seq));
        self.read(seq, index_reg)
    }
    fn closure_visible(&self, closure: EnvId) -> bool {
        let mut cur = Some(self.env);
        while let Some(id) = cur {
            if id == closure {
                return true;
            }
            cur = self.rt.envs[id.0].parent;
        }
        false
    }
    fn inline_call(
        &mut self,
        fnid: ObjId,
        args: &[Reg],
        receiver: Option<Receiver>,
        d: usize,
    ) -> Option<Reg> {
        self.inline_call_with_ret(fnid, args, receiver, d, None)
    }
    fn inline_call_with_ret(
        &mut self,
        fnid: ObjId,
        args: &[Reg],
        receiver: Option<Receiver>,
        d: usize,
        ret: Option<Reg>,
    ) -> Option<Reg> {
        if self.frames.len() >= 8 {
            return None;
        }
        let (ast, closure) = {
            let obj = &self.rt.heap[fnid.0];
            let ObjectKind::Function(JsFunction::User {
                ast,
                closure,
                extra,
            }) = &obj.kind
            else {
                return None;
            };
            if extra.is_some() {
                return None;
            }
            (ast.clone(), *closure)
        };
        if ast.constructor.is_some() || ast.is_async || ast.is_generator || ast.is_arrow {
            return None;
        }
        if !ast.simple_params || ast.params.len() != args.len() {
            return None;
        }
        if ast
            .source
            .as_ref()
            .is_none_or(|s| s.needs_arguments || s.needs_target || s.may_eval)
        {
            return None;
        }
        if !self.closure_visible(closure) {
            return None;
        }
        let mut locals = Vec::with_capacity(ast.params.len() + 4);
        let mut names: Vec<String> = Vec::new();
        for (i, p) in ast.params.iter().enumerate() {
            if p.is_rest || p.default.is_some() {
                return None;
            }
            let BindingPattern::Ident(name) = &p.pattern else {
                return None;
            };
            if names.iter().any(|n| n == name) {
                return None;
            }
            names.push(name.clone());
            locals.push(InlineLocal {
                name: name.clone(),
                current: Some(args[i]),
                writable: true,
                initialized: true,
            });
        }
        let mut decls = Vec::new();
        collect_local_decls(&ast.body, &mut decls, false)?;
        for (name, writable, lexical) in decls {
            if names.iter().any(|n| n == &name) {
                return None;
            }
            names.push(name.clone());
            locals.push(InlineLocal {
                name,
                current: None,
                writable,
                initialized: !lexical,
            });
        }
        let ret_reg = match ret {
            Some(r) => r,
            None => self.reg(0.0)?,
        };
        self.frames.push(InlineFrame {
            closure,
            locals,
            receiver,
            ret_reg,
            returns: Vec::new(),
            terminated: false,
        });
        let result = (|| -> Option<()> {
            for st in &ast.body {
                if self.frames.last()?.terminated {
                    break;
                }
                self.inline_stmt(st, d + 1)?;
            }
            if !self.frames.last()?.terminated {
                return None;
            }
            Some(())
        })();
        let frame = self.frames.pop()?;
        result?;
        for at in frame.returns {
            self.patch_jump(at)?;
        }
        Some(frame.ret_reg)
    }
    fn inline_bool_const(&self, x: &JsExpr, d: usize) -> Option<bool> {
        if d > 24 {
            return None;
        }
        match x {
            JsExpr::Bool(v) => Some(*v),
            JsExpr::Unary(JsUnaryOp::Not, v) => Some(!self.inline_bool_const(v, d + 1)?),
            JsExpr::Binary(
                op @ (JsBinOp::Eq | JsBinOp::StrictEq | JsBinOp::Ne | JsBinOp::StrictNe),
                l,
                r,
            ) => {
                let (JsExpr::Str(a), JsExpr::Str(b)) = (&**l, &**r) else {
                    return None;
                };
                let eq = a == b;
                Some(match op {
                    JsBinOp::Eq | JsBinOp::StrictEq => eq,
                    _ => !eq,
                })
            }
            _ => None,
        }
    }
    fn inline_number(&mut self, x: &JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Number(n) => self.const_reg(*n),
            JsExpr::Ident(name) => self.local_reg(name),
            JsExpr::Unary(
                op @ (JsUnaryOp::Minus | JsUnaryOp::BitNot | JsUnaryOp::Plus),
                v,
            ) => {
                let n = self.inline_number(v, d + 1)?;
                if *op == JsUnaryOp::Plus {
                    Some(n)
                } else {
                    self.unary(*op, n)
                }
            }
            JsExpr::Ternary(cond, a, b) => {
                if self.inline_bool_const(cond, d + 1)? {
                    self.inline_number(a, d + 1)
                } else {
                    self.inline_number(b, d + 1)
                }
            }
            JsExpr::Binary(op, l, r)
                if matches!(
                    op,
                    JsBinOp::Add
                        | JsBinOp::Sub
                        | JsBinOp::Div
                        | JsBinOp::Mul
                        | JsBinOp::Rem
                        | JsBinOp::Pow
                        | JsBinOp::Shl
                        | JsBinOp::Shr
                        | JsBinOp::UShr
                        | JsBinOp::BitAnd
                        | JsBinOp::BitOr
                        | JsBinOp::BitXor
                ) =>
            {
                let a = self.inline_number(l, d + 1)?;
                let b = self.inline_number(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Call(call) if !call.optional => {
                let args = &call.args;
                let JsExpr::Ident(name) = &call.callee else {
                    return None;
                };
                if args.len() > 8 || !args.iter().all(|a| matches!(a, ArrayElem::Single(_))) {
                    return None;
                }
                if self.local_pos(name).is_some() {
                    return None;
                }
                let base = self.frames.last()?.closure;
                let fnid = resolve_fn_object(&*self.rt, base, name)?;
                let mut regs = Vec::with_capacity(args.len());
                for a in args {
                    let ArrayElem::Single(e) = a else {
                        return None;
                    };
                    regs.push(self.inline_number(e, d + 1)?);
                }
                let result = self.inline_call(fnid, &regs, None, d + 1)?;
                self.trim_trailing_jump();
                Some(result)
            }
            JsExpr::Member(m) if !m.optional && matches!(m.object, JsExpr::This) => {
                self.this_field(&m.prop)
            }
            _ => None,
        }
    }
    fn inline_test(&mut self, x: &JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        use JsBinOp::*;
        match x {
            JsExpr::Binary(op @ (Eq | StrictEq | Ne | StrictNe), l, r)
                if let (JsExpr::Str(a), JsExpr::Str(b)) = (&**l, &**r) =>
            {
                let eq = a == b;
                self.reg(f64::from(match op {
                    Eq | StrictEq => eq,
                    _ => !eq,
                }))
            }
            JsExpr::Binary(op @ (Eq | StrictEq | Ne | StrictNe | Le | Lt | Ge | Gt), l, r) => {
                let a = self.inline_number(l, d + 1)?;
                let b = self.inline_number(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Binary(op @ (And | Or), l, r) => {
                let a = self.inline_test(l, d + 1)?;
                let b = self.inline_test(r, d + 1)?;
                self.binary(*op, a, b)
            }
            JsExpr::Unary(JsUnaryOp::Not, v) => {
                let n = self.inline_test(v, d + 1)?;
                self.unary(JsUnaryOp::Not, n)
            }
            JsExpr::Bool(v) => self.reg(f64::from(*v)),
            _ => self.inline_number(x, d + 1),
        }
    }
    fn inline_expression(&mut self, x: &JsExpr, d: usize) -> Option<Reg> {
        self.enter(d)?;
        match x {
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                let pos = self.local_pos(name)?;
                let original = self.local_reg(name)?;
                let l = self.frames.last()?.locals.get(pos)?;
                if !l.writable || !l.initialized {
                    return None;
                }
                let by = self.const_reg(*delta)?;
                let next = self.binary(JsBinOp::Add, original, by)?;
                self.frames.last_mut()?.locals.get_mut(pos)?.current = Some(next);
                Some(if *prefix { next } else { original })
            }
            JsExpr::Assign {
                op, target, value, ..
            } => {
                let op = match op {
                    JsAssignOp::Assign => None,
                    op => Some(op.arithmetic()?),
                };
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
                let pos = self.local_pos(name)?;
                let l = self.frames.last()?.locals.get(pos)?;
                if !l.writable || !l.initialized {
                    return None;
                }
                let original = if op.is_some() {
                    Some(self.local_reg(name)?)
                } else {
                    None
                };
                let val = self.inline_expression(value, d + 1)?;
                let val = if let Some(op) = op {
                    self.binary(op, original?, val)?
                } else {
                    val
                };
                self.frames.last_mut()?.locals.get_mut(pos)?.current = Some(val);
                Some(val)
            }
            JsExpr::Sequence(items) => {
                let mut last = None;
                for item in items {
                    last = Some(self.inline_expression(item, d + 1)?);
                }
                last
            }
            _ => self.inline_number(x, d + 1),
        }
    }
    fn inline_if(&mut self, if_stmt: &IfStmt, d: usize) -> Option<()> {
        let cond = self.inline_test(&if_stmt.cond, d + 1)?;
        let jfalse = self.emit_jump_if_false(cond)?;
        let n = self.frames.last()?.locals.len();
        let entry: Vec<Option<Reg>> = self
            .frames
            .last()?
            .locals
            .iter()
            .map(|l| l.current)
            .collect();
        let mut merges = Vec::with_capacity(n);
        for _ in 0..n {
            merges.push(self.reg(0.0)?);
        }
        self.inline_stmt(&if_stmt.then_branch, d + 1)?;
        let then_term = self.frames.last()?.terminated;
        let then_state: Vec<Option<Reg>> = self
            .frames
            .last()?
            .locals
            .iter()
            .map(|l| l.current)
            .collect();
        let mut jend = None;
        if !then_term {
            for (i, state) in then_state.iter().enumerate() {
                if let Some(r) = *state
                    && r != merges[i]
                {
                    self.emit(Op::Copy(r, merges[i]))?;
                }
            }
            jend = Some(self.emit_jump()?);
        }
        self.patch_jump(jfalse)?;
        {
            let f = self.frames.last_mut()?;
            for (l, e) in f.locals.iter_mut().zip(&entry) {
                l.current = *e;
            }
            f.terminated = false;
        }
        if let Some(eb) = &if_stmt.else_branch {
            self.inline_stmt(eb, d + 1)?;
        }
        let else_term = self.frames.last()?.terminated;
        let else_state: Vec<Option<Reg>> = self
            .frames
            .last()?
            .locals
            .iter()
            .map(|l| l.current)
            .collect();
        if !else_term {
            for (i, state) in else_state.iter().enumerate() {
                if let Some(r) = *state
                    && r != merges[i]
                {
                    self.emit(Op::Copy(r, merges[i]))?;
                }
            }
        }
        if let Some(at) = jend {
            self.patch_jump(at)?;
        }
        let f = self.frames.last_mut()?;
        if then_term && else_term {
            f.terminated = true;
        } else {
            f.terminated = false;
            let then_has = !then_term;
            let else_has = !else_term;
            for i in 0..n {
                let ok = (!then_has || then_state[i].is_some())
                    && (!else_has || else_state[i].is_some())
                    && (then_has || else_has);
                let any = then_state[i].is_some() || else_state[i].is_some();
                f.locals[i].current = if ok && any { Some(merges[i]) } else { None };
            }
        }
        Some(())
    }
    fn inline_stmt(&mut self, s: &JsStmt, d: usize) -> Option<()> {
        self.enter(d)?;
        if self.frames.last()?.terminated {
            return Some(());
        }
        match s {
            JsStmt::Empty | JsStmt::Strict => Some(()),
            JsStmt::Block(list) => {
                for st in list {
                    if self.frames.last()?.terminated {
                        break;
                    }
                    self.inline_stmt(st, d + 1)?;
                }
                Some(())
            }
            JsStmt::Expr(x) => {
                self.inline_expression(x, d + 1)?;
                Some(())
            }
            JsStmt::Return(opt) => {
                let Some(e) = opt else {
                    return None;
                };
                self.enter(d + 1)?;
                let ret = self.frames.last()?.ret_reg;
                if let JsExpr::Binary(op, l, r) = e
                    && matches!(
                        op,
                        JsBinOp::Add
                            | JsBinOp::Sub
                            | JsBinOp::Div
                            | JsBinOp::Mul
                            | JsBinOp::Rem
                            | JsBinOp::Pow
                            | JsBinOp::Shl
                            | JsBinOp::Shr
                            | JsBinOp::UShr
                            | JsBinOp::BitAnd
                            | JsBinOp::BitOr
                            | JsBinOp::BitXor
                    )
                {
                    let a = self.inline_number(l, d + 2)?;
                    let b = self.inline_number(r, d + 2)?;
                    self.emit(Op::Arithmetic(*op, a, b, ret))?;
                } else {
                    let value = self.inline_number(e, d + 1)?;
                    if value != ret {
                        self.emit(Op::Copy(value, ret))?;
                    }
                }
                let j = self.emit_jump()?;
                let f = self.frames.last_mut()?;
                f.returns.push(j);
                f.terminated = true;
                Some(())
            }
            JsStmt::VarDecl { kind, decls } => {
                match kind {
                    VarKind::Var | VarKind::Let | VarKind::Const => {}
                    _ => return None,
                }
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return None;
                    };
                    let pos = self.local_pos(name)?;
                    if let Some(init) = init {
                        let value = self.inline_expression(init, d + 1)?;
                        let f = self.frames.last_mut()?;
                        let l = f.locals.get_mut(pos)?;
                        if !l.writable && l.current.is_some() {
                            return None;
                        }
                        l.current = Some(value);
                        l.initialized = true;
                    } else {
                        self.frames.last_mut()?.locals.get_mut(pos)?.initialized = true;
                    }
                }
                Some(())
            }
            JsStmt::If(if_stmt) => self.inline_if(if_stmt, d + 1),
            _ => None,
        }
    }
}

