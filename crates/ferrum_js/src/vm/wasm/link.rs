//! Module linkage and host calls. An instance is traced from each exported
//! function. References stored by WebAssembly are handles into the same
//! managed heap, never raw Rust pointers.
use super::objects::{self, from_wasm_in, to_wasm_in};
use super::*;
use ferrum_wasm::{TableRefKind, WasmImports, WasmInstance};
use std::cell::Cell;
use std::collections::HashMap;

pub struct Instance {
    pub(super) vm: WasmInstance,
    exports: ObjId,
    roots: Vec<ObjId>,
    pub(super) gc_wrappers: RefCell<HashMap<u32, ObjId>>,
    pub(super) gc_imported: RefCell<HashMap<(ObjId, u32), u32>>,
    /// Retained JS exception values referenced by live `exn_heap` handles.
    pub(super) js_exceptions: RefCell<HashMap<u32, JsVal>>,
    next_js_exn: Cell<u32>,
    invoke_depth: Cell<u32>,
}

pub(in crate::vm) fn trace(kind: &ObjectKind, mut mark: impl FnMut(ObjId)) {
    let reference = |value: Option<u32>, mark: &mut dyn FnMut(ObjId)| {
        if let Some(slot) = value
            && slot != objects::UNDEFINED
        {
            mark(ObjId::new(slot as usize))
        }
    };
    match kind {
        ObjectKind::WasmInstance(i) => {
            mark(i.exports);
            for &root in &i.roots {
                mark(root);
            }
            for &wrapper in i.gc_wrappers.borrow().values() {
                mark(wrapper);
            }
            for val in i.js_exceptions.borrow().values() {
                if let JsVal::Object(oid) = *val {
                    mark(oid);
                }
            }
            i.vm.trace_extern_refs(|slot| reference(Some(slot), &mut mark));
        }
        ObjectKind::WasmTable(t) => {
            let elems = t.elements.borrow();
            let kinds = t.kinds.borrow();
            for (idx, &v) in elems.iter().enumerate() {
                let kind = kinds
                    .get(idx)
                    .copied()
                    .unwrap_or_else(|| TableRefKind::default_for(t.elem_type));
                if kind == TableRefKind::Ref {
                    reference(v, &mut mark);
                }
            }
            t.trace_extern_refs(|slot| reference(Some(slot), &mut mark));
        }
        ObjectKind::WasmGlobal(g) => {
            if let WasmVal::Ref(v) = *g.value.borrow() {
                reference(v, &mut mark);
            }
            g.trace_extern_refs(|slot| reference(Some(slot), &mut mark));
        }
        ObjectKind::WasmException(exn) => {
            for v in &exn.payload {
                if let WasmVal::Ref(r) = *v {
                    reference(r, &mut mark);
                }
            }
            exn.trace_extern_refs(|slot| reference(Some(slot), &mut mark));
        }
        ObjectKind::WasmExtern(JsVal::Object(o)) => mark(*o),
        ObjectKind::WasmGcRef { instance, .. } => mark(*instance),
        _ => {}
    }
}

