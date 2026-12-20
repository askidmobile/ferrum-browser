//! Stackless continuations for generators and async functions. Only functions
//! that can suspend take this path. Ordinary expressions still use the VM's
//! main interpreter. Temporary values live in the function environment so GC
//! sees them even while an HTTP response or another promise is outstanding.
use super::*;
mod delegate;
mod loops;
mod optional;
mod pattern;
use pattern::suspends_pattern;
pub(super) mod generator;
use delegate::Delegation;
use loops::{Items, Resume};

type Flow = Result<StmtFlow, JsVal>;
enum Pause {
    Yield,
    Delegate,
    Await,
}
enum Test {
    Falsy,
    Truthy,
    Present,
    Nullish,
    Defined,
}
enum Op {
    Exec(JsStmt),
    Pattern(Box<pattern::Pattern>),
    Lexical(BindingPattern),
    Store(String, JsExpr),
    StoreCallee(String, String, JsExpr),
    Pause(Pause, String, JsExpr),
    Jump(usize),
    Branch(Test, JsExpr, usize),
    PushScope,
    PushClassScope(String, Option<String>),
    BindPrivateNames(Vec<String>),
    BlockFunction(Arc<FunctionAst>),
    WithObject(JsExpr),
    PopScope,
    Enter(Handler),
    Leave,
    Items(JsExpr, bool, bool),
    NextItem(BindingPattern, Option<VarKind>, usize),
    Invoke(String, JsExpr, JsExpr, Vec<ArrayElem>, u32),
}
#[derive(Clone)]
enum Handler {
    Pattern,
    Resources { asynchronous:bool },
    Try {
        catch: Option<(usize, Option<BindingPattern>)>,
        finally: Option<usize>,
        end: usize,
    },
    Loop {
        label: Option<String>,
        step: Option<usize>,
        end: usize,
        accepts_break: bool,
    },
}
#[derive(Default)]
struct Compiler {
    ops: Vec<Op>,
    serial: usize,
    too_deep: bool,
    async_generator: bool,
}
impl Compiler {
    // Identifier containing NUL cannot collide with a JavaScript binding.
    fn temp(&mut self) -> String {
        self.serial += 1;
        format!("\0{}", self.serial)
    }
    fn emit(&mut self, op: Op) -> usize {
        let i = self.ops.len();
        self.ops.push(op);
        i
    }
    fn patch(&mut self, i: usize) {
        let to = self.ops.len();
        match &mut self.ops[i] {
            Op::Branch(_, _, target) | Op::Jump(target) | Op::NextItem(_, _, target) => {
                *target = to
            }
            _ => unreachable!(),
        }
    }
    fn store(&mut self, expr: JsExpr) -> JsExpr {
        let key = self.temp();
        self.emit(Op::Store(key.clone(), expr));
        JsExpr::Ident(key.into())
    }
    fn capture(&mut self, expr: JsExpr) -> JsExpr {
        let e = self.expr(expr);
        self.store(e)
    }
    fn capture_decorators(&mut self, decorators: &mut [Decorator]) {
        for decorator in decorators {
            let expr = std::mem::replace(&mut decorator.expr, JsExpr::Undefined);
            if suspends(&expr) {
                let (value, receiver) = self.reference(expr);
                decorator.expr = self.store(value);
                decorator.receiver = Some(receiver);
            } else {
                // Resolving an identifier through a with environment may
                // produce a receiver. Save both parts in a single lookup.
                let value = self.temp();
                let receiver = self.temp();
                self.emit(Op::StoreCallee(value.clone(), receiver.clone(), expr));
                decorator.expr = JsExpr::Ident(value.into());
                decorator.receiver = Some(JsExpr::Ident(receiver.into()));
            }
        }
    }
    fn args(&mut self, args: Vec<ArrayElem>) -> Vec<ArrayElem> {
        args.into_iter()
            .map(|arg| match arg {
                ArrayElem::Single(v) => ArrayElem::Single(self.capture(v)),
                ArrayElem::Spread(v) => ArrayElem::Spread(self.capture(v)),
                ArrayElem::Hole => ArrayElem::Hole,
            })
            .collect()
    }
    fn reference(&mut self, mut expr: JsExpr) -> (JsExpr, JsExpr) {
        match &mut expr {
            JsExpr::Member(m) => {
                let is_super = matches!(m.object, JsExpr::Super);
                let obj = std::mem::replace(&mut m.object, JsExpr::Undefined);
                let prop = std::mem::take(&mut m.prop);
                let optional = m.optional;
                let pos = m.pos;
                let receiver = if is_super {
                    JsExpr::Super
                } else {
                    self.capture(obj)
                };
                (
                    JsExpr::Member(Box::new(MemberExpr {
                        object: receiver.clone(),
                        prop,
                        optional,
                        pos,
                        ic: MemberIc::new(),
                    })),
                    if is_super { JsExpr::This } else { receiver },
                )
            }
            JsExpr::Index {
                object,
                index,
                optional,
                pos,
            } => {
                let is_super = matches!(**object, JsExpr::Super);
                let obj = std::mem::replace(&mut **object, JsExpr::Undefined);
                let idx = std::mem::replace(&mut **index, JsExpr::Undefined);
                let optional = *optional;
                let pos = *pos;
                let receiver = if is_super {
                    JsExpr::Super
                } else {
                    self.capture(obj)
                };
                let index = self.capture(idx);
                (
                    JsExpr::Index {
                        object: Box::new(receiver.clone()),
                        index: Box::new(index),
                        optional,
                        pos,
                    },
                    if is_super { JsExpr::This } else { receiver },
                )
            }
            JsExpr::OptionalChain(inner) => {
                let inner = std::mem::replace(&mut **inner, JsExpr::Undefined);
                self.optional(inner, false)
            }
            _ => (self.expr(expr), JsExpr::Undefined),
        }
    }
    fn expr(&mut self, mut expr: JsExpr) -> JsExpr {
        use JsExpr::*;
        if ferrum_platform::stack_is_low() {
            self.too_deep = true;
            return Undefined;
        }
        if !suspends(&expr) {
            return expr;
        }
        match &mut expr {
            Yield(value, delegate) => {
                let value = std::mem::replace(&mut **value, Undefined);
                let delegate = *delegate;
                self.suspend(
                    if delegate {
                        Pause::Delegate
                    } else {
                        Pause::Yield
                    },
                    value,
                )
            }
            Await(value) => {
                let value = std::mem::replace(&mut **value, Undefined);
                self.suspend(Pause::Await, value)
            }
            PrivateIn(p) => {
                let name = std::mem::take(&mut p.0);
                let rhs = std::mem::replace(&mut p.1, Undefined);
                PrivateIn(Box::new((name, self.expr(rhs))))
            }
            Member(m) => {
                let object = std::mem::replace(&mut m.object, Undefined);
                let prop = std::mem::take(&mut m.prop);
                let optional = m.optional;
                let pos = m.pos;
                Member(Box::new(MemberExpr {
                    object: self.expr(object),
                    prop,
                    optional,
                    pos,
                    ic: MemberIc::new(),
                }))
            }
            Index {
                object,
                index,
                optional,
                pos,
            } => {
                let is_super = matches!(**object, Super);
                let obj = std::mem::replace(&mut **object, Undefined);
                let idx = std::mem::replace(&mut **index, Undefined);
                let optional = *optional;
                let pos = *pos;
                Index {
                    object: Box::new(if is_super { obj } else { self.capture(obj) }),
                    index: Box::new(self.expr(idx)),
                    optional,
                    pos,
                }
            }
            Unary(op, v) => {
                let op = *op;
                let v = std::mem::replace(&mut **v, Undefined);
                Unary(op, Box::new(self.expr(v)))
            }
            Delete(v) => {
                if let OptionalChain(chain) = v.as_mut() {
                    let inner = std::mem::replace(chain.as_mut(), Undefined);
                    self.optional(inner, true).0
                } else {
                    let inner = std::mem::replace(v.as_mut(), Undefined);
                    Delete(Box::new(self.expr(inner)))
                }
            }
            OptionalChain(v) => {
                let v = std::mem::replace(&mut **v, Undefined);
                self.optional(v, false).0
            }
            Update {
                target,
                delta,
                prefix,
            } => {
                let target = std::mem::replace(&mut **target, Undefined);
                let delta = *delta;
                let prefix = *prefix;
                Update {
                    target: Box::new(self.expr(target)),
                    delta,
                    prefix,
                }
            }
            Binary(op, l, r) if matches!(op, JsBinOp::And | JsBinOp::Or | JsBinOp::Nullish) => {
                let op = *op;
                let l = std::mem::replace(&mut **l, Undefined);
                let r = std::mem::replace(&mut **r, Undefined);
                let key = self.temp();
                let left = self.expr(l);
                self.emit(Op::Store(key.clone(), left));
                let test = match op {
                    JsBinOp::And => Test::Falsy,
                    JsBinOp::Or => Test::Truthy,
                    _ => Test::Present,
                };
                let branch = self.emit(Op::Branch(test, Ident(key.clone().into()), 0));
                let right = self.expr(r);
                self.emit(Op::Store(key.clone(), right));
                self.patch(branch);
                Ident(key.into())
            }
            Binary(op, l, r) => {
                let op = *op;
                let l = std::mem::replace(&mut **l, Undefined);
                let r = std::mem::replace(&mut **r, Undefined);
                Binary(op, Box::new(self.capture(l)), Box::new(self.expr(r)))
            }
            Ternary(cond, a, b) => {
                let key = self.temp();
                let mut cur_cond = std::mem::replace(&mut **cond, Undefined);
                let mut cur_a = std::mem::replace(&mut **a, Undefined);
                let mut cur_b = std::mem::replace(&mut **b, Undefined);
                let mut dones = Vec::new();
                loop {
                    let cond = self.expr(cur_cond);
                    let branch = self.emit(Op::Branch(Test::Falsy, cond, 0));
                    let yes = self.expr(cur_a);
                    self.emit(Op::Store(key.clone(), yes));
                    dones.push(self.emit(Op::Jump(0)));
                    self.patch(branch);
                    if let Ternary(c2, a2, b2) = &mut cur_b {
                        cur_cond = std::mem::replace(&mut **c2, Undefined);
                        cur_a = std::mem::replace(&mut **a2, Undefined);
                        cur_b = std::mem::replace(&mut **b2, Undefined);
                        continue;
                    }
                    let no = self.expr(cur_b);
                    self.emit(Op::Store(key.clone(), no));
                    break;
                }
                for done in dones {
                    self.patch(done);
                }
                Ident(key.into())
            }
            Assign {
                op,
                target,
                value,
                infer_name,
                pos,
            } => {
                let op = *op;
                let infer_name = *infer_name;
                let pos = *pos;
                let target = std::mem::replace(&mut **target, Undefined);
                let value = std::mem::replace(&mut **value, Undefined);
                let (target, _) = self.reference(target);
                Assign {
                    op,
                    infer_name,
                    pos,
                    target: Box::new(target),
                    value: Box::new(self.expr(value)),
                }
            }
            DestructureAssign { pattern, value } if suspends_pattern(pattern) => {
                let pat = std::mem::replace(&mut **pattern, BindingPattern::Ident(String::new()));
                let val = std::mem::replace(&mut **value, Undefined);
                let value = self.capture(val);
                self.pattern(pat, None, value.clone());
                value
            }
            DestructureAssign { pattern, value } => {
                let pat = std::mem::replace(&mut **pattern, BindingPattern::Ident(String::new()));
                let val = std::mem::replace(&mut **value, Undefined);
                DestructureAssign {
                    pattern: Box::new(pat),
                    value: Box::new(self.expr(val)),
                }
            }
            Call(call) => {
                let optional = call.optional;
                let pos = call.pos;
                let callee = std::mem::replace(&mut call.callee, Undefined);
                let args = std::mem::take(&mut call.args);
                if !args.iter().any(suspends_arg) {
                    return Call(Box::new(CallExpr {
                        callee: self.expr(callee),
                        args,
                        optional,
                        pos,
                    }));
                }
                let (callee, receiver) = self.reference(callee);
                let callee = self.store(callee);
                let key = self.temp();
                let branch = if optional {
                    self.emit(Op::Store(key.clone(), Undefined));
                    let has = self.emit(Op::Branch(Test::Present, callee.clone(), 0));
                    let skip = self.emit(Op::Jump(0));
                    self.patch(has);
                    Some(skip)
                } else {
                    None
                };
                let args = self.args(args.into_vec());
                self.emit(Op::Invoke(key.clone(), callee, receiver, args, pos));
                if let Some(skip) = branch {
                    self.patch(skip);
                }
                Ident(key.into())
            }
            New(n) => {
                let pos = n.pos;
                let callee = std::mem::replace(&mut n.callee, Undefined);
                let args = std::mem::take(&mut n.args);
                New(Box::new(NewExpr {
                    callee: self.capture(callee),
                    args: self.args(args.into_vec()).into_boxed_slice(),
                    pos,
                }))
            }
            Sequence(values) => {
                let values = std::mem::take(values);
                let mut last = Undefined;
                for v in values {
                    last = self.capture(v);
                }
                last
            }
            Array(items) => {
                let items = std::mem::take(items);
                Array(self.args(items))
            }
            Class(class) => {
                self.capture_decorators(&mut class.decorators);
                // Class decorators use the outer scope. Heritage sees the
                // uninitialized class name. Only elements see private names.
                let key = self.temp();
                self.emit(Op::PushClassScope(key.clone(), class.name.clone()));
                class.suspended_scope = Some(key);
                if let Some(base) = &mut class.super_class {
                    **base = self.capture(std::mem::replace(base.as_mut(), Undefined));
                }
                if !class.private_names.is_empty() {
                    self.emit(Op::BindPrivateNames(std::mem::take(&mut class.private_names)));
                }
                // Decorators precede the corresponding computed key. Field
                // initializers execute later, outside this continuation.
                for e in &mut class.elements {
                    if let ClassElement::Field { decorators, .. }
                        | ClassElement::Method { decorators, .. } = e
                    {
                        self.capture_decorators(decorators);
                    }
                    if let ClassElement::Field {
                        key: ClassKey::Computed(k),
                        ..
                    }
                    | ClassElement::Method {
                        key: ClassKey::Computed(k),
                        ..
                    } = e
                    {
                        *k = self.capture(std::mem::replace(k, Undefined));
                    }
                }
                self.emit(Op::PopScope);
                expr
            }
            Object(properties) => {
                for p in properties.iter_mut() {
                    let v = match p {
                        PropDef::KeyVal { key, val, .. } => {
                            if let PropKey::Computed(k) = key {
                                *k = self.capture(std::mem::replace(k, Undefined));
                            }
                            val
                        }
                        PropDef::Spread(v) | PropDef::Prototype(v) => v,
                    };
                    if !matches!(v, Function(ast) if ast.is_method) {
                        *v = self.capture(std::mem::replace(v, Undefined));
                    }
                }
                expr
            }
            Template(tpl) => {
                let parts = std::mem::take(&mut tpl.parts);
                let exprs = std::mem::take(&mut tpl.exprs);
                Template(Box::new(TemplateExpr {
                    parts,
                    // Convert each substitution before starting the next one.
                    // An earlier toString can throw or mutate the following value.
                    exprs: exprs
                        .into_vec()
                        .into_iter()
                        .map(|v| {
                            let value = self.expr(v);
                            self.store(Template(Box::new(TemplateExpr {
                                parts: Box::new([JsString::from(""), JsString::from("")]),
                                exprs: Box::new([value]),
                            })))
                        })
                        .collect(),
                }))
            }
            TaggedTemplate(tt) => {
                let pos = tt.pos;
                let tag = std::mem::replace(&mut tt.tag, Undefined);
                let parts = Arc::clone(&tt.parts);
                let exprs = std::mem::take(&mut tt.exprs);
                TaggedTemplate(Box::new(TaggedTemplateExpr {
                    tag: self.expr(tag),
                    parts,
                    exprs: exprs
                        .into_vec()
                        .into_iter()
                        .map(|v| self.capture(v))
                        .collect(),
                    pos,
                }))
            }
            _ => expr,
        }
    }
    fn suspend(&mut self, kind: Pause, value: JsExpr) -> JsExpr {
        let value = self.expr(value);
        let key = self.temp();
        self.emit(Op::Pause(kind, key.clone(), value));
        JsExpr::Ident(key.into())
    }
    fn begin_resources(&mut self,kind:Option<VarKind>)->bool{
        if let Some(k)=kind && k.resource(){
            self.emit(Op::Enter(Handler::Resources{asynchronous:k==VarKind::AwaitUsing}));
            true
        }else{false}
    }
    fn list(&mut self, stmts: Vec<JsStmt>) {
        let mut kind=None;
        for stmt in &stmts {
            if let JsStmt::VarDecl{kind:k,..}=stmt && k.resource(){
                kind=Some(*k);
                if *k==VarKind::AwaitUsing {break;}
            }
        }
        let cleanup=self.begin_resources(kind);
        for st in stmts {
            self.stmt(st);
        }
        if cleanup {self.emit(Op::Leave);}
    }
    fn block(&mut self, stmts: Vec<JsStmt>) {
        self.emit(Op::PushScope);
        self.block_declarations(&stmts);
        self.list(stmts);
        self.emit(Op::PopScope);
    }
    fn block_declarations(&mut self, list: &[JsStmt]) {
        for st in list {
            match st {
                JsStmt::FuncDecl(f) => {
                    self.emit(Op::BlockFunction(f.clone()));
                }
                JsStmt::ClassDecl(c) => {
                    self.emit(Op::Lexical(BindingPattern::Ident(c.name.clone())));
                }
                JsStmt::VarDecl {
                    kind: VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing,
                    decls,
                } => {
                    for (pat, _) in decls {
                        self.emit(Op::Lexical(pat.clone()));
                    }
                }
                _ => {}
            }
        }
    }
    fn stmt(&mut self, mut st: JsStmt) {
        use JsStmt::*;
        if ferrum_platform::stack_is_low() {
            self.too_deep = true;
            return;
        }
        match &mut st {
            Block(list) => self.block(std::mem::take(list)),
            ClassDecl(c) => {
                let name = std::mem::take(&mut c.name);
                let expr = self.expr(std::mem::replace(&mut c.expr, JsExpr::Undefined));
                self.emit(Op::Exec(ClassDecl(Box::new(ClassDeclStmt { name, expr }))));
            }
            With(w) => {
                let e = self.expr(std::mem::replace(&mut w.0, JsExpr::Undefined));
                let body = std::mem::replace(&mut w.1, Empty);
                self.emit(Op::WithObject(e));
                self.stmt(body);
                self.emit(Op::PopScope);
            }
            Expr(e) => {
                let v = self.expr(std::mem::replace(e, JsExpr::Undefined));
                self.emit(Op::Exec(Expr(v)));
            }
            Throw(e) => {
                let v = self.expr(std::mem::replace(e, JsExpr::Undefined));
                self.emit(Op::Exec(Throw(v)));
            }
            Return(e) => {
                let v = e.take().map(|x| {
                    if self.async_generator {
                        self.suspend(Pause::Await, x)
                    } else {
                        self.expr(x)
                    }
                });
                self.emit(Op::Exec(Return(v)));
            }
            VarDecl { kind, decls } => {
                let kind = *kind;
                for (pat, init) in std::mem::take(decls) {
                    let v = init.map(|x| self.expr(x));
                    if suspends_pattern(&pat) {
                        let item = self.store(v.unwrap_or(JsExpr::Undefined));
                        self.pattern(pat, Some(kind), item);
                        continue;
                    }
                    self.emit(Op::Exec(VarDecl {
                        kind,
                        decls: vec![(pat, v)],
                    }));
                }
            }
            If(if_stmt) => {
                let mut cur_cond = std::mem::replace(&mut if_stmt.cond, JsExpr::Undefined);
                let mut cur_then = std::mem::replace(&mut if_stmt.then_branch, Empty);
                let mut cur_else = if_stmt.else_branch.take();
                let mut jumps = Vec::new();
                loop {
                    let c = self.expr(cur_cond);
                    let branch = self.emit(Op::Branch(Test::Falsy, c, 0));
                    self.stmt(cur_then);
                    if let Some(mut alt) = cur_else {
                        jumps.push(self.emit(Op::Jump(0)));
                        self.patch(branch);
                        if let If(if2) = &mut alt {
                            cur_cond = std::mem::replace(&mut if2.cond, JsExpr::Undefined);
                            cur_then = std::mem::replace(&mut if2.then_branch, Empty);
                            cur_else = if2.else_branch.take();
                            continue;
                        }
                        self.stmt(alt);
                    } else {
                        self.patch(branch);
                    }
                    break;
                }
                for j in jumps {
                    self.patch(j);
                }
            }
            Try(tr) => {
                let try_block = std::mem::take(&mut tr.try_block);
                let catch_param = tr.catch_param.take();
                let catch_block = tr.catch_block.take();
                let finally_block = tr.finally_block.take();
                let entry = self.emit(Op::Jump(0));
                self.block(try_block);
                self.emit(Op::Leave);
                let catch = catch_block.map(|stmts| {
                    let start = self.ops.len();
                    let parameter = catch_param.map(|pat| {
                        if !suspends_pattern(&pat) {
                            return *pat;
                        }
                        let temp = self.temp();
                        self.emit(Op::Lexical((*pat).clone()));
                        self.pattern(*pat, Some(VarKind::Let), JsExpr::Ident(temp.clone().into()));
                        BindingPattern::Ident(temp)
                    });
                    self.block(stmts);
                    self.emit(Op::Leave);
                    (start, parameter)
                });
                let finally = finally_block.map(|stmts| {
                    let start = self.ops.len();
                    self.block(stmts);
                    self.emit(Op::Leave);
                    start
                });
                self.ops[entry] = Op::Enter(Handler::Try {
                    catch,
                    finally,
                    end: self.ops.len(),
                });
            }
            While(w) => {
                let label = w.label.take();
                let cond = std::mem::replace(&mut w.cond, JsExpr::Undefined);
                let body = std::mem::replace(&mut w.body, Empty);
                self.loop_body(label, None, Some(cond), None, body, false)
            }
            DoWhile(d) => {
                let label = d.label.take();
                let cond = std::mem::replace(&mut d.cond, JsExpr::Undefined);
                let body = std::mem::replace(&mut d.body, Empty);
                self.loop_body(label, None, Some(cond), None, body, true)
            }
            For(f) => {
                let label = f.label.take();
                let init = f.init.take();
                let cond = f.cond.take();
                let step = f.step.take();
                let body = std::mem::replace(&mut f.body, Empty);
                self.loop_body(label, init, cond, step, body, false)
            }
            ForInOf(f) => {
                let label = f.label.take();
                let is_of = f.is_of;
                let is_await = f.is_await;
                let var_kind = f.var_kind;
                let pattern = std::mem::replace(&mut f.pattern, BindingPattern::Ident(String::new()));
                let iterable = std::mem::replace(&mut f.iterable, JsExpr::Undefined);
                let body = std::mem::replace(&mut f.body, Empty);
                let lexical = matches!(var_kind, Some(VarKind::Let | VarKind::Const | VarKind::Using | VarKind::AwaitUsing));
                let items = if lexical {
                    self.emit(Op::PushScope);
                    self.emit(Op::Lexical(pattern.clone()));
                    let value = self.capture(iterable);
                    self.emit(Op::PopScope);
                    value
                } else {
                    self.expr(iterable)
                };
                let entry = self.emit(Op::Jump(0));
                self.emit(Op::Items(items, is_of, is_await));
                let step = self.emit(Op::PushScope);
                if lexical {
                    self.emit(Op::Lexical(pattern.clone()));
                }
                let done = if suspends_pattern(&pattern) {
                    let key = self.temp();
                    let instruction = self.emit(Op::NextItem(
                        BindingPattern::Ident(key.clone()),
                        Some(VarKind::Let),
                        0,
                    ));
                    self.pattern(pattern, var_kind, JsExpr::Ident(key.into()));
                    instruction
                } else {
                    self.emit(Op::NextItem(pattern, var_kind, 0))
                };
                // Each for-of binding owns a distinct stack, disposed before
                // the next iteration and before closing the outer iterator.
                let cleanup=self.begin_resources(var_kind);
                self.stmt(body);
                if cleanup { self.emit(Op::Leave); }
                self.emit(Op::PopScope);
                self.emit(Op::Jump(step));
                self.patch(done);
                self.emit(Op::Leave);
                self.ops[entry] = Op::Enter(Handler::Loop {
                    label,
                    step: Some(step),
                    end: self.ops.len(),
                    accepts_break: true,
                });
            }
            Labeled(label, stmt) => {
                let label = std::mem::take(label);
                let stmt = std::mem::replace(&mut **stmt, Empty);
                let entry = self.emit(Op::Jump(0));
                self.stmt(stmt);
                self.emit(Op::Leave);
                self.ops[entry] = Op::Enter(Handler::Loop {
                    label: Some(label),
                    step: None,
                    end: self.ops.len(),
                    accepts_break: false,
                });
            }
            Switch(sw) => {
                let discriminant = std::mem::replace(&mut sw.discriminant, JsExpr::Undefined);
                let cases = std::mem::take(&mut sw.cases);
                let disc = self.capture(discriminant);
                let entry = self.emit(Op::Jump(0));
                self.emit(Op::PushScope);
                for (_, list) in &cases {
                    self.block_declarations(list)
                }
                let mut branches = Vec::new();
                for (test, _) in &cases {
                    branches.push(test.as_ref().map(|test| {
                        let test = self.expr(test.clone());
                        let matches = JsExpr::Binary(
                            JsBinOp::StrictEq,
                            Box::new(disc.clone()),
                            Box::new(test),
                        );
                        self.emit(Op::Branch(Test::Truthy, matches, 0))
                    }));
                }
                let default = self.emit(Op::Jump(0));
                let mut has_default = false;
                for ((_, stmts), branch) in cases.into_iter().zip(branches) {
                    if let Some(b) = branch {
                        self.patch(b);
                    } else {
                        has_default = true;
                        self.patch(default);
                    }
                    self.list(stmts);
                }
                if !has_default {
                    self.patch(default);
                }
                self.emit(Op::Leave);
                self.ops[entry] = Op::Enter(Handler::Loop {
                    label: None,
                    step: None,
                    end: self.ops.len(),
                    accepts_break: true,
                });
            }
            _ => {
                self.emit(Op::Exec(st));
            }
        }
    }
    fn loop_body(
        &mut self,
        label: Option<String>,
        init: Option<JsStmt>,
        cond: Option<JsExpr>,
        step: Option<JsExpr>,
        body: JsStmt,
        is_do: bool,
    ) {
        self.emit(Op::PushScope);
        let cleanup=self.begin_resources(match init.as_ref(){
            Some(JsStmt::VarDecl{kind,..})=>Some(*kind),
            _=>None,
        });
        if let Some(init) = init {
            self.block_declarations(std::slice::from_ref(&init));
            self.stmt(init);
        }
        let entry = self.emit(Op::Jump(0));
        let start = self.ops.len();
        let mut cond = cond;
        let test = if !is_do {
            cond.take().map(|e| {
                let v = self.expr(e);
                self.emit(Op::Branch(Test::Falsy, v, 0))
            })
        } else {
            None
        };
        self.stmt(body);
        let step_ip = self.ops.len();
        if let Some(step) = step {
            self.stmt(JsStmt::Expr(step));
        }
        if let Some(expr) = cond {
            let val = self.expr(expr);
            self.emit(Op::Branch(Test::Truthy, val, start));
        } else {
            self.emit(Op::Jump(start));
        }
        if let Some(i) = test {
            self.patch(i);
        }
        self.emit(Op::Leave);
        self.ops[entry] = Op::Enter(Handler::Loop {
            label,
            step: Some(step_ip),
            end: self.ops.len(),
            accepts_break: true,
        });
        if cleanup {self.emit(Op::Leave);}
        self.emit(Op::PopScope);
    }
}

