//! DR-1: numeric plans over a dense table of User closures that all share
//! one `FunctionAst`. Captured object bindings become columns of a flat
//! object table; field reads/writes go through per-property flat snapshots
//! committed with the existing deferred-store mechanism.
use super::*;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiverKey {
    Column(usize),
    Single(ObjId),
}

#[derive(Clone, Copy)]
pub(super) struct ReceiverRef {
    pub key: ReceiverKey,
    pub idx_reg: Reg,
}

pub(super) struct LoopLocal {
    pub name: String,
    pub reg: Reg,
    pub writable: bool,
}

pub(super) struct InnerLoop {
    pub counter: String,
    pub reg: Reg,
}

#[derive(Clone)]
pub(super) struct ColumnMeta {
    pub name: String,
    pub seq: usize,
    pub objects: Vec<ObjId>,
    pub affine: Option<(f64, f64)>,
}

#[derive(Clone)]
pub(super) struct FieldMeta {
    pub prop: String,
    pub seq: usize,
}

#[derive(Clone)]
pub(super) struct AbsentMeta {
    pub receiver: ReceiverKey,
    pub prop: String,
    pub own_undefined: bool,
}

#[derive(Clone)]
pub(super) struct TableEntry {
    pub env: EnvId,
}

pub(super) struct ClosureTableTemplate {
    pub meta: TableMeta,
    pub arrays: Box<[ClosureArrayDesc]>,
}

pub(super) enum ClosureArrayDesc {
    Column {
        col: usize,
        values: Box<[f64]>,
    },
    Field {
        prop: Box<str>,
        present: Box<[bool]>,
        kinds: Box<[FieldKind]>,
        written: bool,
    },
}

#[derive(Clone)]
pub(in crate::vm::numeric_loop) struct TableMeta {
    pub(super) array_name: String,
    pub(super) array_id: ObjId,
    pub(super) len: usize,
    pub(super) fn_ast: Arc<crate::ast::FunctionAst>,
    pub(super) entries: Vec<TableEntry>,
    pub(super) objects: Vec<ObjId>,
    pub(super) shapes: Vec<u32>,
    pub(super) protos: Vec<Option<ObjId>>,
    pub(super) columns: Vec<ColumnMeta>,
    pub(super) fields: Vec<FieldMeta>,
    pub(super) absent: Vec<AbsentMeta>,
    pub(super) call_targets: Vec<(String, ObjId)>,
    pub(super) direct_bindings: Vec<(String, ObjId)>,
    pub(super) initial_store_regs: Vec<(ObjId, String, Reg)>,
}

#[derive(Clone)]
enum CVal {
    Num(Reg),
    Obj(ReceiverRef),
}

struct ClosureFnFrame {
    locals: Vec<(String, CVal)>,
    ret_reg: Option<Reg>,
    terminated: bool,
    capture: bool,
}

struct FieldOverride {
    key: ReceiverKey,
    prop: String,
    value_reg: Reg,
}

struct TableCtx {
    index_reg: Reg,
    col_regs: Vec<(usize, Reg)>,
    overrides: Vec<FieldOverride>,
    read_cache: Vec<FieldOverride>,
    branch_depth: usize,
}

pub(super) struct TableBuild {
    array_name: String,
    array_id: ObjId,
    len: usize,
    fn_ast: Arc<crate::ast::FunctionAst>,
    entries: Vec<TableEntry>,
    objects: Vec<ObjId>,
    columns: Vec<ColumnMeta>,
    fields: Vec<FieldMeta>,
    absent: Vec<AbsentMeta>,
    call_targets: Vec<(String, ObjId)>,
    direct_bindings: Vec<(String, ObjId)>,
    initial_store_regs: Vec<(ObjId, String, Reg)>,
    field_sites: Vec<(ReceiverKey, String)>,
    column_store_idx_regs: Vec<Reg>,
    frames: Vec<ClosureFnFrame>,
    ctx: Vec<TableCtx>,
    dummy_regs: Vec<Reg>,
}

fn is_undefined_expr(x: &JsExpr) -> bool {
    matches!(x, JsExpr::Undefined | JsExpr::Unary(JsUnaryOp::Void, _))
}

fn find_table_call_stmt<'a>(s: &'a JsStmt, out: &mut Option<(String, String)>) {
    match s {
        JsStmt::Block(list) => {
            for st in list {
                find_table_call_stmt(st, out);
            }
        }
        JsStmt::Expr(e) | JsStmt::Throw(e) | JsStmt::Return(Some(e)) => find_table_call_expr(e, out),
        JsStmt::If(i) => {
            find_table_call_expr(&i.cond, out);
            find_table_call_stmt(&i.then_branch, out);
            if let Some(e) = &i.else_branch {
                find_table_call_stmt(e, out);
            }
        }
        JsStmt::VarDecl { decls, .. } => {
            for (_, init) in decls {
                if let Some(e) = init {
                    find_table_call_expr(e, out);
                }
            }
        }
        JsStmt::For(f) => {
            if let Some(init) = &f.init {
                find_table_call_stmt(init, out);
            }
            if let Some(c) = &f.cond {
                find_table_call_expr(c, out);
            }
            if let Some(s) = &f.step {
                find_table_call_expr(s, out);
            }
            find_table_call_stmt(&f.body, out);
        }
        JsStmt::Try(t) => {
            for st in &t.try_block {
                find_table_call_stmt(st, out);
            }
            if let Some(list) = &t.catch_block {
                for st in list {
                    find_table_call_stmt(st, out);
                }
            }
            if let Some(list) = &t.finally_block {
                for st in list {
                    find_table_call_stmt(st, out);
                }
            }
        }
        _ => {}
    }
}

fn find_table_call_expr(x: &JsExpr, out: &mut Option<(String, String)>) {
    match x {
        JsExpr::Call(c) => {
            if let JsExpr::Index {
                object, index, ..
            } = &c.callee
                && let (JsExpr::Ident(arr), JsExpr::Ident(idx)) = (&**object, &**index)
                && out.is_none()
            {
                *out = Some((arr.name.to_string(), idx.name.to_string()));
            }
            find_table_call_expr(&c.callee, out);
            for a in &*c.args {
                if let ArrayElem::Single(e) = a {
                    find_table_call_expr(e, out);
                }
            }
        }
        JsExpr::Binary(_, l, r) => {
            find_table_call_expr(l, out);
            find_table_call_expr(r, out);
        }
        JsExpr::Unary(_, v) | JsExpr::Update { target: v, .. } => find_table_call_expr(v, out),
        JsExpr::Assign { target, value, .. } => {
            find_table_call_expr(target, out);
            find_table_call_expr(value, out);
        }
        JsExpr::Member(m) => find_table_call_expr(&m.object, out),
        JsExpr::Index { object, index, .. } => {
            find_table_call_expr(object, out);
            find_table_call_expr(index, out);
        }
        JsExpr::Ternary(c, a, b) => {
            find_table_call_expr(c, out);
            find_table_call_expr(a, out);
            find_table_call_expr(b, out);
        }
        JsExpr::Sequence(items) => {
            for item in items {
                find_table_call_expr(item, out);
            }
        }
        _ => {}
    }
}

fn collect_written_idents<'a>(s: &'a JsStmt, out: &mut Vec<&'a str>) {
    match s {
        JsStmt::Block(list) => {
            for st in list {
                collect_written_idents(st, out);
            }
        }
        JsStmt::Expr(e) | JsStmt::Throw(e) | JsStmt::Return(Some(e)) => collect_written_expr(e, out),
        JsStmt::If(i) => {
            collect_written_expr(&i.cond, out);
            collect_written_idents(&i.then_branch, out);
            if let Some(e) = &i.else_branch {
                collect_written_idents(e, out);
            }
        }
        JsStmt::VarDecl { decls, .. } => {
            for (_, init) in decls {
                if let Some(e) = init {
                    collect_written_expr(e, out);
                }
            }
        }
        JsStmt::For(f) => {
            if let Some(init) = &f.init {
                collect_written_idents(init, out);
            }
            if let Some(c) = &f.cond {
                collect_written_expr(c, out);
            }
            if let Some(st) = &f.step {
                collect_written_expr(st, out);
            }
            collect_written_idents(&f.body, out);
        }
        _ => {}
    }
}