pub(super) fn exports(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    if let JsVal::Object(id) = t
        && let ObjectKind::WasmInstance(i) = &rt.heap[id.0].kind
    {
        return Ok(JsVal::Object(i.exports));
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Instance"))
}

pub(super) fn wasm_signature(rt: &JsRuntime, func: ObjId) -> Option<(u32, &[ferrum_wasm::SubType])> {
    if let ObjectKind::Function(JsFunction::WasmExport(w)) = &rt.heap[func.0].kind
        && let ObjectKind::WasmInstance(store) = &rt.heap[w.instance.0].kind
    {
        let tidx = store.vm.func_type_idx(w.index)?;
        return Some((tidx, store.vm.type_defs()));
    }
    None
}

fn imported_global(
    rt: &mut JsRuntime,
    v: &JsVal,
    ty: ferrum_wasm::GlobalType,
) -> Result<(ObjId, WasmGlobal), JsVal> {
    if let JsVal::Object(o) = v
        && let ObjectKind::WasmGlobal(g) = &rt.heap[o.0].kind
    {
        return Ok((*o, g.clone()));
    }
    if ty.mutable
        || !matches!(
            (ty.val_type, v),
            (ValType::I32 | ValType::F32 | ValType::F64, JsVal::Number(_))
                | (ValType::I64, JsVal::BigInt(_))
                | (ValType::ExternRef | ValType::FuncRef | ValType::Ref(..), _)
        )
    {
        return Err(rt.throw_str("LinkError: incompatible WebAssembly global import"));
    }
    let item_owner = if let JsVal::Object(oid) = v
        && let ObjectKind::WasmGcRef { instance, .. } = rt.heap[oid.0].kind
    {
        Some(instance)
    } else {
        None
    };
    let value = to_wasm_in(rt, item_owner, ty.val_type, v)
        .map_err(|_| rt.throw_str("LinkError: invalid WebAssembly global import"))?;
    let entry = match (value, item_owner) {
        (WasmVal::GcRef(Some(id)), Some(inst)) => {
            let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
            };
            store.vm.gc_rc(id).map(ferrum_wasm::GcFieldVal::Gc)
        }
        (WasmVal::Ref(Some(slot)), Some(inst)) => {
            let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
            };
            Some(ferrum_wasm::GcFieldVal::Extern {
                owner_id: store.vm.owner_id(),
                slot,
            })
        }
        _ => objects::extern_i31_entry(ty.val_type, v),
    };
    let global = WasmGlobal::new_with_entry(ty, value, entry);
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces[objects::GLOBAL]),
        ObjectKind::WasmGlobal(global.clone()),
    );
    if let Some(inst) = item_owner {
        rt.set_hidden(id, "%wasm_instance%", JsVal::Object(inst));
    }
    Ok((id, global))
}