fn suspends_arg(arg: &ArrayElem) -> bool {
    match arg {
        ArrayElem::Single(v) | ArrayElem::Spread(v) => suspends(v),
        ArrayElem::Hole => false,
    }
}
fn suspends(root: &JsExpr) -> bool {
    use JsExpr::*;
    let mut stack = vec![root];
    while let Some(expr) = stack.pop() {
        match expr {
            Yield(..) | Await(_) => return true,
            Member(m) => stack.push(&m.object),
            PrivateIn(p) => stack.push(&p.1),
            Unary(_, e)
            | Delete(e)
            | OptionalChain(e)
            | Update { target: e, .. } => stack.push(e),
            DestructureAssign { pattern, value } => {
                if suspends_pattern(pattern) {
                    return true;
                }
                stack.push(value);
            }
            Index {
                object: l,
                index: r,
                ..
            }
            | Binary(_, l, r)
            | Assign {
                target: l,
                value: r,
                ..
            } => {
                stack.push(r);
                stack.push(l);
            }
            Ternary(a, b, c) => {
                stack.push(c);
                stack.push(b);
                stack.push(a);
            }
            Call(c) => {
                for a in &c.args {
                    if let ArrayElem::Single(v) | ArrayElem::Spread(v) = a {
                        stack.push(v);
                    }
                }
                stack.push(&c.callee);
            }
            New(n) => {
                for a in &n.args {
                    if let ArrayElem::Single(v) | ArrayElem::Spread(v) = a {
                        stack.push(v);
                    }
                }
                stack.push(&n.callee);
            }
            Array(args) => {
                for a in args {
                    if let ArrayElem::Single(v) | ArrayElem::Spread(v) = a {
                        stack.push(v);
                    }
                }
            }
            Sequence(v) => stack.extend(v.iter()),
            Template(tpl) => stack.extend(tpl.exprs.iter()),
            TaggedTemplate(tt) => {
                stack.extend(tt.exprs.iter());
                stack.push(&tt.tag);
            }
            Class(class) => {
                stack.extend(class.decorators.iter().map(|d| &d.expr));
                if let Some(sc) = class.super_class.as_deref() {
                    stack.push(sc);
                }
                for e in &class.elements {
                    if let ClassElement::Field { decorators, .. }
                        | ClassElement::Method { decorators, .. } = e
                    {
                        stack.extend(decorators.iter().map(|d| &d.expr));
                    }
                    if let ClassElement::Field {
                        key: ClassKey::Computed(k),
                        ..
                    }
                    | ClassElement::Method {
                        key: ClassKey::Computed(k),
                        ..
                    } = e
                    {
                        stack.push(k);
                    }
                }
            }
            Object(props) => {
                for p in props {
                    match p {
                        PropDef::KeyVal { key, val, .. } => {
                            if let PropKey::Computed(k) = key {
                                stack.push(k);
                            }
                            stack.push(val);
                        }
                        PropDef::Spread(e) | PropDef::Prototype(e) => stack.push(e),
                    }
                }
            }
            _ => {}
        }
    }
    false
}