fn collect_written_expr<'a>(x: &'a JsExpr, out: &mut Vec<&'a str>) {
    match x {
        JsExpr::Assign { target, value, .. } => {
            if let JsExpr::Ident(n) = &**target {
                out.push(&n.name);
            }
            collect_written_expr(target, out);
            collect_written_expr(value, out);
        }
        JsExpr::Update { target, .. } => {
            if let JsExpr::Ident(n) = &**target {
                out.push(&n.name);
            }
            collect_written_expr(target, out);
        }
        JsExpr::Binary(_, l, r) => {
            collect_written_expr(l, out);
            collect_written_expr(r, out);
        }
        JsExpr::Unary(_, v) => collect_written_expr(v, out),
        JsExpr::Member(m) => collect_written_expr(&m.object, out),
        JsExpr::Index { object, index, .. } => {
            collect_written_expr(object, out);
            collect_written_expr(index, out);
        }
        JsExpr::Call(c) => {
            collect_written_expr(&c.callee, out);
            for a in &*c.args {
                if let ArrayElem::Single(e) = a {
                    collect_written_expr(e, out);
                }
            }
        }
        JsExpr::Ternary(c, a, b) => {
            collect_written_expr(c, out);
            collect_written_expr(a, out);
            collect_written_expr(b, out);
        }
        JsExpr::Sequence(items) => {
            for item in items {
                collect_written_expr(item, out);
            }
        }
        _ => {}
    }
}

fn collect_field_writes(
    s: &JsStmt,
    out: &mut Vec<(String, String)>,
    bad: &mut bool,
) {
    match s {
        JsStmt::Block(list) => {
            for st in list {
                collect_field_writes(st, out, bad);
            }
        }
        JsStmt::Expr(e) | JsStmt::Throw(e) | JsStmt::Return(Some(e)) => {
            collect_field_writes_expr(e, out, bad)
        }
        JsStmt::If(i) => {
            collect_field_writes_expr(&i.cond, out, bad);
            collect_field_writes(&i.then_branch, out, bad);
            if let Some(e) = &i.else_branch {
                collect_field_writes(e, out, bad);
            }
        }
        JsStmt::VarDecl { decls, .. } => {
            for (_, init) in decls {
                if let Some(e) = init {
                    collect_field_writes_expr(e, out, bad);
                }
            }
        }
        JsStmt::Empty | JsStmt::Strict => {}
        _ => *bad = true,
    }
}

fn collect_field_writes_expr(x: &JsExpr, out: &mut Vec<(String, String)>, bad: &mut bool) {
    match x {
        JsExpr::Assign { target, value, .. } => {
            if let JsExpr::Member(m) = &**target {
                if let JsExpr::Ident(n) = &m.object {
                    let key = (n.name.to_string(), m.prop.clone());
                    if !out.contains(&key) {
                        out.push(key);
                    }
                } else {
                    *bad = true;
                }
            }
            collect_field_writes_expr(value, out, bad);
        }
        JsExpr::Update { target, .. } => {
            if let JsExpr::Member(m) = &**target {
                if let JsExpr::Ident(n) = &m.object {
                    let key = (n.name.to_string(), m.prop.clone());
                    if !out.contains(&key) {
                        out.push(key);
                    }
                } else {
                    *bad = true;
                }
            } else {
                *bad = true;
            }
        }
        JsExpr::Binary(_, l, r) => {
            collect_field_writes_expr(l, out, bad);
            collect_field_writes_expr(r, out, bad);
        }
        JsExpr::Unary(_, v) => collect_field_writes_expr(v, out, bad),
        JsExpr::Member(m) => collect_field_writes_expr(&m.object, out, bad),
        JsExpr::Index { object, index, .. } => {
            collect_field_writes_expr(object, out, bad);
            collect_field_writes_expr(index, out, bad);
        }
        JsExpr::Sequence(items) => {
            for item in items {
                collect_field_writes_expr(item, out, bad);
            }
        }
        JsExpr::Call(c) => {
            // Calls inside a conditional branch are not supported by the
            // field-write merge; the branch would need nested field state.
            *bad = true;
            for a in &*c.args {
                if let ArrayElem::Single(e) = a {
                    collect_field_writes_expr(e, out, bad);
                }
            }
        }
        _ => {}
    }
}

fn and_operands<'e>(expr: &'e JsExpr, out: &mut Vec<&'e JsExpr>) {
    if let JsExpr::Binary(JsBinOp::And, l, r) = expr {
        and_operands(l, out);
        and_operands(r, out);
    } else {
        out.push(expr);
    }
}