pub(super) fn instantiate(rt: &mut JsRuntime, m: Rc<WasmModule>, imports: Option<&JsVal>) -> Value {
    let mut inputs = WasmImports::new();
    let mut roots = Vec::new();
    let mut tables = Vec::new();
    let mut memories = Vec::new();
    let mut globals = Vec::new();
    let mut tags = Vec::new();
    let mut functions = HashMap::<u32, ObjId>::new();
    let mut types = Vec::new();
    for (i, e) in m.imports.iter().enumerate() {
        let JsVal::Object(_) = imports.unwrap_or(&JsVal::Undefined) else {
            return Err(rt.throw_str("TypeError: missing WebAssembly import object"));
        };
        let ns = rt.get_prop(imports.unwrap(), &symbols::escape(&e.module))?;
        if !matches!(ns, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: WebAssembly import namespace must be an object"));
        }
        let v = rt.get_prop(&ns, &symbols::escape(&e.name))?;
        let key = (e.module.clone(), e.name.clone());
        match (e.kind.clone(), v) {
            (ImportKind::Func(t), JsVal::Object(o)) if rt.is_callable(o) => {
                if m.func_sig(t).is_none() {
                    return Err(rt.throw_str("LinkError: invalid function import type"));
                }
                if let Some((actual_tidx, actual_defs)) = wasm_signature(rt, o) {
                    if !ferrum_wasm::is_type_subtype_across(
                        actual_tidx,
                        actual_defs,
                        t,
                        &m.type_defs,
                    ) {
                        return Err(rt.throw_str("LinkError: incompatible function signature"));
                    }
                    functions.insert(types.len() as u32, o);
                }
                types.push(t);
                roots.push(o);
                inputs.external.insert(i, o.0);
            }
            (ImportKind::Memory(lim), JsVal::Object(o)) => {
                let ObjectKind::WasmMemory(mem) = &rt.heap[o.0].kind else {
                    return Err(rt.throw_str("LinkError: expected a WebAssembly.Memory"));
                };
                if lim.memory64 != mem.memory64 {
                    return Err(rt.throw_str("LinkError: memory address type mismatch"));
                }
                inputs.memories.insert(key, mem.clone());
                memories.push(o);
            }
            (ImportKind::Table(_), JsVal::Object(o)) => {
                let ObjectKind::WasmTable(tab) = &rt.heap[o.0].kind else {
                    return Err(rt.throw_str("LinkError: expected a WebAssembly.Table"));
                };
                inputs.tables.insert(key, tab.clone());
                tables.push(o);
            }
            (ImportKind::Global(ty), v) => {
                let (id, g) = imported_global(rt, &v, ty)?;
                inputs.globals.insert(key, g);
                globals.push(id);
            }
            (ImportKind::Tag(t), JsVal::Object(o)) => {
                let expected = m
                    .func_sig(t)
                    .ok_or_else(|| rt.throw_str("LinkError: invalid tag import type"))?;
                let ObjectKind::WasmTag(tag) = &rt.heap[o.0].kind else {
                    return Err(rt.throw_str("LinkError: expected a WebAssembly.Tag"));
                };
                if !tag.matches_sig_across(expected, &m.type_defs) {
                    return Err(rt.throw_str("LinkError: incompatible tag signature"));
                }
                inputs.tags.insert(key, tag.clone());
                tags.push(o);
            }
            _ => return Err(rt.throw_str("LinkError: missing or incompatible WebAssembly import")),
        }
    }
    let instance = rt.alloc_obj(Some(instance_proto(rt)), ObjectKind::Ordinary);
    types.extend_from_slice(&m.func_types);
    // Only functions whose address can be observed require JS wrappers.
    // Allocate before element initialization so the table sees stable handles.
    let mut expose = |index: u32| {
        functions.entry(index).or_insert_with(|| {
            let id = rt.alloc_obj(
                Some(rt.function_proto),
                ObjectKind::Function(JsFunction::wasm_export(instance, index, index.to_string())),
            );
            let length = m
                .func_sig(types[index as usize])
                .map_or(0, |f| f.params.len());
            rt.heap[id.0].native_length = length.min(255) as u8;
            if length > 255 {
                rt.set_hidden(id, "length", JsVal::Number(length as f64));
                rt.heap[id.0].props.get_mut("length").unwrap().writable = false;
            }
            id
        });
    };
    for e in &m.exports {
        if let ExportKind::Func(i) = e.kind {
            expose(i)
        }
    }
    for elem in &m.elements {
        for &i in elem.func_indices.iter().flatten() {
            expose(i)
        }
        if let Some(exprs) = &elem.exprs {
            for expr in exprs {
                for ins in expr {
                    if let ferrum_wasm::types::Instr::RefFunc(i) = ins {
                        expose(*i)
                    }
                }
            }
        }
    }
    for (_, code) in &m.globals {
        for ins in code {
            if let ferrum_wasm::types::Instr::RefFunc(i) = ins {
                expose(*i)
            }
        }
    }
    for body in &m.codes {
        for ins in &body.code {
            if let ferrum_wasm::types::Instr::RefFunc(i) = ins {
                expose(*i)
            }
        }
    }
    inputs.function_refs = Some(functions.iter().map(|(&i, o)| (i, o.0 as u32)).collect());
    let vm = WasmInstance::link(m.clone(), inputs).map_err(|message| {
        let kind = if message.contains("out of") {
            "RuntimeError"
        } else {
            "LinkError"
        };
        rt.throw_str(format!("{kind}: {message}"))
    })?;
    for &t_id in &tables {
        if let ObjectKind::WasmTable(tab) = &rt.heap[t_id.0].kind {
            let slots: Vec<u32> = tab.elements.borrow().iter().copied().flatten().collect();
            for slot in slots {
                objects::register_wasm_func_meta(rt, &vm, slot);
            }
        }
    }
    for &g_id in &globals {
        if let ObjectKind::WasmGlobal(g) = &rt.heap[g_id.0].kind
            && let WasmVal::Ref(Some(slot)) = *g.value.borrow()
        {
            objects::register_wasm_func_meta(rt, &vm, slot);
        }
    }
    for mem in &vm.memories[memories.len()..] {
        memories.push(rt.alloc_obj(
            Some(rt.dom_interfaces[objects::MEMORY]),
            ObjectKind::WasmMemory(mem.clone()),
        ));
    }
    for table in &vm.tables[tables.len()..] {
        let obj = rt.alloc_obj(
            Some(rt.dom_interfaces[objects::TABLE]),
            ObjectKind::WasmTable(table.clone()),
        );
        rt.set_hidden(obj, "%wasm_instance%", JsVal::Object(instance));
        tables.push(obj);
    }
    for global in &vm.globals[globals.len()..] {
        let obj = rt.alloc_obj(
            Some(rt.dom_interfaces[objects::GLOBAL]),
            ObjectKind::WasmGlobal(global.clone()),
        );
        rt.set_hidden(obj, "%wasm_instance%", JsVal::Object(instance));
        globals.push(obj);
    }
    for tag in &vm.tags[tags.len()..] {
        tags.push(rt.alloc_obj(
            Some(rt.dom_interfaces[objects::TAG]),
            ObjectKind::WasmTag(tag.clone()),
        ));
    }
    let exports = rt.alloc_obj(None, ObjectKind::Ordinary);
    for e in &m.exports {
        let o = match e.kind {
            ExportKind::Func(i) => functions[&i],
            ExportKind::Table(i) => tables[i as usize],
            ExportKind::Memory(i) => memories[i as usize],
            ExportKind::Global(i) => globals[i as usize],
            ExportKind::Tag(i) => tags[i as usize],
        };
        rt.set_prop_raw(exports, &symbols::escape(&e.name), JsVal::Object(o));
    }
    rt.heap[exports.0].extensible = false;
    rt.heap[exports.0].props.for_each_mut(|slot| {
        slot.writable = false;
        slot.configurable = false
    });
    roots.extend(functions.into_values());
    roots.extend(memories);
    roots.extend(tables);
    roots.extend(globals);
    roots.extend(tags);
    rt.heap[instance.0].kind = ObjectKind::WasmInstance(Rc::new(Instance {
        vm,
        exports,
        roots,
        gc_wrappers: RefCell::new(HashMap::new()),
        gc_imported: RefCell::new(HashMap::new()),
        js_exceptions: RefCell::new(HashMap::new()),
        next_js_exn: Cell::new(0),
        invoke_depth: Cell::new(0),
    }));
    if let Some(i) = m.start {
        invoke(rt, instance, i, &[])?;
    }
    Ok(JsVal::Object(instance))
}