struct Frame {
    env: EnvId,
    handler: Handler,
    saved: Option<Flow>,
    items: Option<Items>,
    in_body: bool,
}
#[derive(Clone)]
pub(crate) struct CompiledCoroutine(Arc<[Op]>);

impl std::fmt::Debug for CompiledCoroutine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledCoroutine")
            .field("ops", &self.0.len())
            .finish()
    }
}

pub(super) struct Execution {
    code: Arc<[Op]>,
    pc: usize,
    root: EnvId,
    env: EnvId,
    this: JsVal,
    func: Option<ObjId>,
    origin: Option<Arc<ScriptOrigin>>,
    start_pos: u32,
    frames: Vec<Frame>,
    resume_key: Option<String>,
    waiting: Option<ObjId>,
    delegate: Option<Delegation>,
    pending: Option<Resume>,
    awaiting_yield: bool,
    disposing:bool,
    reply: Option<JsVal>,
    generator: bool,
    asynchronous: bool,
}
enum Stop {
    Yield(JsVal),
    Forward(JsVal),
    Await(JsVal),
    AwaitReady(ObjId),
    Finish(Result<JsVal, JsVal>),
}
#[derive(Clone)]
enum Input {
    Next(JsVal),
    Throw(JsVal),
    Return(JsVal),
}