impl<'a> Compiler<'_, 'a> {
    fn env_chain_clean(&self, env: EnvId, shadow: Option<&str>) -> Option<()> {
        let mut scope = Some(env);
        let mut reached_global = false;
        while let Some(id) = scope {
            let e = &self.rt.envs[id.0];
            if e.with_object || e.with_active || e.may_eval {
                return None;
            }
            if let Some(name) = shadow
                && id != self.rt.global_env
                && e.bindings.contains_key(name)
            {
                return None;
            }
            if id == self.rt.global_env {
                reached_global = true;
                break;
            }
            scope = e.parent;
        }
        reached_global.then_some(())
    }

    fn global_user_function(&self, name: &str) -> Option<ObjId> {
        let prop = self.rt.heap[self.rt.global_obj.0].props.get(name)?;
        if prop.accessor {
            return None;
        }
        let JsVal::Object(fnid) = prop.value else {
            return None;
        };
        if let Some(binding) = self.rt.envs[self.rt.global_env.0].bindings.get(name) {
            if binding.uninitialized {
                return None;
            }
            if !matches!(binding.val, JsVal::Object(id) if id == fnid) {
                return None;
            }
        }
        let obj = &self.rt.heap[fnid.0];
        let ObjectKind::Function(JsFunction::User {
            ast,
            closure,
            extra,
        }) = &obj.kind
        else {
            return None;
        };
        if extra.is_some()
            || ast.is_arrow
            || ast.is_async
            || ast.is_generator
            || ast.constructor.is_some()
            || !ast.simple_params
        {
            return None;
        }
        if ast
            .source
            .as_ref()
            .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
        {
            return None;
        }
        self.env_chain_clean(*closure, None)?;
        Some(fnid)
    }

    pub(super) fn prepare_closure_table(&mut self, body: &'a JsStmt) -> Option<()> {
        let mut found = None;
        find_table_call_stmt(body, &mut found);
        let Some((array_name, _)) = found else {
            return Some(());
        };
        if !self.rt.frames.proxies.is_empty() {
            return None;
        }
        {
            let mut scope = Some(self.env);
            let mut reached_global = false;
            while let Some(id) = scope {
                let e = &self.rt.envs[id.0];
                if e.with_object || e.with_active || e.may_eval {
                    return None;
                }
                if id == self.rt.global_env {
                    reached_global = true;
                    break;
                }
                scope = e.parent;
            }
            if !reached_global {
                return None;
            }
        }
        let (_, &JsVal::Object(array_id), _, _) = self.binding(&array_name)? else {
            return None;
        };
        let o = &self.rt.heap[array_id.0];
        if !matches!(o.kind, ObjectKind::Array(_))
            || o.sparse_len() != 0
            || o.has_holes()
            || !o.props.is_empty()
        {
            return None;
        }
        let ObjectKind::Array(items) = &o.kind else {
            return None;
        };
        let len = items.len();
        if !(1..=8192).contains(&len) {
            return None;
        }
        let mut entries = Vec::with_capacity(len);
        let mut fn_ast: Option<Arc<crate::ast::FunctionAst>> = None;
        for item in items.iter() {
            let JsVal::Object(fnid) = item else {
                return None;
            };
            let obj = &self.rt.heap[fnid.0];
            let ObjectKind::Function(JsFunction::User {
                ast,
                closure,
                extra,
            }) = &obj.kind
            else {
                return None;
            };
            if extra.is_some()
                || ast.is_arrow
                || ast.is_async
                || ast.is_generator
                || ast.constructor.is_some()
                || !ast.simple_params
                || !ast.params.is_empty()
            {
                return None;
            }
            if ast
                .source
                .as_ref()
                .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
            {
                return None;
            }
            match &fn_ast {
                Some(first) if !Arc::ptr_eq(first, ast) => return None,
                None => fn_ast = Some(Arc::clone(ast)),
                _ => {}
            }
            entries.push(TableEntry { env: *closure });
        }
        for entry in &entries {
            self.env_chain_clean(entry.env, None)?;
        }
        let fn_ast = fn_ast?;
        self.plan.inputs = None;
        self.table = Some(TableBuild {
            array_name,
            array_id,
            len,
            fn_ast,
            entries,
            objects: Vec::new(),
            columns: Vec::new(),
            fields: Vec::new(),
            absent: Vec::new(),
            call_targets: Vec::new(),
            direct_bindings: Vec::new(),
            initial_store_regs: Vec::new(),
            field_sites: Vec::new(),
            column_store_idx_regs: Vec::new(),
            frames: Vec::new(),
            ctx: Vec::new(),
            dummy_regs: Vec::new(),
        });
        Some(())
    }

    pub(super) fn finish_table(&mut self) -> Option<Option<TableMeta>> {
        let Some(table) = self.table.take() else {
            return Some(None);
        };
        if !table.frames.is_empty() || !table.ctx.is_empty() {
            return None;
        }
        let mut shapes = Vec::with_capacity(table.objects.len());
        let mut protos = Vec::with_capacity(table.objects.len());
        let mut allowed: Vec<Vec<&str>> = vec![Vec::new(); table.objects.len()];
        for (key, prop) in &table.field_sites {
            let object_indices: Vec<usize> = match *key {
                ReceiverKey::Column(col) => table
                    .columns
                    .get(col)?
                    .objects
                    .iter()
                    .map(|oid| table.objects.iter().position(|o| o == oid))
                    .collect::<Option<Vec<_>>>()?,
                ReceiverKey::Single(oid) => {
                    vec![table.objects.iter().position(|o| *o == oid)?]
                }
            };
            for idx in object_indices {
                if !allowed[idx].contains(&prop.as_str()) {
                    allowed[idx].push(prop.as_str());
                }
            }
        }
        for (i, &oid) in table.objects.iter().enumerate() {
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary) {
                return None;
            }
            let shape = obj.shape_id();
            if shape == 0 {
                return None;
            }
            if obj.props.len() != allowed[i].len()
                || obj
                    .props
                    .keys()
                    .any(|k| !allowed[i].iter().any(|p| *p == k.as_ref()))
            {
                return None;
            }
            shapes.push(shape);
            protos.push(obj.proto());
        }
        let dump = table.objects.len() as f64;
        for reg in &table.dummy_regs {
            self.plan.regs[*reg as usize] = dump;
        }
        Some(Some(TableMeta {
            array_name: table.array_name,
            array_id: table.array_id,
            len: table.len,
            fn_ast: table.fn_ast,
            entries: table.entries,
            objects: table.objects,
            shapes,
            protos,
            columns: table.columns,
            fields: table.fields,
            absent: table.absent,
            call_targets: table.call_targets,
            direct_bindings: table.direct_bindings,
            initial_store_regs: table.initial_store_regs,
        }))
    }

    fn add_table_object(&mut self, oid: ObjId) -> Option<usize> {
        if let Some(i) = self.table.as_ref()?.objects.iter().position(|id| *id == oid) {
            return Some(i);
        }
        {
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary)
                || oid == self.rt.global_obj
                || obj.shape_id() == 0
            {
                return None;
            }
        }
        let count = self.plan.arrays.len();
        for idx in 0..count {
            let prop = match &self.plan.arrays[idx].elements {
                Elements::FieldTable(t) => t.prop.clone(),
                _ => continue,
            };
            let (value, kind, object) = {
                let obj = &self.rt.heap[oid.0];
                match obj.props.get(prop.as_str()) {
                    Some(slot) => {
                        if slot.accessor {
                            return None;
                        }
                        match slot.value {
                            JsVal::Number(v) => (v, FieldKind::Number, Some(oid)),
                            JsVal::Bool(b) => (f64::from(b), FieldKind::Bool, Some(oid)),
                            _ => return None,
                        }
                    }
                    None => (0.0, FieldKind::Number, None),
                }
            };
            let arr = &mut self.plan.arrays[idx];
            if let Elements::FieldTable(t) = &mut arr.elements {
                t.push(value, kind, object);
            }
            arr.length += 1;
        }
        let objects = &mut self.table.as_mut()?.objects;
        objects.push(oid);
        Some(objects.len() - 1)
    }

    fn ensure_field_table(&mut self, prop: &str) -> Option<usize> {
        if let Some(idx) = self.plan.arrays.iter().position(
            |s| matches!(&s.elements, Elements::FieldTable(t) if t.prop == prop),
        ) {
            return Some(idx);
        }
        let objects = self.table.as_ref()?.objects.clone();
        let mut field = FieldTable::new(prop.to_string());
        for oid in &objects {
            let obj = &self.rt.heap[oid.0];
            match obj.props.get(prop) {
                Some(slot) => {
                    if slot.accessor {
                        return None;
                    }
                    match slot.value {
                        JsVal::Number(v) => field.push(v, FieldKind::Number, Some(*oid)),
                        JsVal::Bool(b) => field.push(f64::from(b), FieldKind::Bool, Some(*oid)),
                        _ => return None,
                    }
                }
                None => field.push(0.0, FieldKind::Number, None),
            }
        }
        let seq = self.plan.arrays.len();
        self.plan.arrays.push(Sequence {
            id: None,
            elements: Elements::FieldTable(field),
            length: objects.len(),
            writable: true,
            growable: false,
        });
        self.table.as_mut()?.fields.push(FieldMeta {
            prop: prop.to_string(),
            seq,
        });
        Some(seq)
    }

    fn table_receiver_objects(&self, key: ReceiverKey) -> Option<Vec<ObjId>> {
        let table = self.table.as_ref()?;
        match key {
            ReceiverKey::Column(col) => Some(table.columns.get(col)?.objects.clone()),
            ReceiverKey::Single(oid) => Some(vec![oid]),
        }
    }

    fn proto_chain_absent(&self, oid: ObjId, prop: &str) -> Option<()> {
        let mut proto = self.rt.heap[oid.0].proto();
        let mut depth = 0usize;
        while let Some(pid) = proto {
            let p = &self.rt.heap[pid.0];
            if !matches!(p.kind, ObjectKind::Ordinary) || p.props.contains_key(prop) {
                return None;
            }
            proto = p.proto();
            depth += 1;
            if depth > 64 {
                return None;
            }
        }
        Some(())
    }

    fn record_field_site(&mut self, key: ReceiverKey, prop: &str) {
        if let Some(table) = self.table.as_mut() {
            if !table
                .field_sites
                .iter()
                .any(|(k, p)| *k == key && p == prop)
            {
                table.field_sites.push((key, prop.to_string()));
            }
        }
    }

    fn receiver_field_undefined(&mut self, key: ReceiverKey, prop: &str) -> Option<(bool, bool)> {
        let objects = self.table_receiver_objects(key)?;
        if objects.is_empty() {
            return None;
        }
        let mut absent = 0usize;
        let mut own_undefined = 0usize;
        let mut defined = 0usize;
        for oid in objects {
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary) {
                return None;
            }
            match obj.props.get(prop) {
                Some(slot) => {
                    if slot.accessor {
                        return None;
                    }
                    match slot.value {
                        JsVal::Undefined => own_undefined += 1,
                        JsVal::Number(_) | JsVal::Bool(_) => defined += 1,
                        _ => return None,
                    }
                }
                None => {
                    self.proto_chain_absent(oid, prop)?;
                    absent += 1;
                }
            }
        }
        if defined > 0 || (absent > 0 && own_undefined > 0) {
            return None;
        }
        if own_undefined > 0 {
            self.record_field_site(key, prop);
            Some((true, true))
        } else {
            Some((true, false))
        }
    }

    fn record_absent(&mut self, receiver: ReceiverKey, prop: &str, own_undefined: bool) {
        if let Some(table) = self.table.as_mut() {
            if !table
                .absent
                .iter()
                .any(|a| a.receiver == receiver && a.prop == prop)
            {
                table.absent.push(AbsentMeta {
                    receiver,
                    prop: prop.to_string(),
                    own_undefined,
                });
            }
        }
    }

    fn ensure_column_reg(&mut self, col: usize) -> Option<Reg> {
        {
            let table = self.table.as_ref()?;
            let ctx = table.ctx.last()?;
            if let Some((_, reg)) = ctx.col_regs.iter().find(|(c, _)| *c == col) {
                return Some(*reg);
            }
        }
        let (seq, index_reg, affine) = {
            let table = self.table.as_ref()?;
            let column = table.columns.get(col)?;
            (
                column.seq,
                table.ctx.last()?.index_reg,
                column.affine,
            )
        };
        if let Some((base, step)) = affine
            && step == 1.0
            && base.fract() == 0.0
            && base >= 0.0
        {
            if base == 0.0 {
                self.table.as_mut()?.ctx.last_mut()?.col_regs.push((col, index_reg));
                return Some(index_reg);
            }
            let base_reg = self.const_reg(base)?;
            let reg = self.reg(0.0)?;
            self.emit(Op::Arithmetic(JsBinOp::Add, index_reg, base_reg, reg))?;
            {
                let table = self.table.as_mut()?;
                table.ctx.last_mut()?.col_regs.push((col, reg));
                table.dummy_regs.push(reg);
            }
            return Some(reg);
        }
        let reg = self.reg(0.0)?;
        self.emit(Op::Read(seq, index_reg, reg))?;
        {
            let table = self.table.as_mut()?;
            table.ctx.last_mut()?.col_regs.push((col, reg));
            table.dummy_regs.push(reg);
        }
        Some(reg)
    }

    fn resolve_captured_receiver(&mut self, name: &str) -> Option<ReceiverRef> {
        if let Some(col) = self
            .table
            .as_ref()?
            .columns
            .iter()
            .position(|c| c.name == name)
        {
            let reg = self.ensure_column_reg(col)?;
            return Some(ReceiverRef {
                key: ReceiverKey::Column(col),
                idx_reg: reg,
            });
        }
        let envs: Vec<EnvId> = self.table.as_ref()?.entries.iter().map(|e| e.env).collect();
        let mut objects = Vec::with_capacity(envs.len());
        for env in envs {
            let mut scope = Some(env);
            let mut found = None;
            while let Some(id) = scope {
                if self.rt.modules.alias(id, name) {
                    return None;
                }
                let e = &self.rt.envs[id.0];
                if let Some(b) = e.bindings.get(name) {
                    if b.uninitialized {
                        return None;
                    }
                    let JsVal::Object(oid) = b.val else {
                        return None;
                    };
                    found = Some(oid);
                    break;
                }
                if id == self.rt.global_env {
                    break;
                }
                scope = e.parent;
            }
            objects.push(found?);
        }
        let mut indices = Vec::with_capacity(objects.len());
        for &oid in &objects {
            indices.push(self.add_table_object(oid)? as f64);
        }
        let affine = indices.first().copied().and_then(|base| {
            indices
                .iter()
                .enumerate()
                .all(|(i, v)| *v == base + i as f64)
                .then_some((base, 1.0))
        });
        let seq = self.plan.arrays.len();
        self.plan.arrays.push(Sequence {
            id: None,
            elements: Elements::Properties(indices),
            length: objects.len(),
            writable: false,
            growable: false,
        });
        let col = self.table.as_mut()?.columns.len();
        self.table.as_mut()?.columns.push(ColumnMeta {
            name: name.to_string(),
            seq,
            objects,
            affine,
        });
        let len = self.table.as_ref()?.len;
        self.plan.inspected = self.plan.inspected.checked_add(len)?;
        if self.plan.inspected > 8192 {
            return None;
        }
        let reg = self.ensure_column_reg(col)?;
        Some(ReceiverRef {
            key: ReceiverKey::Column(col),
            idx_reg: reg,
        })
    }

    fn resolve_call_target(&mut self, name: &str) -> Option<ObjId> {
        if let Some(fnid) = self
            .table
            .as_ref()?
            .call_targets
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, id)| *id)
        {
            return Some(fnid);
        }
        let Some(fnid) = self.global_user_function(name) else {
            return None;
        };
        let envs: Vec<EnvId> = self.table.as_ref()?.entries.iter().map(|e| e.env).collect();
        for env in envs {
            self.env_chain_clean(env, Some(name))?;
        }
        self.table
            .as_mut()?
            .call_targets
            .push((name.to_string(), fnid));
        Some(fnid)
    }

    fn field_read_for_receiver(&mut self, recv: &ReceiverRef, prop: &str) -> Option<Reg> {
        self.record_field_site(recv.key, prop);
        let objects = self.table_receiver_objects(recv.key)?;
        for oid in objects {
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary) {
                return None;
            }
            let slot = obj.props.get(prop)?;
            if slot.accessor || !matches!(slot.value, JsVal::Number(_) | JsVal::Bool(_)) {
                return None;
            }
        }
        let seq = self.ensure_field_table(prop)?;
        let d = self.reg(0.0)?;
        self.emit(Op::Read(seq, recv.idx_reg, d))?;
        self.plan.inspected = self.plan.inspected.checked_add(objects_count(&self.plan.arrays[seq]))?;
        if self.plan.inspected > 8192 {
            return None;
        }
        Some(d)
    }

    fn register_field_store(&mut self, recv: &ReceiverRef, prop: &str, value_reg: Reg) -> Option<()> {
        self.record_field_site(recv.key, prop);
        let objects = self.table_receiver_objects(recv.key)?;
        for oid in objects {
            let obj = &self.rt.heap[oid.0];
            if !matches!(obj.kind, ObjectKind::Ordinary) {
                return None;
            }
            let slot = obj.props.get(prop)?;
            if slot.accessor || !slot.writable || !matches!(slot.value, JsVal::Number(_)) {
                return None;
            }
        }
        let seq = self.ensure_field_table(prop)?;
        {
            let arr = &mut self.plan.arrays[seq];
            let Elements::FieldTable(table) = &mut arr.elements else {
                return None;
            };
            if table
                .kinds
                .iter()
                .zip(&table.objects)
                .any(|(k, o)| o.is_some() && *k != FieldKind::Number)
            {
                return None;
            }
            table.written = true;
        }
        if let ReceiverKey::Column(_) = recv.key {
            let table = self.table.as_mut()?;
            if !table.column_store_idx_regs.contains(&recv.idx_reg) {
                table.column_store_idx_regs.push(recv.idx_reg);
            }
        }
        if self.plan.stores.len() >= MAX_STORES {
            return None;
        }
        self.plan.stores.to_mut().push(Store {
            sequence: seq,
            index: recv.idx_reg,
            value: value_reg,
        });
        Some(())
    }

    fn ctx_override(&self, key: ReceiverKey, prop: &str) -> Option<Reg> {
        self.table
            .as_ref()?
            .ctx
            .last()?
            .overrides
            .iter()
            .rev()
            .find(|o| o.key == key && o.prop == prop)
            .map(|o| o.value_reg)
    }

    fn closure_frame_terminated(&self) -> bool {
        self.table
            .as_ref()
            .and_then(|t| t.frames.last())
            .is_some_and(|f| f.terminated)
    }

    fn closure_local(&self, name: &str) -> Option<CVal> {
        self.table
            .as_ref()?
            .frames
            .last()?
            .locals
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    fn closure_receiver_name(&mut self, name: &str) -> Option<ReceiverRef> {
        if let Some(v) = self.closure_local(name) {
            return match v {
                CVal::Obj(r) => Some(r),
                CVal::Num(_) => None,
            };
        }
        let capture = self.table.as_ref()?.frames.last()?.capture;
        if capture {
            self.resolve_captured_receiver(name)
        } else {
            None
        }
    }

    fn closure_receiver(&mut self, x: &JsExpr) -> Option<ReceiverRef> {
        let JsExpr::Ident(name) = x else {
            return None;
        };
        self.closure_receiver_name(&name.name)
    }

    fn ctx_read_cache(&self, key: ReceiverKey, prop: &str) -> Option<Reg> {
        self.table
            .as_ref()?
            .ctx
            .last()?
            .read_cache
            .iter()
            .rev()
            .find(|o| o.key == key && o.prop == prop)
            .map(|o| o.value_reg)
    }

    fn cache_committed_value(&mut self, key: ReceiverKey, prop: &str, value_reg: Reg) {
        if let Some(ctx) = self.table.as_mut().and_then(|t| t.ctx.last_mut()) {
            ctx.read_cache
                .retain(|o| !(o.key == key && o.prop == prop));
            ctx.read_cache.push(FieldOverride {
                key,
                prop: prop.to_string(),
                value_reg,
            });
        }
    }

    fn clear_read_cache(&mut self) {
        if let Some(ctx) = self.table.as_mut().and_then(|t| t.ctx.last_mut()) {
            ctx.read_cache.clear();
        }
    }

    fn closure_field_read(&mut self, recv: ReceiverRef, prop: &str) -> Option<Reg> {
        if let Some(reg) = self.ctx_override(recv.key, prop) {
            return Some(reg);
        }
        if let Some(reg) = self.ctx_read_cache(recv.key, prop) {
            return Some(reg);
        }
        let reg = self.field_read_for_receiver(&recv, prop)?;
        self.cache_committed_value(recv.key, prop, reg);
        Some(reg)
    }

    fn closure_field_assign(
        &mut self,
        recv: ReceiverRef,
        prop: &str,
        op: Option<JsBinOp>,
        value: &JsExpr,
        d: usize,
    ) -> Option<Reg> {
        if let Some(target) = self.ctx_override(recv.key, prop) {
            if op.is_none()
                && let JsExpr::Binary(bop, l, r) = value
                && matches!(
                    bop,
                    JsBinOp::Add
                        | JsBinOp::Sub
                        | JsBinOp::Mul
                        | JsBinOp::Div
                        | JsBinOp::Rem
                        | JsBinOp::BitAnd
                        | JsBinOp::BitOr
                        | JsBinOp::BitXor
                        | JsBinOp::Shl
                        | JsBinOp::Shr
                        | JsBinOp::UShr
                )
            {
                let a = self.closure_value_num(l, d + 1)?;
                let b = self.closure_value_num(r, d + 1)?;
                self.emit(Op::Arithmetic(*bop, a, b, target))?;
                return Some(target);
            }
            let CVal::Num(val) = self.closure_expr(value, d + 1)? else {
                return None;
            };
            let new = if let Some(op) = op {
                self.binary(op, target, val)?
            } else {
                val
            };
            if new != target {
                self.emit(Op::Copy(new, target))?;
            }
            return Some(new);
        }
        let CVal::Num(val) = self.closure_expr(value, d + 1)? else {
            return None;
        };
        let new = if let Some(op) = op {
            let old = self.field_read_for_receiver(&recv, prop)?;
            self.binary(op, old, val)?
        } else {
            val
        };
        self.register_field_store(&recv, prop, new)?;
        Some(new)
    }

    fn closure_field_update(
        &mut self,
        recv: ReceiverRef,
        prop: &str,
        delta: f64,
        prefix: bool,
    ) -> Option<Reg> {
        let old = self.closure_field_read(recv, prop)?;
        let by = self.const_reg(delta)?;
        let new = self.binary(JsBinOp::Add, old, by)?;
        if let Some(target) = self.ctx_override(recv.key, prop) {
            if new != target {
                self.emit(Op::Copy(new, target))?;
            }
        } else {
            self.register_field_store(&recv, prop, new)?;
        }
        Some(if prefix { new } else { old })
    }

    fn undefined_cmp_expr(op: JsBinOp, l: &JsExpr, r: &JsExpr) -> bool {
        matches!(
            op,
            JsBinOp::Eq | JsBinOp::Ne | JsBinOp::StrictEq | JsBinOp::StrictNe
        ) && (is_undefined_expr(l) || is_undefined_expr(r))
            && matches!(if is_undefined_expr(r) { l } else { r }, JsExpr::Member(m) if !m.optional)
    }

    fn undefined_compare(&mut self, op: JsBinOp, l: &JsExpr, r: &JsExpr) -> Option<bool> {
        if is_undefined_expr(l) && is_undefined_expr(r) {
            return Some(matches!(op, JsBinOp::Eq | JsBinOp::StrictEq));
        }
        let other = if is_undefined_expr(r) {
            l
        } else if is_undefined_expr(l) {
            r
        } else {
            return None;
        };
        let JsExpr::Member(m) = other else {
            return None;
        };
        if m.optional {
            return None;
        }
        let recv = self.closure_receiver(&m.object)?;
        let (is_undefined, own_undefined) = self.receiver_field_undefined(recv.key, &m.prop)?;
        if is_undefined {
            self.record_absent(recv.key, &m.prop, own_undefined);
        }
        Some(match op {
            JsBinOp::Eq | JsBinOp::StrictEq => is_undefined,
            _ => !is_undefined,
        })
    }

    fn closure_binary(&mut self, op: JsBinOp, l: &JsExpr, r: &JsExpr, d: usize) -> Option<CVal> {
        if op == JsBinOp::Or {
            if let JsExpr::Binary(inner, il, ir) = r
                && Self::undefined_cmp_expr(*inner, il, ir)
                && !self.undefined_compare(*inner, il, ir)?
            {
                return self.closure_expr(l, d + 1);
            }
            if let JsExpr::Binary(inner, il, ir) = l
                && Self::undefined_cmp_expr(*inner, il, ir)
                && self.undefined_compare(*inner, il, ir)?
            {
                return self.closure_expr(l, d + 1);
            }
        }
        if op == JsBinOp::And {
            if let JsExpr::Binary(inner, il, ir) = l
                && Self::undefined_cmp_expr(*inner, il, ir)
            {
                if !self.undefined_compare(*inner, il, ir)? {
                    let reg = self.const_reg(0.0)?;
                    return Some(CVal::Num(reg));
                }
                return self.closure_expr(r, d + 1);
            }
        }
        if matches!(
            op,
            JsBinOp::Eq | JsBinOp::Ne | JsBinOp::StrictEq | JsBinOp::StrictNe
        ) && (is_undefined_expr(l) || is_undefined_expr(r))
        {
            let result = self.undefined_compare(op, l, r)?;
            let reg = self.const_reg(f64::from(result))?;
            return Some(CVal::Num(reg));
        }
        let a = match self.closure_expr(l, d + 1)? {
            CVal::Num(reg) => reg,
            CVal::Obj(_) => return None,
        };
        let b = match self.closure_expr(r, d + 1)? {
            CVal::Num(reg) => reg,
            CVal::Obj(_) => return None,
        };
        Some(CVal::Num(self.binary(op, a, b)?))
    }

    fn closure_call(&mut self, call: &CallExpr, d: usize) -> Option<CVal> {
        if call.optional {
            return None;
        }
        let JsExpr::Ident(name) = &call.callee else {
            return None;
        };
        if self.table.as_ref()?.frames.len() >= 8 {
            return None;
        }
        let fnid = self.resolve_call_target(&name.name)?;
        let mut args = Vec::with_capacity(call.args.len());
        for a in &*call.args {
            let ArrayElem::Single(e) = a else {
                return None;
            };
            args.push(self.closure_expr(e, d + 1)?);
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
            (Arc::clone(ast), *closure)
        };
        if ast.is_arrow
            || ast.is_async
            || ast.is_generator
            || ast.constructor.is_some()
            || !ast.simple_params
            || ast.params.len() != args.len()
        {
            return None;
        }
        if ast
            .source
            .as_ref()
            .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
        {
            return None;
        }
        self.env_chain_clean(closure, None)?;
        let mut locals = Vec::with_capacity(ast.params.len());
        for (p, val) in ast.params.iter().zip(args) {
            if p.is_rest || p.default.is_some() {
                return None;
            }
            let BindingPattern::Ident(name) = &p.pattern else {
                return None;
            };
            if locals.iter().any(|(n, _): &(String, CVal)| n == name) {
                return None;
            }
            locals.push((name.clone(), val));
        }
        self.table.as_mut()?.frames.push(ClosureFnFrame {
            locals,
            ret_reg: None,
            terminated: false,
            capture: false,
        });
        let result = self.closure_body(&ast.body, d + 1);
        let frame = self.table.as_mut()?.frames.pop()?;
        result?;
        if !frame.terminated {
            return None;
        }
        Some(CVal::Num(frame.ret_reg?))
    }

    fn closure_expr(&mut self, x: &JsExpr, d: usize) -> Option<CVal> {
        self.enter(d)?;
        match x {
            JsExpr::Number(n) => {
                let reg = self.const_reg(*n)?;
                Some(CVal::Num(reg))
            }
            JsExpr::Bool(b) => {
                let reg = self.const_reg(f64::from(*b))?;
                Some(CVal::Num(reg))
            }
            JsExpr::Ident(name) => {
                if let Some(v) = self.closure_local(&name.name) {
                    return Some(v);
                }
                let capture = self.table.as_ref()?.frames.last()?.capture;
                if capture {
                    let recv = self.resolve_captured_receiver(&name.name)?;
                    Some(CVal::Obj(recv))
                } else {
                    None
                }
            }
            JsExpr::Member(m) if !m.optional => {
                let recv = self.closure_receiver(&m.object)?;
                let reg = self.closure_field_read(recv, &m.prop)?;
                Some(CVal::Num(reg))
            }
            JsExpr::Call(call) if !call.optional => self.closure_call(call, d + 1),
            JsExpr::Binary(op, l, r) => self.closure_binary(*op, l, r, d + 1),
            JsExpr::Unary(op, v) => {
                let CVal::Num(a) = self.closure_expr(v, d + 1)? else {
                    return None;
                };
                match op {
                    JsUnaryOp::Plus => Some(CVal::Num(a)),
                    JsUnaryOp::Minus | JsUnaryOp::Not | JsUnaryOp::BitNot => {
                        Some(CVal::Num(self.unary(*op, a)?))
                    }
                    _ => None,
                }
            }
            JsExpr::Assign { op, target, value, .. } => {
                let op = match op {
                    JsAssignOp::Assign => None,
                    op => Some(op.arithmetic()?),
                };
                let JsExpr::Member(m) = &**target else {
                    return None;
                };
                if m.optional {
                    return None;
                }
                let recv = self.closure_receiver(&m.object)?;
                Some(CVal::Num(self.closure_field_assign(
                    recv,
                    &m.prop,
                    op,
                    value,
                    d + 1,
                )?))
            }
            JsExpr::Update {
                target,
                delta,
                prefix,
            } => {
                let JsExpr::Member(m) = &**target else {
                    return None;
                };
                if m.optional {
                    return None;
                }
                let recv = self.closure_receiver(&m.object)?;
                Some(CVal::Num(self.closure_field_update(
                    recv,
                    &m.prop,
                    *delta,
                    *prefix,
                )?))
            }
            JsExpr::Sequence(items) => {
                let mut last = None;
                for item in items {
                    last = Some(self.closure_expr(item, d + 1)?);
                }
                last
            }
            _ => None,
        }
    }

    fn closure_value_num(&mut self, x: &JsExpr, d: usize) -> Option<Reg> {
        match self.closure_expr(x, d + 1)? {
            CVal::Num(reg) => Some(reg),
            CVal::Obj(_) => None,
        }
    }

    fn closure_if(&mut self, if_stmt: &IfStmt, d: usize) -> Option<()> {
        if self.table.as_ref()?.ctx.last()?.branch_depth != 0 {
            return None;
        }
        let store_before = self.plan.stores.len();
        let cache_before = self.table.as_ref()?.ctx.last()?.read_cache.len();
        let mut writes = Vec::new();
        let mut bad = false;
        collect_field_writes(&if_stmt.then_branch, &mut writes, &mut bad);
        if let Some(eb) = &if_stmt.else_branch {
            let mut else_writes = Vec::new();
            collect_field_writes(eb, &mut else_writes, &mut bad);
            if !else_writes.is_empty() {
                bad = true;
            }
        }
        if bad {
            return None;
        }
        let mut operands = Vec::new();
        and_operands(&if_stmt.cond, &mut operands);
        let mut jumps = Vec::with_capacity(operands.len());
        for operand in operands {
            let reg = self.closure_value_num(operand, d + 1)?;
            jumps.push(self.emit_jump_if_false(reg)?);
        }
        let cond_cache_len = self.table.as_ref()?.ctx.last()?.read_cache.len();
        let override_start = self.table.as_ref()?.ctx.last()?.overrides.len();
        for (recv_name, prop) in &writes {
            let recv = self.closure_receiver_name(recv_name)?;
            let value_reg = self.reg(0.0)?;
            self.register_field_store(&recv, prop, value_reg)?;
            self.table.as_mut()?.ctx.last_mut()?.overrides.push(FieldOverride {
                key: recv.key,
                prop: prop.clone(),
                value_reg,
            });
        }
        self.table.as_mut()?.ctx.last_mut()?.branch_depth += 1;
        let then_result = self.closure_stmt(&if_stmt.then_branch, d + 1);
        let then_terminated = self.closure_frame_terminated();
        if then_result.is_none() || then_terminated {
            return None;
        }
        let wrote = !writes.is_empty() || self.plan.stores.len() != store_before;
        if wrote {
            self.emit(Op::CommitStores)?;
        }
        self.table.as_mut()?.ctx.last_mut()?.branch_depth -= 1;
        self.table.as_mut()?.ctx.last_mut()?.overrides.truncate(override_start);
        if let Some(eb) = &if_stmt.else_branch {
            self.table.as_mut()?.ctx.last_mut()?.read_cache.truncate(cond_cache_len);
            let jend = self.emit_jump()?;
            let else_start = self.here();
            for j in &jumps {
                self.patch_jump_to(*j, else_start)?;
            }
            self.table.as_mut()?.ctx.last_mut()?.branch_depth += 1;
            let else_result = self.closure_stmt(eb, d + 1);
            let else_terminated = self.closure_frame_terminated();
            if else_result.is_none() || else_terminated {
                return None;
            }
            self.table.as_mut()?.ctx.last_mut()?.branch_depth -= 1;
            self.patch_jump(jend)?;
        } else {
            let end = self.here();
            for j in &jumps {
                self.patch_jump_to(*j, end)?;
            }
        }
        if wrote {
            self.clear_read_cache();
        } else {
            self.table.as_mut()?.ctx.last_mut()?.read_cache.truncate(cache_before);
        }
        Some(())
    }

    fn closure_stmt(&mut self, s: &JsStmt, d: usize) -> Option<()> {
        self.enter(d)?;
        if self.closure_frame_terminated() {
            return Some(());
        }
        match s {
            JsStmt::Empty | JsStmt::Strict => Some(()),
            JsStmt::Block(list) => {
                for st in list {
                    if self.closure_frame_terminated() {
                        break;
                    }
                    self.closure_stmt(st, d + 1)?;
                }
                Some(())
            }
            JsStmt::Expr(x) => {
                let store_before = self.plan.stores.len();
                self.closure_expr(x, d + 1)?;
                let in_branch = self.table.as_ref()?.ctx.last()?.branch_depth != 0;
                if !in_branch && self.plan.stores.len() != store_before {
                    self.clear_read_cache();
                    self.emit(Op::CommitStores)?;
                }
                Some(())
            }
            JsStmt::Return(opt) => {
                if self.table.as_ref()?.ctx.last()?.branch_depth != 0 {
                    return None;
                }
                let Some(e) = opt else {
                    return None;
                };
                let CVal::Num(reg) = self.closure_expr(e, d + 1)? else {
                    return None;
                };
                let ret = self.table.as_ref()?.frames.last()?.ret_reg;
                if let Some(ret) = ret {
                    if reg != ret {
                        self.emit(Op::Copy(reg, ret))?;
                    }
                } else {
                    self.table.as_mut()?.frames.last_mut()?.ret_reg = Some(reg);
                }
                // Top-level returns terminate the body; no code follows the
                // last emitted statement, so fallthrough is the return.
                self.table.as_mut()?.frames.last_mut()?.terminated = true;
                Some(())
            }
            JsStmt::If(if_stmt) => self.closure_if(if_stmt, d + 1),
            _ => None,
        }
    }

    fn closure_body(&mut self, body: &[JsStmt], d: usize) -> Option<()> {
        for st in body {
            if self.closure_frame_terminated() {
                break;
            }
            self.closure_stmt(st, d + 1)?;
        }
        Some(())
    }

    fn initial_field_value(&self, key: ReceiverKey, prop: &str) -> Option<f64> {
        let ReceiverKey::Single(oid) = key else {
            return None;
        };
        let slot = self.rt.heap[oid.0].props.get(prop)?;
        if slot.accessor {
            return None;
        }
        match slot.value {
            JsVal::Number(v) => Some(v),
            _ => None,
        }
    }

    fn main_direct_receiver(&mut self, object: &JsExpr) -> Option<ReceiverRef> {
        let JsExpr::Ident(name) = object else {
            return None;
        };
        let (_, &JsVal::Object(oid), _, _) = self.binding(&name.name)? else {
            return None;
        };
        let obj = &self.rt.heap[oid.0];
        if !matches!(obj.kind, ObjectKind::Ordinary)
            || oid == self.rt.global_obj
            || obj.shape_id() == 0
        {
            return None;
        }
        let idx = self.add_table_object(oid)?;
        let idx_reg = self.const_reg(idx as f64)?;
        if let Some(table) = self.table.as_mut() {
            if !table
                .direct_bindings
                .iter()
                .any(|(n, id)| n.as_str() == name.name.as_ref() && *id == oid)
            {
                table.direct_bindings.push((name.name.to_string(), oid));
            }
        }
        Some(ReceiverRef {
            key: ReceiverKey::Single(oid),
            idx_reg,
        })
    }

    pub(super) fn main_field_read(&mut self, object: &JsExpr, prop: &str) -> Option<Reg> {
        if self.table.is_none() {
            return None;
        }
        let recv = self.main_direct_receiver(object)?;
        self.field_read_for_receiver(&recv, prop)
    }

    pub(super) fn main_field_assign(
        &mut self,
        m: &MemberExpr,
        op: Option<JsBinOp>,
        value: &'a JsExpr,
        d: usize,
    ) -> Option<Reg> {
        if self.table.is_none() {
            return None;
        }
        let recv = self.main_direct_receiver(&m.object)?;
        let val = self.number(value, d + 1)?;
        let old_value = self.initial_field_value(recv.key, &m.prop);
        let new = if let Some(op) = op {
            let old = self.field_read_for_receiver(&recv, &m.prop)?;
            self.binary(op, old, val)?
        } else {
            val
        };
        if op.is_some()
            && let Some(v) = old_value
        {
            self.plan.regs[new as usize] = v;
            if let ReceiverKey::Single(oid) = recv.key {
                let table = self.table.as_mut()?;
                if !table
                    .initial_store_regs
                    .iter()
                    .any(|(o, p, r)| *o == oid && p == &m.prop && *r == new)
                {
                    table
                        .initial_store_regs
                        .push((oid, m.prop.clone(), new));
                }
            }
        }
        self.register_field_store(&recv, &m.prop, new)?;
        self.emit(Op::CommitStores)?;
        Some(new)
    }

    pub(super) fn main_field_update(
        &mut self,
        m: &MemberExpr,
        delta: f64,
        prefix: bool,
        _d: usize,
    ) -> Option<Reg> {
        if self.table.is_none() {
            return None;
        }
        let recv = self.main_direct_receiver(&m.object)?;
        let old_value = self.initial_field_value(recv.key, &m.prop);
        let old = self.field_read_for_receiver(&recv, &m.prop)?;
        let by = self.const_reg(delta)?;
        let new = self.binary(JsBinOp::Add, old, by)?;
        if let Some(v) = old_value {
            self.plan.regs[new as usize] = v;
            if let ReceiverKey::Single(oid) = recv.key {
                let table = self.table.as_mut()?;
                if !table
                    .initial_store_regs
                    .iter()
                    .any(|(o, p, r)| *o == oid && p == &m.prop && *r == new)
                {
                    table
                        .initial_store_regs
                        .push((oid, m.prop.clone(), new));
                }
            }
        }
        self.register_field_store(&recv, &m.prop, new)?;
        self.emit(Op::CommitStores)?;
        Some(if prefix { new } else { old })
    }

    pub(super) fn table_call(&mut self, call: &'a CallExpr, d: usize) -> Option<Reg> {
        let _ = d;
        if !call.args.is_empty() {
            return None;
        }
        let JsExpr::Index {
            object,
            index,
            optional: false,
            ..
        } = &call.callee
        else {
            return None;
        };
        let (JsExpr::Ident(arr), JsExpr::Ident(idx)) = (&**object, &**index) else {
            return None;
        };
        {
            let table = self.table.as_ref()?;
            if !table.frames.is_empty() || !table.ctx.is_empty() {
                return None;
            }
            if table.array_name.as_str() != arr.name.as_ref() {
                return None;
            }
        }
        let (_, &JsVal::Object(id), _, _) = self.binding(&arr.name)? else {
            return None;
        };
        if id != self.table.as_ref()?.array_id {
            return None;
        }
        let (index_reg, ast) = {
            let inner = self.inner_loops.last()?;
            if inner.counter.as_str() != idx.name.as_ref() {
                return None;
            }
            (inner.reg, Arc::clone(&self.table.as_ref()?.fn_ast))
        };
        self.table.as_mut()?.ctx.push(TableCtx {
            index_reg,
            col_regs: Vec::new(),
            overrides: Vec::new(),
            read_cache: Vec::new(),
            branch_depth: 0,
        });
        self.table.as_mut()?.frames.push(ClosureFnFrame {
            locals: Vec::new(),
            ret_reg: None,
            terminated: false,
            capture: true,
        });
        let result = self.closure_body(&ast.body, d + 1);
        let frame = self.table.as_mut()?.frames.pop()?;
        self.table.as_mut()?.ctx.pop()?;
        result?;
        if !frame.terminated {
            return None;
        }
        Some(frame.ret_reg?)
    }

    pub(super) fn compile_nested_for(&mut self, f: &'a ForStmt, d: usize) -> Option<()> {
        if !self.inner_loops.is_empty() || f.label.is_some() {
            return None;
        }
        let Some(JsStmt::VarDecl {
            kind: VarKind::Var | VarKind::Let,
            decls,
        }) = &f.init
        else {
            return None;
        };
        if decls.len() != 1 {
            return None;
        }
        let (BindingPattern::Ident(counter), Some(init_expr)) = &decls[0] else {
            return None;
        };
        let JsExpr::Number(init_val) = init_expr else {
            return None;
        };
        if init_val.to_bits() != 0f64.to_bits() {
            return None;
        }
        let Some(JsExpr::Binary(cmp, l, r)) = &f.cond else {
            return None;
        };
        if !matches!(cmp, JsBinOp::Lt | JsBinOp::Le) {
            return None;
        }
        let JsExpr::Ident(counter_l) = &**l else {
            return None;
        };
        if counter_l.name.as_ref() != counter.as_str() {
            return None;
        }
        let (limit_val, is_len) = match &**r {
            JsExpr::Number(v) => (*v, false),
            JsExpr::Member(m) if !m.optional && m.prop == "length" => {
                let JsExpr::Ident(n) = &m.object else {
                    return None;
                };
                let table = self.table.as_ref()?;
                if table.array_name.as_str() != n.name.as_ref() {
                    return None;
                }
                (table.len as f64, true)
            }
            _ => return None,
        };
        if !limit_val.is_finite() {
            return None;
        }
        let bound = self.table.as_ref().map(|t| t.len as f64);
        if let Some(len) = bound {
            if *cmp == JsBinOp::Lt {
                if limit_val > len {
                    return None;
                }
            } else if limit_val >= len || is_len {
                return None;
            }
        } else if limit_val > 8192.0 {
            return None;
        }
        let Some(step) = &f.step else {
            return None;
        };
        let step_ok = match step {
            JsExpr::Update { target, delta, .. } => {
                matches!(&**target, JsExpr::Ident(n) if n.name.as_ref() == counter.as_str())
                    && delta.to_bits() == 1f64.to_bits()
            }
            JsExpr::Assign {
                op: JsAssignOp::Add,
                target,
                value,
                ..
            } => {
                matches!(&**target, JsExpr::Ident(n) if n.name.as_ref() == counter.as_str())
                    && matches!(&**value, JsExpr::Number(v) if v.to_bits() == 1f64.to_bits())
            }
            _ => false,
        };
        if !step_ok {
            return None;
        }
        let guaranteed = match *cmp {
            JsBinOp::Lt => limit_val > 0.0,
            _ => limit_val >= 0.0,
        };
        let i_reg = self.reg(0.0)?;
        let zero = self.const_reg(0.0)?;
        let one = self.const_reg(1.0)?;
        let limit_reg = self.const_reg(limit_val)?;
        let cond_reg = self.reg(0.0)?;
        let comp_reg = if guaranteed { None } else { Some(self.reg(0.0)?) };
        self.emit(Op::Copy(zero, i_reg))?;
        if let Some(comp_reg) = comp_reg {
            let prev_completion = self.plan.completion;
            if let Completion::Number(prev) = prev_completion
                && prev != comp_reg
            {
                self.emit(Op::Copy(prev, comp_reg))?;
            }
        }
        let mut written = Vec::new();
        collect_written_idents(&f.body, &mut written);
        let mut links: Vec<(usize, Reg)> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for name in written {
            if name == counter.as_str() || seen.contains(&name) {
                continue;
            }
            seen.push(name);
            let si = match self.scalar(name) {
                Some(s) => s,
                None => self.var_scalar(name)?,
            };
            if !self.plan.scalars[si].writable {
                return None;
            }
            let current = self.plan.scalars[si].current;
            let lreg = self.reg(0.0)?;
            self.emit(Op::Copy(current, lreg))?;
            self.loop_locals.push(LoopLocal {
                name: name.to_string(),
                reg: lreg,
                writable: true,
            });
            links.push((si, lreg));
        }
        self.loop_locals.push(LoopLocal {
            name: counter.clone(),
            reg: i_reg,
            writable: false,
        });
        self.inner_loops.push(InnerLoop {
            counter: counter.clone(),
            reg: i_reg,
        });
        let prev_inner_completion = self.inner_completion;
        self.inner_completion = comp_reg;
        let head = self.here();
        self.emit(Op::Arithmetic(*cmp, i_reg, limit_reg, cond_reg))?;
        let jfalse = self.emit_jump_if_false(cond_reg)?;
        let body_result = self.statement(&f.body, d + 1);
        if body_result.is_some() {
            self.emit(Op::Arithmetic(JsBinOp::Add, i_reg, one, i_reg))?;
            let back = self.emit_jump()?;
            self.patch_jump_to(back, head)?;
        }
        self.inner_completion = prev_inner_completion;
        self.inner_loops.pop()?;
        self.loop_locals.pop()?;
        if body_result.is_none() {
            return None;
        }
        for (si, _) in &links {
            self.loop_locals.pop();
            let _ = si;
        }
        for (si, lreg) in links {
            self.plan.scalars[si].current = lreg;
        }
        let exit = self.here();
        self.patch_jump_to(jfalse, exit)?;
        let reset_regs = self.table.as_ref()?.column_store_idx_regs.clone();
        if !reset_regs.is_empty() {
            let dump = self.table.as_ref()?.objects.len() as f64;
            let dump_reg = self.const_reg(dump)?;
            for reg in reset_regs {
                self.emit(Op::Copy(dump_reg, reg))?;
            }
        }
        if let Some(comp_reg) = comp_reg {
            self.plan.completion = Completion::Number(comp_reg);
        }
        Some(())
    }

    pub(super) fn bind_table_template(
        &self,
        arr_id: ObjId,
        tpl: &ClosureTableTemplate,
    ) -> Option<(Vec<Sequence>, usize)> {
        let rt = &*self.rt;
        if !rt.frames.proxies.is_empty() {
            return None;
        }
        let meta = &tpl.meta;
        let obj = &rt.heap[arr_id.0];
        let ObjectKind::Array(items) = &obj.kind else {
            return None;
        };
        if obj.sparse_len() != 0
            || obj.has_holes()
            || !obj.props.is_empty()
            || items.len() != meta.len
            || meta.len != meta.entries.len()
        {
            return None;
        }
        let mut envs = Vec::with_capacity(meta.len);
        for (i, item) in items.iter().enumerate() {
            let JsVal::Object(fnid) = item else {
                return None;
            };
            let f = &rt.heap[fnid.0];
            let ObjectKind::Function(JsFunction::User { ast, closure, extra }) = &f.kind else {
                return None;
            };
            if extra.is_some()
                || !Arc::ptr_eq(ast, &meta.fn_ast)
                || *closure != meta.entries[i].env
            {
                return None;
            }
            env_chain_clean_rt(rt, *closure, None)?;
            envs.push(*closure);
        }
        for (name, oid) in &meta.direct_bindings {
            let (_, &JsVal::Object(id), _, _) = self.binding(name)? else {
                return None;
            };
            if id != *oid {
                return None;
            }
        }
        for (name, fnid) in &meta.call_targets {
            if global_user_function_rt(rt, name)? != *fnid {
                return None;
            }
            for env in &envs {
                env_chain_clean_rt(rt, *env, Some(name))?;
            }
        }
        for col in &meta.columns {
            if col.objects.len() != meta.len {
                return None;
            }
            for (i, env) in envs.iter().enumerate() {
                if lookup_captured_object_rt(rt, *env, &col.name)? != col.objects[i] {
                    return None;
                }
            }
        }
        for a in &meta.absent {
            let objects: Vec<ObjId> = match a.receiver {
                ReceiverKey::Column(col) => meta.columns.get(col)?.objects.clone(),
                ReceiverKey::Single(oid) => vec![oid],
            };
            for oid in objects {
                if a.own_undefined {
                    let slot = rt.heap[oid.0].props.get(a.prop.as_str())?;
                    if slot.accessor || !matches!(slot.value, JsVal::Undefined) {
                        return None;
                    }
                } else {
                    if rt.heap[oid.0].props.contains_key(a.prop.as_str()) {
                        return None;
                    }
                    proto_chain_absent_rt(rt, oid, &a.prop)?;
                }
            }
        }
        for (i, &oid) in meta.objects.iter().enumerate() {
            let o = &rt.heap[oid.0];
            if !matches!(o.kind, ObjectKind::Ordinary)
                || o.shape_id() != meta.shapes[i]
                || o.proto() != meta.protos[i]
            {
                return None;
            }
        }
        let n = meta.objects.len();
        let mut arrays = Vec::with_capacity(tpl.arrays.len());
        let mut inspected = n + envs.len() + meta.columns.len() * meta.len;
        for desc in &tpl.arrays {
            match desc {
                ClosureArrayDesc::Column { col, values } => {
                    let column = meta.columns.get(*col)?;
                    if values.len() != meta.len {
                        return None;
                    }
                    let _ = column;
                    arrays.push(Sequence {
                        id: None,
                        elements: Elements::Properties(values.to_vec()),
                        length: meta.len,
                        writable: false,
                        growable: false,
                    });
                }
                ClosureArrayDesc::Field {
                    prop,
                    present,
                    kinds,
                    written,
                } => {
                    if present.len() != n || kinds.len() != n {
                        return None;
                    }
                    let mut field = FieldTable::new(prop.to_string());
                    for i in 0..n {
                        let oid = meta.objects[i];
                        let o = &rt.heap[oid.0];
                        if present[i] {
                            let slot = o.props.get(prop.as_ref())?;
                            if slot.accessor {
                                return None;
                            }
                            let (value, kind) = match slot.value {
                                JsVal::Number(v) => (v, FieldKind::Number),
                                JsVal::Bool(b) => (f64::from(b), FieldKind::Bool),
                                _ => return None,
                            };
                            if kind != kinds[i] {
                                return None;
                            }
                            if *written && (kind != FieldKind::Number || !slot.writable) {
                                return None;
                            }
                            field.push(value, kind, Some(oid));
                        } else {
                            if o.props.contains_key(prop.as_ref()) {
                                return None;
                            }
                            field.push(0.0, FieldKind::Number, None);
                        }
                    }
                    field.written = *written;
                    arrays.push(Sequence {
                        id: None,
                        elements: Elements::FieldTable(field),
                        length: n,
                        writable: true,
                        growable: false,
                    });
                    inspected = inspected.saturating_add(n);
                }
            }
        }
        if arrays.len() != meta.columns.len() + meta.fields.len() {
            return None;
        }
        Some((arrays, inspected.min(8192)))
    }
}