fn record_js_exception(store: &Rc<Instance>, err: JsVal) -> Result<u32, WasmExecError> {
    let h = store.next_js_exn.get();
    let Some(next) = h.checked_add(1) else {
        return Err(WasmExecError::Trap(String::from(
            "JS exception handle space exhausted",
        )));
    };
    store.next_js_exn.set(next);
    store.js_exceptions.borrow_mut().insert(h, err);
    Ok(h)
}

fn prune_js_exns(store: &Rc<Instance>) {
    if store.invoke_depth.get() == 0 {
        let live = store.vm.retained_js_handles();
        store
            .js_exceptions
            .borrow_mut()
            .retain(|h, _| live.contains(h));
    }
}

fn wrap_js_error(rt: &JsRuntime, store: &Rc<Instance>, e: JsVal) -> WasmExecError {
    let handle = match record_js_exception(store, e.clone()) {
        Ok(h) => h,
        Err(trap) => return trap,
    };
    if let JsVal::Object(oid) = &e
        && let ObjectKind::WasmException(exn) = &rt.heap[oid.0].kind
    {
        let mut wrapped = (**exn).clone();
        wrapped.js_handle = Some(handle);
        return WasmExecError::Exception(Rc::new(wrapped));
    }
    WasmExecError::Exception(Rc::new(WasmException {
        tag: Rc::new(WasmTag::js_sentinel()),
        payload: Vec::new(),
        gc_payload: Vec::new(),
        js_handle: Some(handle),
    }))
}