impl Execution {
    pub(super) fn trace(&self, mut object: impl FnMut(ObjId), mut env: impl FnMut(EnvId)) {
        env(self.env);
        env(self.root);
        if let Some(id) = self.func {
            object(id);
        }
        if let JsVal::Object(id) = self.this {
            object(id);
        }
        if let Some(id) = self.waiting {
            object(id);
        }
        if let Some(state) = &self.delegate {
            state.cursor.trace(&mut object);
        }
        if let Some(Resume::Closing(
            Ok(StmtFlow::Return(JsVal::Object(id))) | Err(JsVal::Object(id)),
        )) = &self.pending
        {
            object(*id);
        }
        if let Some(JsVal::Object(id)) = self.reply {
            object(id);
        }
        for frame in &self.frames {
            if let Some(items) = &frame.items {
                items.trace(&mut object);
            }
            env(frame.env);
            if let Some(Ok(StmtFlow::Return(JsVal::Object(id))) | Err(JsVal::Object(id))) =
                &frame.saved
            {
                object(*id);
            }
        }
    }

    // Unwind lexical scopes without losing an outstanding return/throw when a
    // finally block itself yields. A completion in finally overrides the old one.
    fn unwind(&mut self, rt: &mut JsRuntime, mut flow: Flow) -> Option<Stop> {
        while let Some(mut frame) = self.frames.pop() {
            self.env = frame.env;
            if frame.in_body && !matches!(&flow, Ok(StmtFlow::Empty|StmtFlow::Normal(_))) {
                let continuing = matches!((&flow,&frame.handler),
                    (Ok(StmtFlow::Continue(l,_)), Handler::Loop{label,step:Some(_),..})
                    if l.is_none() || l==label);
                if !continuing {
                    match frame.items.take() {
                        Some(Items::Sync(mut iterator)) => flow = iterator.finish(rt, flow),
                        Some(Items::Async(mut cursor)) => match cursor.call(rt, "return", &[]) {
                            Ok(Some(value)) => {
                                frame.in_body = false;
                                self.frames.push(frame);
                                self.pending = Some(Resume::Closing(flow));
                                return Some(Stop::Await(value));
                            }
                            Err(error) if flow.is_ok() => flow = Err(error),
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            match &mut frame.handler {
                Handler::Pattern => continue,
                Handler::Resources { .. } => {
                    if let Some(id)=rt.envs[self.env.0].resources {
                        if let Err(error)=&flow { disposal::fail(rt,id,error.clone()); }
                        if let Some(saved)=frame.saved.take(){flow=saved;}
                        match disposal::advance(rt,id) {
                            disposal::Step::Await(promise)=>{
                                frame.saved=Some(flow);
                                self.frames.push(frame);
                                self.disposing=true;
                                return Some(Stop::AwaitReady(promise));
                            }
                            disposal::Step::Done(result)=>{
                                rt.envs[self.env.0].resources=None;
                                if let Err(error)=result{flow=Err(error);}
                            }
                        }
                    }
                    if matches!(flow, Ok(StmtFlow::Empty|StmtFlow::Normal(_))) {
                        return None;
                    }
                }
                Handler::Loop {
                    label,
                    step,
                    end,
                    accepts_break,
                } => match &flow {
                    Ok(StmtFlow::Empty|StmtFlow::Normal(_)) => {
                        self.pc = *end;
                        return None;
                    }
                    Ok(StmtFlow::Break(l,_))
                        if (l.is_none() && *accepts_break) || (l.is_some() && l == label) =>
                    {
                        self.pc = *end;
                        return None;
                    }
                    Ok(StmtFlow::Continue(l,_)) if step.is_some() && (l.is_none() || l == label) => {
                        self.pc = step.unwrap();
                        self.frames.push(frame);
                        return None;
                    }
                    _ => {}
                },
                Handler::Try {
                    catch,
                    finally,
                    end,
                } => {
                    if let Some(saved) = frame.saved.take() {
                        if matches!(flow, Ok(StmtFlow::Empty|StmtFlow::Normal(_))) {
                            flow = saved;
                        }
                    } else {
                        if let Err(e) = &flow
                            && let Some((pos, pat)) = catch.take()
                        {
                            self.env = rt.alloc_env(Some(frame.env), false);
                            rt.retain_scope(self.env);
                            let bind = if let Some(pattern) = pat {
                                rt.envs[self.env.0].catch_parameter = true;
                                rt.predeclare(&pattern, self.env);
                                rt.bind_pattern(
                                    self.env,
                                    &pattern,
                                    e.clone(),
                                    Some(VarKind::Let),
                                    &self.this,
                                )
                            } else {
                                Ok(())
                            };
                            if let Err(e) = bind {
                                flow = Err(e);
                                self.env = frame.env;
                            } else {
                                self.pc = pos;
                                self.frames.push(frame);
                                return None;
                            }
                        }
                        if let Some(pos) = finally.take() {
                            frame.saved = Some(flow);
                            self.pc = pos;
                            self.frames.push(frame);
                            return None;
                        }
                    }
                    if matches!(flow, Ok(StmtFlow::Empty|StmtFlow::Normal(_))) {
                        self.pc = *end;
                        return None;
                    }
                }
            }
        }
        Some(Stop::Finish(match flow {
            Ok(StmtFlow::Return(value)) => Ok(value),
            Ok(_) => Ok(JsVal::Undefined),
            Err(e) => Err(e),
        }))
    }

    fn run(&mut self, rt: &mut JsRuntime, input: Input) -> Stop {
        self.waiting = None;
        if std::mem::take(&mut self.awaiting_yield)
            && let Input::Next(value) = input
        {
            return Stop::Yield(value);
        }
        let stop = if std::mem::take(&mut self.disposing){
            let flow=match input{
                Input::Next(_)=>Ok(StmtFlow::Empty),
                Input::Throw(error)=>Err(error),
                Input::Return(value)=>Ok(StmtFlow::Return(value)),
            };
            self.unwind(rt,flow)
        }else if let Some(state) = self.pending.take() {
            self.resume_loop(rt, state, input)
        } else if self.delegate.is_some() {
            match self.resume_delegate(rt, input) {
                Ok(stop) => stop,
                Err(e) => self.unwind(rt, Err(e)),
            }
        } else {
            let resume = self.resume_key.take();
            match input {
                Input::Throw(e) => self.unwind(rt, Err(e)),
                Input::Return(v) => self.unwind(rt, Ok(StmtFlow::Return(v))),
                Input::Next(v) => {
                    if let Some(name) = resume {
                        rt.define_var(self.root, &name, v, VarKind::Let);
                    }
                    None
                }
            }
        };
        if let Some(stop) = stop {
            return stop;
        }
        while self.pc < self.code.len() {
            if let Err(e) = rt.check_budget() {
                return Stop::Finish(Err(e));
            }
            match self.step(rt) {
                Ok(Some(stop)) => return stop,
                Ok(None) => {}
                Err(e) => {
                    if let Some(stop) = self.unwind(rt, Err(e)) {
                        return stop;
                    }
                }
            }
        }
        Stop::Finish(Ok(JsVal::Undefined))
    }
    fn step(&mut self, rt: &mut JsRuntime) -> Result<Option<Stop>, JsVal> {
        let op = &self.code[self.pc];
        self.pc += 1;
        match op {
            Op::Lexical(pat) => rt.predeclare(pat, self.env),
            Op::Pattern(op) => op.apply(rt, &mut self.frames, self.root, self.env, &self.this)?,
            Op::Exec(stmt) => {
                let flow = rt.exec_stmt(stmt, self.env, &self.this);
                if !matches!(flow, Ok(StmtFlow::Empty|StmtFlow::Normal(_))) {
                    return Ok(self.unwind(rt, flow));
                }
            }
            Op::Store(key, expr) => {
                let val = rt.eval_expr(expr, self.env, &self.this)?;
                rt.define_var(self.root, key, val, VarKind::Let);
            }
            Op::StoreCallee(value_key, receiver_key, expr) => {
                let (value, receiver) = rt.callee(expr, self.env, &self.this)?
                    .unwrap_or((JsVal::Undefined, JsVal::Undefined));
                rt.define_var(self.root, value_key, value, VarKind::Let);
                rt.define_var(self.root, receiver_key, receiver, VarKind::Let);
            }
            Op::Invoke(key, callee, receiver, args, pos) => {
                let f = rt.eval_expr(callee, self.env, &self.this)?;
                let value = rt.eval_expr(receiver, self.env, &self.this)?;
                let args = rt.eval_arg_list(args, self.env, &self.this)?;
                rt.set_frame_pos(*pos);
                let JsVal::Object(f) = f else {
                    return Err(rt.throw_str("TypeError: expected a function"));
                };
                let result = rt.call_function(f, value, &args);
                rt.recycle_args(args);
                rt.define_var(self.root, key, result?, VarKind::Let);
            }
            Op::Pause(kind, key, expr) => {
                let val = rt.eval_expr(expr, self.env, &self.this)?;
                if matches!(kind, Pause::Delegate) {
                    self.delegate =
                        Some(Delegation::new(rt, &val, self.asynchronous, key.clone())?);
                    return self.resume_delegate(rt, Input::Next(JsVal::Undefined));
                }
                self.resume_key = Some(key.clone());
                self.awaiting_yield = self.asynchronous && matches!(kind, Pause::Yield);
                return Ok(Some(
                    if self.awaiting_yield || matches!(kind, Pause::Await) {
                        Stop::Await(val)
                    } else {
                        Stop::Yield(val)
                    },
                ));
            }
            Op::Jump(pos) => self.pc = *pos,
            Op::Branch(test, expr, pos) => {
                let value = rt.eval_expr(expr, self.env, &self.this)?;
                if match test {
                    Test::Falsy => !value.to_bool(),
                    Test::Truthy => value.to_bool(),
                    Test::Present => !value.is_nullish(),
                    Test::Nullish => value.is_nullish(),
                    Test::Defined => !matches!(value, JsVal::Undefined),
                } {
                    self.pc = *pos;
                }
            }
            Op::BlockFunction(ast) => rt.block_function(ast, self.env),
            Op::WithObject(e) => {
                let value = rt.eval_expr(e, self.env, &self.this)?;
                self.env = rt.with_env(self.env, value)?;
                rt.retain_scope(self.env);
            }
            Op::PushScope => {
                self.env = rt.alloc_env(Some(self.env), false);
                rt.retain_scope(self.env);
            }
            Op::PushClassScope(key, name) => {
                self.env = rt.class_scope(self.env, name.as_deref());
                rt.retain_scope(self.env);
                let saved = rt.alloc_obj(None, ObjectKind::ClassScope(self.env));
                rt.define_var(self.root, key, JsVal::Object(saved), VarKind::Let);
            }
            Op::BindPrivateNames(names) => rt.bind_private_names(self.env, names),
            Op::PopScope => self.env = rt.envs[self.env.0].parent.unwrap_or(self.root),
            Op::Enter(handler) => self.frames.push(Frame {
                env: self.env,
                handler: handler.clone(),
                saved: None,
                items: None,
                in_body: false,
            }),
            Op::Leave => return Ok(self.unwind(rt, Ok(StmtFlow::Normal(JsVal::Undefined)))),
            Op::Items(expr, is_of, is_await) => {
                let source = rt.eval_expr(expr, self.env, &self.this)?;
                let items = Items::open(rt, &source, *is_of, *is_await)?;
                self.frames.last_mut().unwrap().items = Some(items);
            }
            Op::NextItem(..) => return self.item(rt),
        }
        Ok(None)
    }
}

pub(super) fn start(
    rt: &mut JsRuntime,
    ast: &FunctionAst,
    func: Option<ObjId>,
    env: EnvId,
    this: JsVal,
) -> Result<JsVal, JsVal> {
    rt.retain_scope(env);
    let compiled = ast.coroutine_code.get_or_init(|| {
        let mut compiler = Compiler {
            async_generator: ast.is_async && ast.is_generator,
            ..Default::default()
        };
        compiler.list(ast.body.clone());
        if compiler.too_deep {
            Err(())
        } else {
            Ok(CompiledCoroutine(Arc::from(compiler.ops)))
        }
    });
    let Ok(compiled) = compiled else {
        return Err(rt.throw_str("RangeError: coroutine nesting limit"));
    };
    let origin = ast.source.as_ref().map(|s| Arc::clone(&s.origin));
    let start_pos = ast.source.as_ref().map_or(0, |s| s.start);
    let exec = Execution::new(
        Arc::clone(&compiled.0),
        env,
        this,
        func,
        origin,
        start_pos,
        ast.is_generator,
        ast.is_async,
    );
    if ast.is_generator {
        generator::create(rt, exec, func)
    } else {
        let promise = rt.create_promise(PromiseState::Pending);
        rt.continuations.insert(promise, exec);
        generator::drive(rt, promise, promise, Input::Next(JsVal::Undefined), false, true)
    }
}

// Module evaluation must know about top-level await before executing any
// statement. Reuse the lowered program rather than scanning nested functions.
pub(super) struct ModuleCode {
    ops: Vec<Op>,
    origin: Option<Arc<ScriptOrigin>>,
}
impl ModuleCode {
    pub(super) fn prepare(
        rt: &mut JsRuntime,
        body: Vec<JsStmt>,
        origin: Option<Arc<ScriptOrigin>>,
    ) -> Result<Self, JsVal> {
        let mut compiler = Compiler::default();
        compiler.list(body);
        if compiler.too_deep {
            return Err(rt.throw_str("RangeError: module nesting limit"));
        }
        Ok(Self {
            ops: compiler.ops,
            origin,
        })
    }
    pub(super) fn async_module(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, Op::Pause(..) | Op::Items(_, _, true) | Op::Enter(Handler::Resources{asynchronous:true})))
    }
    pub(super) fn run(self, rt: &mut JsRuntime, env: EnvId, promise: ObjId) -> Result<(), JsVal> {
        let exec = Execution::new(
            Arc::from(self.ops),
            env,
            JsVal::Undefined,
            None,
            self.origin,
            0,
            false,
            true,
        );
        rt.continuations.insert(promise, exec);
        generator::drive(rt, promise, promise, Input::Next(JsVal::Undefined), false, false)?;
        Ok(())
    }
}

impl Execution {
    #[allow(clippy::too_many_arguments)]
    fn new(
        code: Arc<[Op]>,
        env: EnvId,
        this: JsVal,
        func: Option<ObjId>,
        origin: Option<Arc<ScriptOrigin>>,
        start_pos: u32,
        generator: bool,
        asynchronous: bool,
    ) -> Self {
        Self {
            code,
            pc: 0,
            root: env,
            env,
            this,
            func,
            origin,
            start_pos,
            frames: Vec::new(),
            resume_key: None,
            waiting: None,
            delegate: None,
            pending: None,
            awaiting_yield: false,
            disposing:false,
            reply: None,
            generator,
            asynchronous,
        }
    }
}
