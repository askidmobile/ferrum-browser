//! Module linkage and host calls. An instance is traced from each exported
//! function. References stored by WebAssembly are handles into the same
//! managed heap, never raw Rust pointers.
use super::objects::{self, from_wasm, to_wasm};
use super::*;
use ferrum_wasm::{WasmImports, WasmInstance};
use std::collections::HashMap;

pub struct Instance {
    vm: WasmInstance,
    exports: ObjId,
    roots: Vec<ObjId>,
}

pub(in crate::vm) fn trace(kind: &ObjectKind, mut mark: impl FnMut(ObjId)) {
    let mut reference = |value: Option<u32>, mark: &mut dyn FnMut(ObjId)| {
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
            i.vm.trace_extern_refs(|slot| reference(Some(slot), &mut mark));
        }
        ObjectKind::WasmTable(t) => {
            for &v in t.elements.borrow().iter() {
                reference(v, &mut mark);
            }
        }
        ObjectKind::WasmGlobal(g) => {
            if let WasmVal::Ref(v) = *g.value.borrow() {
                reference(v, &mut mark)
            }
        }
        ObjectKind::WasmException(exn) => {
            for v in &exn.payload {
                if let WasmVal::Ref(r) = *v {
                    reference(r, &mut mark);
                }
            }
        }
        ObjectKind::WasmExtern(JsVal::Object(o)) => mark(*o),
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

fn wasm_signature(rt: &JsRuntime, func: ObjId) -> Option<&FuncType> {
    if let ObjectKind::Function(JsFunction::WasmExport(w)) = &rt.heap[func.0].kind
        && let ObjectKind::WasmInstance(store) = &rt.heap[w.instance.0].kind
    {
        return store.vm.func_type(w.index);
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
    let value = to_wasm(rt, ty.val_type, v)
        .map_err(|_| rt.throw_str("LinkError: invalid WebAssembly global import"))?;
    let global = WasmGlobal {
        ty,
        value: Rc::new(RefCell::new(value)),
    };
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces[objects::GLOBAL]),
        ObjectKind::WasmGlobal(global.clone()),
    );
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
                let expected = m
                    .func_sig(t)
                    .ok_or_else(|| rt.throw_str("LinkError: invalid function import type"))?;
                if let Some(sig) = wasm_signature(rt, o) {
                    if sig != expected {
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
                if &tag.func_type != expected {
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
    for mem in &vm.memories[memories.len()..] {
        memories.push(rt.alloc_obj(
            Some(rt.dom_interfaces[objects::MEMORY]),
            ObjectKind::WasmMemory(mem.clone()),
        ));
    }
    for table in &vm.tables[tables.len()..] {
        tables.push(rt.alloc_obj(
            Some(rt.dom_interfaces[objects::TABLE]),
            ObjectKind::WasmTable(table.clone()),
        ));
    }
    for global in &vm.globals[globals.len()..] {
        globals.push(rt.alloc_obj(
            Some(rt.dom_interfaces[objects::GLOBAL]),
            ObjectKind::WasmGlobal(global.clone()),
        ));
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
    rt.heap[instance.0].kind = ObjectKind::WasmInstance(Rc::new(Instance { vm, exports, roots }));
    if let Some(i) = m.start {
        invoke(rt, instance, i, &[])?;
    }
    Ok(JsVal::Object(instance))
}

fn host(
    rt: &mut JsRuntime,
    func: ObjId,
    sig: &FuncType,
    args: &[WasmVal],
) -> Result<Vec<WasmVal>, JsVal> {
    if let Some(actual) = wasm_signature(rt, func)
        && actual != sig
    {
        return Err(rt.throw_str("RuntimeError: WebAssembly indirect call signature mismatch"));
    }
    let js_args: Vec<_> = args.iter().map(|&v| from_wasm(rt, v)).collect();
    let ret = rt.call_function(func, JsVal::Undefined, &js_args)?;
    match sig.results.as_slice() {
        [] => Ok(Vec::new()),
        [ty] => Ok(vec![to_wasm(rt, *ty, &ret)?]),
        types => {
            let items = rt.iterable_to_vec(&ret)?;
            if items.len() != types.len() {
                return Err(rt.throw_str("TypeError: wrong number of WebAssembly results"));
            }
            types
                .iter()
                .zip(&items)
                .map(|(&ty, v)| to_wasm(rt, ty, v))
                .collect()
        }
    }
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
    let mut input = Vec::with_capacity(sig.params.len());
    for (n, &ty) in sig.params.iter().enumerate() {
        input.push(to_wasm(rt, ty, args.get(n).unwrap_or(&JsVal::Undefined))?);
    }
    let can_block = rt.workers.dedicated();
    #[cfg(feature = "conformance")]
    let can_block = can_block || rt.test_agent.as_ref().is_some_and(|a| a.can_block);
    // Preserve exact thrown JS values (including WebAssembly.Exception tags & JS object identity).
    let mut js_exceptions: Vec<JsVal> = Vec::new();
    let result = store.vm.call_with_eh(
        index,
        &input,
        50_000_000,
        can_block,
        crate::interrupt::requested,
        |slot, ty, vals| {
            host(rt, ObjId::new(slot), ty, vals).map_err(|e| {
                if let JsVal::Object(oid) = &e
                    && let ObjectKind::WasmException(exn) = &rt.heap[oid.0].kind
                {
                    return WasmExecError::Exception(exn.clone());
                }
                let handle = js_exceptions.len() as u32;
                js_exceptions.push(e);
                WasmExecError::Exception(Rc::new(WasmException {
                    tag: Rc::new(WasmTag::js_sentinel()),
                    payload: Vec::new(),
                    js_handle: Some(handle),
                }))
            })
        },
    );
    let results = match result {
        Ok(vals) => vals,
        Err(WasmExecError::Trap(e)) => {
            return Err(rt.throw_str(format!("RuntimeError: {e}")));
        }
        Err(WasmExecError::Exception(exn)) => {
            if let Some(handle) = exn.js_handle
                && let Some(orig) = js_exceptions.get(handle as usize)
            {
                return Err(orig.clone());
            }
            return Err(JsVal::Object(objects::alloc_exception(rt, exn, None)));
        }
    };
    Ok(match results.as_slice() {
        [] => JsVal::Undefined,
        [v] => from_wasm(rt, *v),
        many => {
            let values = many.iter().map(|&v| from_wasm(rt, v)).collect();
            JsVal::Object(rt.alloc_array(values))
        }
    })
}