fn host(
    rt: &mut JsRuntime,
    instance: ObjId,
    caller_store: &Rc<Instance>,
    func: ObjId,
    exp_tidx: u32,
    sig: &FuncType,
    args: &[WasmVal],
) -> Result<Vec<WasmVal>, WasmExecError> {
    // Direct cross-instance Wasm -> Wasm dispatch preserves native `v128`, GC refs,
    // `exnref`, and ownership-aware exception payloads without crossing JS.
    if let ObjectKind::Function(JsFunction::WasmExport(w)) = &rt.heap[func.0].kind {
        let callee_inst = w.instance;
        let callee_idx = w.index;
        let callee_store = match &rt.heap[callee_inst.0].kind {
            ObjectKind::WasmInstance(cs) => cs.clone(),
            _ => {
                return Err(WasmExecError::Trap(String::from(
                    "invalid WebAssembly instance",
                )));
            }
        };
        let Some(actual_tidx) = callee_store.vm.func_type_idx(callee_idx) else {
            return Err(WasmExecError::Trap(String::from(
                "invalid WebAssembly callee function",
            )));
        };
        if !ferrum_wasm::is_type_subtype_across(
            actual_tidx,
            callee_store.vm.type_defs(),
            exp_tidx,
            caller_store.vm.type_defs(),
        ) {
            return Err(WasmExecError::Trap(String::from(
                "WebAssembly indirect call signature mismatch",
            )));
        }
        let callee_sig = callee_store.vm.func_type(callee_idx).ok_or_else(|| {
            WasmExecError::Trap(String::from("invalid WebAssembly callee signature"))
        })?;
        let mut translated = Vec::with_capacity(args.len());
        for (&val, &expected_ty) in args.iter().zip(&callee_sig.params) {
            if let WasmVal::Ref(Some(addr)) = val {
                callee_store.vm.copy_func_meta_from(&caller_store.vm, addr);
            }
            translated.push(
                callee_store
                    .vm
                    .translate_val_from(&caller_store.vm, val, expected_ty)
                    .map_err(WasmExecError::Trap)?,
            );
        }
        let res = invoke_raw(rt, callee_inst, &callee_store, callee_idx, &translated);
        let ret = match res {
            Ok(vals) => {
                prune_js_exns(&callee_store);
                vals
            }
            Err(WasmExecError::Exception(exn)) => {
                let forwarded = if let Some(callee_h) = exn.js_handle
                    && let Some(orig) = callee_store.js_exceptions.borrow().get(&callee_h).cloned()
                {
                    let mut wrapped = (*exn).clone();
                    wrapped.js_handle = Some(record_js_exception(caller_store, orig)?);
                    Rc::new(wrapped)
                } else {
                    exn
                };
                prune_js_exns(&callee_store);
                return Err(WasmExecError::Exception(forwarded));
            }
            Err(err) => {
                prune_js_exns(&callee_store);
                return Err(err);
            }
        };
        let mut out = Vec::with_capacity(ret.len());
        for (&val, &expected_ty) in ret.iter().zip(&sig.results) {
            if let WasmVal::Ref(Some(addr)) = val {
                caller_store.vm.copy_func_meta_from(&callee_store.vm, addr);
            }
            out.push(
                caller_store
                    .vm
                    .translate_val_from(&callee_store.vm, val, expected_ty)
                    .map_err(WasmExecError::Trap)?,
            );
        }
        return Ok(out);
    }
    if let Some(msg) = sig
        .params
        .iter()
        .chain(&sig.results)
        .find_map(|&ty| objects::js_boundary_error(ty))
    {
        let err = rt.throw_str(msg);
        return Err(wrap_js_error(rt, caller_store, err));
    }
    let mut js_args = Vec::with_capacity(args.len());
    for &v in args {
        js_args.push(from_wasm_in(rt, Some(instance), v).map_err(|e| wrap_js_error(rt, caller_store, e))?);
    }
    let ret = rt
        .call_function(func, JsVal::Undefined, &js_args)
        .map_err(|e| wrap_js_error(rt, caller_store, e))?;
    match sig.results.as_slice() {
        [] => Ok(Vec::new()),
        [ty] => Ok(vec![
            to_wasm_in(rt, Some(instance), *ty, &ret)
                .map_err(|e| wrap_js_error(rt, caller_store, e))?,
        ]),
        types => {
            let items = rt
                .iterable_to_vec(&ret)
                .map_err(|e| wrap_js_error(rt, caller_store, e))?;
            if items.len() != types.len() {
                let err = rt.throw_str("TypeError: wrong number of WebAssembly results");
                return Err(wrap_js_error(rt, caller_store, err));
            }
            types
                .iter()
                .zip(&items)
                .map(|(&ty, v)| {
                    to_wasm_in(rt, Some(instance), ty, v)
                        .map_err(|e| wrap_js_error(rt, caller_store, e))
                })
                .collect()
        }
    }
}