fn lookup_captured_object_rt(rt: &JsRuntime, env: EnvId, name: &str) -> Option<ObjId> {
    let mut scope = Some(env);
    let mut found = None;
    while let Some(id) = scope {
        if rt.modules.alias(id, name) {
            return None;
        }
        let e = &rt.envs[id.0];
        if let Some(b) = e.bindings.get(name) {
            if b.uninitialized {
                return None;
            }
            let JsVal::Object(oid) = b.val else {
                return None;
            };
            found = Some(oid);
            break;
        }
        if id == rt.global_env {
            break;
        }
        scope = e.parent;
    }
    let oid = found?;
    matches!(rt.heap[oid.0].kind, ObjectKind::Ordinary).then_some(oid)
}

fn env_chain_clean_rt(rt: &JsRuntime, env: EnvId, shadow: Option<&str>) -> Option<()> {
    let mut scope = Some(env);
    while let Some(id) = scope {
        let e = &rt.envs[id.0];
        if e.with_object || e.with_active || e.may_eval {
            return None;
        }
        if let Some(name) = shadow
            && id != rt.global_env
            && e.bindings.contains_key(name)
        {
            return None;
        }
        if id == rt.global_env {
            return Some(());
        }
        scope = e.parent;
    }
    None
}

fn global_user_function_rt(rt: &JsRuntime, name: &str) -> Option<ObjId> {
    let prop = rt.heap[rt.global_obj.0].props.get(name)?;
    if prop.accessor {
        return None;
    }
    let JsVal::Object(fnid) = prop.value else {
        return None;
    };
    if let Some(binding) = rt.envs[rt.global_env.0].bindings.get(name) {
        if binding.uninitialized || !matches!(binding.val, JsVal::Object(id) if id == fnid) {
            return None;
        }
    }
    let obj = &rt.heap[fnid.0];
    let ObjectKind::Function(JsFunction::User {
        ast,
        closure,
        extra,
    }) = &obj.kind
    else {
        return None;
    };
    if extra.is_some()
        || ast.is_arrow
        || ast.is_async
        || ast.is_generator
        || ast.constructor.is_some()
        || !ast.simple_params
    {
        return None;
    }
    if ast
        .source
        .as_ref()
        .is_some_and(|s| s.needs_arguments || s.needs_target || s.may_eval)
    {
        return None;
    }
    env_chain_clean_rt(rt, *closure, None)?;
    Some(fnid)
}

fn proto_chain_absent_rt(rt: &JsRuntime, oid: ObjId, prop: &str) -> Option<()> {
    let mut proto = rt.heap[oid.0].proto();
    let mut depth = 0usize;
    while let Some(pid) = proto {
        let p = &rt.heap[pid.0];
        if !matches!(p.kind, ObjectKind::Ordinary) || p.props.contains_key(prop) {
            return None;
        }
        proto = p.proto();
        depth += 1;
        if depth > 64 {
            return None;
        }
    }
    Some(())
}

fn objects_count(arr: &Sequence) -> usize {
    match &arr.elements {
        Elements::FieldTable(t) => t.objects.len(),
        _ => 0,
    }
}
