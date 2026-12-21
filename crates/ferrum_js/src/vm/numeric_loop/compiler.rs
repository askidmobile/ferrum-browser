//! Compile straight-line numeric code in SSA form. The execution plan
//! resolves all names and storage afresh, even on a template hit.
use super::*;
mod cache;
pub(crate) use cache::{Inputs, Template};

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
        };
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
        Some(p)
    }
}
struct Compiler<'r, 'a> {
    rt: &'r mut JsRuntime,
    env: EnvId,
    this_obj: Option<ObjId>,
    plan: &'r mut Plan<'a>,
    nodes: usize,
}

fn resolve_fn_object(rt: &JsRuntime, env: EnvId, name: &str) -> Option<ObjId> {
    let mut scope = Some(env);
    while let Some(id) = scope {
        let e = &rt.envs[id.0];
        if e.with_object || rt.modules.alias(id, name) {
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
    None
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
        let mut parent = receiver.proto;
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
            parent = p.proto;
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
    fn fast_function(&self, name: &str) -> Option<crate::fastnum::NumCode> {
        let (_, &JsVal::Object(id), _, _) = self.binding(name)? else {
            return None;
        };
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
        if let Some(inputs) = &mut self.plan.inputs
            && let JsExpr::Ident(name) = object
        {
            if n == inputs.names.len() {
                inputs.names.push(name.as_str());
            } else if inputs.names.get(n).copied() != Some(name.as_str()) {
                // Two different names currently denote the same object.
                self.plan.inputs = None;
            }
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
            let mut proto = obj.proto;
            let mut depth = 0usize;
            while proto != Some(rt.typed_array_proto) {
                let id = proto?;
                let p = &rt.heap[id.0];
                if p.props.contains_key("length") || !matches!(p.kind, ObjectKind::Ordinary) {
                    return None;
                }
                proto = p.proto;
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
                self.plan.inputs = None;
                let args = &call.args;
                if let JsExpr::Member(m) = &call.callee
                    && !m.optional
                    && m.prop == "charCodeAt"
                    && let [ArrayElem::Single(index)] = &**args
                {
                    self.intrinsic(self.rt.string_proto, &m.prop, strings::char_code_at)?;
                    return self.character_code(&m.object, index, d);
                }
                let JsExpr::Ident(name) = &call.callee else {
                    return None;
                };
                if args.len() > 8 || !args.iter().all(|a| matches!(a, ArrayElem::Single(_))) {
                    return None;
                }
                let code = self.fast_function(name)?;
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
                (stack.len() == 1).then_some(stack[0])
            }
            JsExpr::Member(m) if !m.optional && m.prop == "length" => self.length(&m.object),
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
                let JsExpr::Ident(name) = &**target else {
                    return None;
                };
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
                    JsExpr::Ident(name) => {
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
                    self.statement(st, d + 1)?
                }
            }
            JsStmt::Expr(x) => {
                self.plan.completion = Completion::Number(self.expression(x, d + 1)?)
            }
            JsStmt::VarDecl {
                kind: VarKind::Var,
                decls,
            } => {
                for (pat, init) in decls {
                    let BindingPattern::Ident(name) = pat else {
                        return None;
                    };
                    if let Some(init) = init {
                        let s = self.var_scalar(name.as_str())?;
                        let value = self.expression(init, d + 1)?;
                        self.assign(s, value)?;
                    }
                }
                self.plan.completion = Completion::Undefined;
            }
            JsStmt::Empty => {}
            JsStmt::If(if_stmt) if if_stmt.else_branch.is_none() => {
                // A rarely taken branch may contain arbitrary calls or a
                // break. Commit nothing and let the full VM take it.
                let predicate = self.test(&if_stmt.cond, d + 1)?;
                self.emit(Op::SideExit(predicate))?;
                self.plan.completion = Completion::Undefined;
            }
            _ => return None,
        }
        Some(())
    }
}