fn invoke_raw(
    rt: &mut JsRuntime,
    instance: ObjId,
    store: &Rc<Instance>,
    index: u32,
    input: &[WasmVal],
) -> Result<Vec<WasmVal>, WasmExecError> {
    let can_block = rt.workers.dedicated();
    #[cfg(feature = "conformance")]
    let can_block = can_block || rt.test_agent.as_ref().is_some_and(|a| a.can_block);
    // Retain exact thrown JS values (including WebAssembly.Exception tags & JS object identity)
    // on the owning Instance so `exnref` globals survive across invocations and GC cycles.
    let prev_depth = store.invoke_depth.get();
    store.invoke_depth.set(prev_depth.saturating_add(1));
    let result = store.vm.call_with_eh(
        index,
        input,
        50_000_000,
        can_block,
        crate::interrupt::requested,
        |slot, exp_tidx, ty, vals| host(rt, instance, store, ObjId::new(slot), exp_tidx, ty, vals),
    );
    store.invoke_depth.set(prev_depth);
    result
}

pub(in crate::vm) fn invoke(
    rt: &mut JsRuntime,
    instance: ObjId,
    index: u32,
    args: &[JsVal],
) -> Value {
    let ObjectKind::WasmInstance(i) = &rt.heap[instance.0].kind else {
        return Err(rt.throw_str("RuntimeError: incomplete WebAssembly instance"));
    };
    let store = i.clone();
    let sig = store
        .vm
        .func_type(index)
        .ok_or_else(|| rt.throw_str("RuntimeError: invalid function"))?;
    if let Some(msg) = sig
        .params
        .iter()
        .chain(&sig.results)
        .find_map(|&ty| objects::js_boundary_error(ty))
    {
        return Err(rt.throw_str(msg));
    }
    let mut input = Vec::with_capacity(sig.params.len());
    for (n, &ty) in sig.params.iter().enumerate() {
        input.push(to_wasm_in(
            rt,
            Some(instance),
            ty,
            args.get(n).unwrap_or(&JsVal::Undefined),
        )?);
    }
    let results = match invoke_raw(rt, instance, &store, index, &input) {
        Ok(vals) => vals,
        Err(WasmExecError::Trap(e)) => {
            prune_js_exns(&store);
            return Err(rt.throw_str(format!("RuntimeError: {e}")));
        }
        Err(WasmExecError::Exception(exn)) => {
            let out_err = if let Some(handle) = exn.js_handle
                && let Some(orig) = store.js_exceptions.borrow().get(&handle).cloned()
            {
                orig
            } else {
                JsVal::Object(objects::alloc_exception(rt, exn, None, Some(instance)))
            };
            prune_js_exns(&store);
            return Err(out_err);
        }
    };
    prune_js_exns(&store);
    Ok(match results.as_slice() {
        [] => JsVal::Undefined,
        [v] => from_wasm_in(rt, Some(instance), *v)?,
        many => {
            let mut values = Vec::with_capacity(many.len());
            for &v in many {
                values.push(from_wasm_in(rt, Some(instance), v)?);
            }
            JsVal::Object(rt.alloc_array(values))
        }
    })
}
