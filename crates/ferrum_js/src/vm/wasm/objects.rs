//! JS-facing store objects and explicit conversions at the host boundary,
//! including Memory64 (`address: "i64"`), `WebAssembly.Tag`, and `WebAssembly.Exception`.
use super::*;
use ferrum_wasm::{GcFieldVal, GcObject, GlobalType, HeapType, Limits, TableType};
pub(super) const MEMORY: &str = "%WebAssembly.Memory.prototype%";
pub(super) const TABLE: &str = "%WebAssembly.Table.prototype%";
pub(super) const GLOBAL: &str = "%WebAssembly.Global.prototype%";
pub(super) const TAG: &str = "%WebAssembly.Tag.prototype%";
pub(super) const EXCEPTION: &str = "%WebAssembly.Exception.prototype%";
pub(super) const UNDEFINED: u32 = u32::MAX;

pub(super) fn install(rt: &mut JsRuntime, ns: ObjId) {
    create_class(rt, ns, "Memory", "WebAssembly.Memory", MEMORY, make_memory);
    create_class(rt, ns, "Table", "WebAssembly.Table", TABLE, make_table);
    create_class(rt, ns, "Global", "WebAssembly.Global", GLOBAL, make_global);
    create_class(rt, ns, "Tag", "WebAssembly.Tag", TAG, make_tag);
    let exn_ctor = create_class(
        rt,
        ns,
        "Exception",
        "WebAssembly.Exception",
        EXCEPTION,
        make_exception,
    );
    rt.heap[exn_ctor.0].native_length = 2;
    let mp = rt.dom_interfaces[MEMORY];
    let gp = rt.dom_interfaces[GLOBAL];
    let tp = rt.dom_interfaces[TABLE];
    let tagp = rt.dom_interfaces[TAG];
    let exnp = rt.dom_interfaces[EXCEPTION];
    rt.native_getter(mp, "buffer", "get buffer", memory_buffer);
    rt.native_getter(tp, "length", "get length", table_length);
    rt.native_getter(gp, "value", "get value", global_value);
    rt.native_getter(exnp, "stack", "get stack", exn_stack);
    let setter = rt.alloc_native_fn("set value", set_global);
    rt.heap[setter.0].constructible = false;
    rt.heap[setter.0].native_length = 1;
    rt.heap[gp.0].accessor("value", setter, false, false);
    for (owner, name, length, f) in [
        (mp, "grow", 1, memory_grow as NativeFn),
        (tp, "get", 1, table_get),
        (tp, "set", 2, table_set),
        (tp, "grow", 1, table_grow),
        (gp, "valueOf", 0, global_value),
        (tagp, "type", 0, tag_type),
        (exnp, "is", 1, exn_is),
        (exnp, "getArg", 2, exn_get_arg),
    ] {
        rt.set_native_method(owner, name, f);
        if let JsVal::Object(id) = rt.heap[owner.0].props[name].value {
            rt.heap[id.0].native_length = length;
        }
    }
}

fn u32_index(rt: &mut JsRuntime, v: Option<&JsVal>) -> Result<u32, JsVal> {
    let v = rt.number_checked(v.unwrap_or(&JsVal::Undefined))?.trunc();
    if !(0.0..=u32::MAX as f64).contains(&v) {
        return Err(rt.throw_str("TypeError: WebAssembly index out of range"));
    }
    Ok(v as u32)
}

fn u64_bigint_index(rt: &mut JsRuntime, v: Option<&JsVal>) -> Result<u64, JsVal> {
    let bi = rt.to_bigint(v.unwrap_or(&JsVal::Undefined), false)?;
    bi.as_i128()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| rt.throw_str("TypeError: WebAssembly i64 index out of range"))
}

fn descriptor(rt: &mut JsRuntime, args: &[JsVal]) -> Value {
    if let Some(v @ JsVal::Object(_)) = args.first() {
        return Ok(v.clone());
    }
    Err(rt.throw_str("TypeError: WebAssembly descriptor must be an object"))
}

fn limits(rt: &mut JsRuntime, desc: &JsVal, allow_mem64: bool) -> Result<Limits, JsVal> {
    let address = rt.get_prop(desc, "address")?;
    let memory64 = if matches!(address, JsVal::Undefined) {
        false
    } else {
        match &*rt.checked_text(&address)? {
            "i32" => false,
            "i64" if allow_mem64 => true,
            _ => return Err(rt.throw_str("TypeError: unsupported WebAssembly address type")),
        }
    };
    let initial = rt.get_prop(desc, "initial")?;
    let maximum = rt.get_prop(desc, "maximum")?;
    let (min, max) = if memory64 {
        let min = u64_bigint_index(rt, Some(&initial))?;
        let max = if matches!(maximum, JsVal::Undefined) {
            None
        } else {
            Some(u64_bigint_index(rt, Some(&maximum))?)
        };
        (min, max)
    } else {
        let min = u64::from(u32_index(rt, Some(&initial))?);
        let max = if matches!(maximum, JsVal::Undefined) {
            None
        } else {
            Some(u64::from(u32_index(rt, Some(&maximum))?))
        };
        (min, max)
    };
    if max.is_some_and(|n| n < min) {
        return Err(rt.throw_str("RangeError: maximum below initial size"));
    }
    Ok(Limits {
        min,
        max,
        shared: false,
        memory64,
    })
}

fn make_memory(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let mut lim = limits(rt, &desc, true)?;
    lim.shared = rt.get_prop(&desc, "shared")?.to_bool();
    if lim.shared && lim.max.is_none() {
        return Err(rt.throw_str("TypeError: shared WebAssembly.Memory requires a maximum"));
    }
    let mem = WasmMemory::new_with_limits(lim)
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))?;
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[MEMORY]),
        ObjectKind::WasmMemory(mem),
    )))
}

fn memory(rt: &mut JsRuntime, t: JsVal) -> Result<(ObjId, WasmMemory), JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmMemory(m) = &rt.heap[o.0].kind
    {
        return Ok((o, m.clone()));
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Memory"))
}

fn memory_buffer(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let (oid, mem) = memory(rt, t)?;
    if let Some(block) = mem.shared_block() {
        let byte_len = mem.byte_len();
        if let Some(&(sab, cached_len)) = rt.wasm_shared_buffers.get(&oid)
            && cached_len == byte_len
        {
            return Ok(JsVal::Object(sab));
        }
        let sab = rt.register_buffer(Storage::wrap_fixed(block.clone(), byte_len), None);
        rt.wasm_shared_buffers.insert(oid, (sab, byte_len));
        return Ok(JsVal::Object(sab));
    }
    let ab = rt.register_buffer(mem.data().into(), None);
    rt.buffer_limits.entry(ab).or_default().wasm_detached = Some(mem.detach_flag());
    Ok(JsVal::Object(ab))
}

fn memory_grow(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (_, m) = memory(rt, t)?;
    if m.memory64 {
        let delta = u64_bigint_index(rt, args.first())?;
        let old = m.grow(delta);
        if old < 0 {
            return Err(rt.throw_str("RangeError: WebAssembly.Memory.grow failed"));
        }
        Ok(JsVal::BigInt(BigInt::signed(old)))
    } else {
        let delta = u64::from(u32_index(rt, args.first())?);
        let old = m.grow(delta);
        if old < 0 {
            return Err(rt.throw_str("RangeError: WebAssembly.Memory.grow failed"));
        }
        Ok(JsVal::Number(old as f64))
    }
}

fn parse_val_type(rt: &mut JsRuntime, name: &str, table: bool) -> Result<ValType, JsVal> {
    Ok(match name {
        "anyfunc" => ValType::FuncRef,
        "externref" => ValType::ExternRef,
        "anyref" => ValType::Ref(HeapType::Any, true),
        "eqref" => ValType::Ref(HeapType::Eq, true),
        "i31ref" => ValType::Ref(HeapType::I31, true),
        "structref" => ValType::Ref(HeapType::Struct, true),
        "arrayref" => ValType::Ref(HeapType::Array, true),
        "exnref" => ValType::Ref(HeapType::Exn, true),
        "i32" if !table => ValType::I32,
        "i64" if !table => ValType::I64,
        "f32" if !table => ValType::F32,
        "f64" if !table => ValType::F64,
        "v128" if !table => ValType::V128,
        _ => return Err(rt.throw_str("TypeError: invalid WebAssembly value type")),
    })
}

fn val_type_name(ty: ValType) -> &'static str {
    match ty {
        ValType::I32 => "i32",
        ValType::I64 => "i64",
        ValType::F32 => "f32",
        ValType::F64 => "f64",
        ValType::V128 => "v128",
        ValType::FuncRef => "anyfunc",
        ValType::ExternRef => "externref",
        ValType::Ref(HeapType::Any, _) => "anyref",
        ValType::Ref(HeapType::Eq, _) => "eqref",
        ValType::Ref(HeapType::I31, _) => "i31ref",
        ValType::Ref(HeapType::Struct, _) => "structref",
        ValType::Ref(HeapType::Array, _) => "arrayref",
        ValType::Ref(HeapType::Exn | HeapType::NoExn, _) => "exnref",
        ValType::Ref(HeapType::Func | HeapType::NoFunc, _) => "anyfunc",
        ValType::Ref(HeapType::Extern | HeapType::NoExtern, _) => "externref",
        ValType::Ref(..) => "anyref",
    }
}

fn type_name(rt: &mut JsRuntime, desc: &JsVal, table: bool) -> Result<ValType, JsVal> {
    let name = rt.get_prop(desc, if table { "element" } else { "value" })?;
    let text = rt.checked_text(&name)?;
    parse_val_type(rt, &text, table)
}

pub(super) fn gc_owner(rt: &JsRuntime, v: &JsVal) -> Option<ObjId> {
    if let JsVal::Object(oid) = v
        && let ObjectKind::WasmGcRef { instance, .. } = rt.heap[oid.0].kind
    {
        Some(instance)
    } else {
        None
    }
}

pub(super) fn gc_entry_for_val(
    rt: &mut JsRuntime,
    ty: ValType,
    v: &JsVal,
    val: WasmVal,
    item_owner: Option<ObjId>,
) -> Result<Option<GcFieldVal>, JsVal> {
    Ok(match (val, item_owner) {
        (WasmVal::GcRef(Some(id)), Some(inst)) => {
            let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
            };
            store.vm.gc_rc(id).map(GcFieldVal::Gc)
        }
        (WasmVal::Ref(Some(slot)), Some(inst)) => {
            let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
            };
            Some(GcFieldVal::Extern {
                owner_id: store.vm.owner_id(),
                slot,
            })
        }
        (WasmVal::Ref(Some(slot)), None) if matches!(ty, ValType::Ref(HeapType::Any, _)) => {
            Some(GcFieldVal::Gc(Rc::new(GcObject::ExternWrap {
                owner_id: 0,
                slot: Some(slot),
            })))
        }
        _ => extern_i31_entry(ty, v),
    })
}

fn lookup_gc_wrapper(rt: &JsRuntime, rc: &Rc<GcObject>) -> Option<ObjId> {
    let ptr = Rc::as_ptr(rc) as usize;
    let (weak, oid) = rt.wasm_gc_wrappers.get(&ptr)?;
    if weak.upgrade().is_some_and(|w| Rc::ptr_eq(&w, rc))
        && oid.0 < rt.heap.len()
        && matches!(rt.heap[oid.0].kind, ObjectKind::WasmGcRef { .. })
    {
        Some(*oid)
    } else {
        None
    }
}

fn from_gc_entry(rt: &mut JsRuntime, fv: &GcFieldVal) -> Result<JsVal, JsVal> {
    match fv {
        GcFieldVal::Scalar(v) => from_wasm_in(rt, None, *v),
        GcFieldVal::Extern { slot, .. } => from_wasm_in(rt, None, WasmVal::Ref(Some(*slot))),
        GcFieldVal::LocalExn { .. } => {
            Err(rt.throw_str("TypeError: exnref values cannot be converted at JS boundary"))
        }
        GcFieldVal::Gc(rc) => match rc.as_ref() {
            GcObject::ExternWrap { slot, .. } => from_wasm_in(rt, None, WasmVal::Ref(*slot)),
            GcObject::ExternOfAny { val } => from_gc_entry(rt, val),
            GcObject::Struct { .. } | GcObject::Array { .. } => lookup_gc_wrapper(rt, rc)
                .map(JsVal::Object)
                .ok_or_else(|| {
                    rt.throw_str(
                        "TypeError: cannot expose unowned WebAssembly GC reference to JavaScript",
                    )
                }),
        },
    }
}

fn import_gc_for_instance(
    rt: &mut JsRuntime,
    inst: ObjId,
    owner: ObjId,
    oid: ObjId,
    id: u32,
    ht: HeapType,
) -> Result<u32, JsVal> {
    if owner == inst {
        return Ok(id);
    }
    let (store, owner_store) = match (&rt.heap[inst.0].kind, &rt.heap[owner.0].kind) {
        (ObjectKind::WasmInstance(s), ObjectKind::WasmInstance(os)) => (s.clone(), os.clone()),
        _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
    };
    let cached = store.gc_imported.borrow().get(&(owner, id)).copied();
    if let Some(local_id) = cached {
        return Ok(local_id);
    }
    let local_id = store
        .vm
        .import_gc_ref(&owner_store.vm, id, ht)
        .map_err(|e| rt.throw_str(format!("TypeError: {e}")))?;
    store.gc_imported.borrow_mut().insert((owner, id), local_id);
    store.gc_wrappers.borrow_mut().insert(local_id, oid);
    Ok(local_id)
}

pub(super) fn js_to_i31(v: &JsVal) -> Option<i32> {
    match v {
        JsVal::Number(n)
            if n.is_finite()
                && n.fract() == 0.0
                && !(*n == 0.0 && n.is_sign_negative())
                && (-1_073_741_824.0..=1_073_741_823.0).contains(n) =>
        {
            Some((*n as i32) & 0x7FFF_FFFF)
        }
        _ => None,
    }
}

fn extern_i31_entry(ty: ValType, v: &JsVal) -> Option<GcFieldVal> {
    if matches!(ty, ValType::ExternRef | ValType::Ref(HeapType::Extern, _)) {
        js_to_i31(v).map(|x| {
            GcFieldVal::Gc(Rc::new(GcObject::ExternOfAny {
                val: GcFieldVal::Scalar(WasmVal::I31(x)),
            }))
        })
    } else {
        None
    }
}

fn wrap_extern_special(
    rt: &mut JsRuntime,
    instance: ObjId,
    v: &JsVal,
) -> Option<Result<WasmVal, JsVal>> {
    if let JsVal::Object(oid) = v
        && let ObjectKind::WasmGcRef { instance: owner, id } = rt.heap[oid.0].kind
    {
        return Some((|| {
            let local_id = import_gc_for_instance(rt, instance, owner, *oid, id, HeapType::Any)?;
            let store = match &rt.heap[instance.0].kind {
                ObjectKind::WasmInstance(store) => store.clone(),
                _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
            };
            store
                .vm
                .wrap_any_as_extern(local_id)
                .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))
        })());
    }
    if let Some(i31) = js_to_i31(v) {
        return Some((|| {
            let store = match &rt.heap[instance.0].kind {
                ObjectKind::WasmInstance(store) => store.clone(),
                _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
            };
            store
                .vm
                .wrap_i31_as_extern(i31)
                .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))
        })());
    }
    None
}

pub(super) fn js_boundary_error(ty: ValType) -> Option<&'static str> {
    match ty {
        ValType::V128 => Some("TypeError: v128 values cannot be converted at JS boundary"),
        ValType::Ref(HeapType::Exn | HeapType::NoExn, _) => {
            Some("TypeError: exnref values cannot be converted at JS boundary")
        }
        _ => None,
    }
}

pub(super) fn register_wasm_func_meta(
    rt: &JsRuntime,
    vm: &ferrum_wasm::WasmInstance,
    obj_slot: u32,
) {
    if obj_slot == UNDEFINED || (obj_slot as usize) >= rt.heap.len() {
        return;
    }
    if let ObjectKind::Function(JsFunction::WasmExport(w)) = &rt.heap[obj_slot as usize].kind
        && let ObjectKind::WasmInstance(src_store) = &rt.heap[w.instance.0].kind
        && let Some(tidx) = src_store.vm.func_type_idx(w.index)
    {
        vm.register_foreign_func(obj_slot, src_store.vm.type_defs_rc(), tidx);
    }
}

fn register_func_ref(rt: &JsRuntime, instance: Option<ObjId>, slot: Option<u32>) {
    let (Some(inst), Some(obj_slot)) = (instance, slot) else {
        return;
    };
    if let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind {
        register_wasm_func_meta(rt, &store.vm, obj_slot);
    }
}

pub(super) fn to_wasm_in(
    rt: &mut JsRuntime,
    instance: Option<ObjId>,
    ty: ValType,
    v: &JsVal,
) -> Result<WasmVal, JsVal> {
    to_wasm_with_types(rt, instance, None, ty, v)
}

pub(super) fn to_wasm_with_types(
    rt: &mut JsRuntime,
    instance: Option<ObjId>,
    expected_types: Option<&[ferrum_wasm::SubType]>,
    ty: ValType,
    v: &JsVal,
) -> Result<WasmVal, JsVal> {
    Ok(match ty {
        ValType::I32 => WasmVal::I32(JsVal::Number(rt.number_checked(v)?).to_i32()),
        ValType::I64 => WasmVal::I64(rt.to_bigint(v, false)?.modulo64() as i64),
        ValType::F32 => WasmVal::F32(rt.number_checked(v)? as f32),
        ValType::F64 => WasmVal::F64(rt.number_checked(v)?),
        ValType::V128 => {
            return Err(rt.throw_str("TypeError: v128 values cannot be converted at JS boundary"));
        }
        ValType::FuncRef => {
            let slot = reference(rt, ty, Some(v))?;
            register_func_ref(rt, instance, slot);
            WasmVal::Ref(slot)
        }
        ValType::ExternRef => {
            if let Some(inst) = instance
                && let Some(res) = wrap_extern_special(rt, inst, v)
            {
                return res;
            }
            WasmVal::Ref(reference(rt, ty, Some(v))?)
        }
        ValType::Ref(HeapType::Exn | HeapType::NoExn, _) => {
            return Err(rt.throw_str("TypeError: exnref values cannot be converted at JS boundary"));
        }
        ValType::Ref(HeapType::I31, nullable) => {
            if matches!(v, JsVal::Null) && nullable {
                WasmVal::GcRef(None)
            } else if let Some(i31) = js_to_i31(v) {
                WasmVal::I31(i31)
            } else {
                return Err(rt.throw_str(
                    "TypeError: expected a signed 31-bit integer for i31ref",
                ));
            }
        }
        ValType::Ref(ht, nullable) => {
            let (is_func, expected_func_tidx) = match ht {
                HeapType::Func => (true, None),
                HeapType::NoFunc => {
                    if matches!(v, JsVal::Null) && nullable {
                        return Ok(WasmVal::Ref(None));
                    }
                    return Err(rt.throw_str("TypeError: expected null for nofunc"));
                }
                HeapType::TypeIdx(t) => {
                    let is_fn = if let Some(defs) = expected_types {
                        matches!(
                            defs.get(t as usize).map(|d| &d.composite),
                            Some(ferrum_wasm::CompositeType::Func(_))
                        )
                    } else {
                        instance.is_some_and(|inst| {
                            matches!(
                                &rt.heap[inst.0].kind,
                                ObjectKind::WasmInstance(store) if store.vm.is_func_type(t)
                            )
                        })
                    };
                    (is_fn, is_fn.then_some(t))
                }
                _ => (false, None),
            };
            if matches!(v, JsVal::Null) {
                if nullable {
                    return Ok(match ht {
                        HeapType::Func
                        | HeapType::NoFunc
                        | HeapType::Extern
                        | HeapType::NoExtern => WasmVal::Ref(None),
                        HeapType::Exn | HeapType::NoExn => WasmVal::ExnRef(None),
                        HeapType::TypeIdx(_) if is_func => WasmVal::Ref(None),
                        _ => WasmVal::GcRef(None),
                    });
                }
                return Err(rt.throw_str(
                    "TypeError: null is not allowed for non-nullable WebAssembly reference",
                ));
            }
            if is_func {
                let slot = reference(rt, ValType::FuncRef, Some(v))?;
                if slot.is_none() && !nullable {
                    return Err(rt.throw_str(
                        "TypeError: expected a non-null WebAssembly function reference",
                    ));
                }
                if let (Some(exp_tidx), Some(obj_slot)) = (expected_func_tidx, slot) {
                    let func_obj = ObjId::new(obj_slot as usize);
                    let Some((actual_tidx, actual_defs)) =
                        super::link::wasm_signature(rt, func_obj)
                    else {
                        return Err(rt.throw_str(
                            "TypeError: expected a matching WebAssembly function reference",
                        ));
                    };
                    let expected_defs = if let Some(defs) = expected_types {
                        defs
                    } else if let Some(inst) = instance {
                        match &rt.heap[inst.0].kind {
                            ObjectKind::WasmInstance(store) => store.vm.type_defs(),
                            _ => {
                                return Err(
                                    rt.throw_str("RuntimeError: invalid WebAssembly instance"),
                                );
                            }
                        }
                    } else {
                        return Err(rt.throw_str(
                            "TypeError: expected a matching WebAssembly function reference",
                        ));
                    };
                    if !ferrum_wasm::is_type_subtype_across(
                        actual_tidx,
                        actual_defs,
                        exp_tidx,
                        expected_defs,
                    ) {
                        return Err(rt.throw_str(
                            "TypeError: incompatible WebAssembly function reference signature",
                        ));
                    }
                }
                register_func_ref(rt, instance, slot);
                return Ok(WasmVal::Ref(slot));
            }
            if matches!(ht, HeapType::Extern) {
                if let Some(inst) = instance
                    && let Some(res) = wrap_extern_special(rt, inst, v)
                {
                    return res;
                }
                return Ok(WasmVal::Ref(reference(rt, ValType::ExternRef, Some(v))?));
            }
            if matches!(ht, HeapType::NoExtern | HeapType::None) {
                return Err(rt.throw_str("TypeError: expected null reference"));
            }
            if let JsVal::Object(oid) = v
                && let ObjectKind::WasmGcRef { instance: owner, id } = rt.heap[oid.0].kind
            {
                let Some(inst) = instance else {
                    return Err(rt.throw_str(
                        "TypeError: WebAssembly GC reference cannot be used without owning instance",
                    ));
                };
                if let (Some(defs), HeapType::TypeIdx(t)) = (expected_types, ht) {
                    let local_id = if owner == inst {
                        id
                    } else {
                        import_gc_for_instance(rt, inst, owner, *oid, id, HeapType::Any)?
                    };
                    let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                        return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
                    };
                    let Some(rc) = store.vm.gc_rc(local_id) else {
                        return Err(rt.throw_str("TypeError: invalid WebAssembly GC reference"));
                    };
                    let matched = match rc.as_ref() {
                        GcObject::Struct {
                            type_defs,
                            type_idx,
                            ..
                        }
                        | GcObject::Array {
                            type_defs,
                            type_idx,
                            ..
                        } => ferrum_wasm::is_type_subtype_across(*type_idx, type_defs, t, defs),
                        _ => false,
                    };
                    if !matched {
                        return Err(
                            rt.throw_str("TypeError: WebAssembly GC reference type mismatch"),
                        );
                    }
                    return Ok(WasmVal::GcRef(Some(local_id)));
                }
                let local_id = import_gc_for_instance(rt, inst, owner, *oid, id, ht)?;
                let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind else {
                    return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
                };
                let candidate = WasmVal::GcRef(Some(local_id));
                if !store.vm.matches_heap_type(candidate, ht, nullable) {
                    return Err(rt.throw_str(
                        "TypeError: WebAssembly GC reference type mismatch",
                    ));
                }
                return Ok(candidate);
            }
            if matches!(ht, HeapType::Any | HeapType::Eq)
                && let Some(i31) = js_to_i31(v)
            {
                return Ok(WasmVal::I31(i31));
            }
            if matches!(ht, HeapType::Any) {
                let ext = reference(rt, ValType::ExternRef, Some(v))?;
                if let Some(inst) = instance {
                    let store = match &rt.heap[inst.0].kind {
                        ObjectKind::WasmInstance(store) => store.clone(),
                        _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
                    };
                    store
                        .vm
                        .wrap_extern_ref(ext)
                        .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?
                } else {
                    WasmVal::Ref(ext)
                }
            } else {
                return Err(rt.throw_str(
                    "TypeError: expected a matching WebAssembly GC reference",
                ));
            }
        }
    })
}

pub(super) fn from_wasm_in(
    rt: &mut JsRuntime,
    instance: Option<ObjId>,
    v: WasmVal,
) -> Result<JsVal, JsVal> {
    Ok(match v {
        WasmVal::I64(i) => JsVal::BigInt(BigInt::signed(i)),
        WasmVal::I31(i) => JsVal::Number(((i << 1) >> 1) as f64),
        WasmVal::V128(_) => {
            return Err(rt.throw_str("TypeError: v128 values cannot be converted at JS boundary"));
        }
        WasmVal::Ref(None) | WasmVal::GcRef(None) => JsVal::Null,
        WasmVal::Ref(Some(UNDEFINED)) => JsVal::Undefined,
        WasmVal::Ref(Some(index)) => {
            let o = ObjId::new(index as usize);
            if let ObjectKind::WasmExtern(v) = &rt.heap[o.0].kind {
                return Ok(v.clone());
            }
            JsVal::Object(o)
        }
        WasmVal::GcRef(Some(id)) => {
            let Some(inst) = instance else {
                return Err(rt.throw_str(
                    "TypeError: cannot expose unowned WebAssembly GC reference to JavaScript",
                ));
            };
            let (unwrapped, unwrapped_any, existing, gc_rc) = match &rt.heap[inst.0].kind {
                ObjectKind::WasmInstance(store) => (
                    store.vm.unwrap_extern_ref(id),
                    store.vm.unwrap_extern_of_any(id),
                    store.gc_wrappers.borrow().get(&id).copied(),
                    store.vm.gc_rc(id),
                ),
                _ => {
                    return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance"));
                }
            };
            if let Some(ext) = unwrapped {
                return from_wasm_in(rt, instance, WasmVal::Ref(ext));
            }
            if let Some(res) = unwrapped_any {
                let inner = res.map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
                return from_wasm_in(rt, instance, inner);
            }
            if let Some(ref rc) = gc_rc
                && let Some(oid) = lookup_gc_wrapper(rt, rc)
            {
                return Ok(JsVal::Object(oid));
            }
            if let Some(oid) = existing {
                if let Some(ref rc) = gc_rc {
                    rt.wasm_gc_wrappers
                        .insert(Rc::as_ptr(rc) as usize, (Rc::downgrade(rc), oid));
                }
                return Ok(JsVal::Object(oid));
            }
            let oid = rt.alloc_obj(None, ObjectKind::WasmGcRef { instance: inst, id });
            rt.heap[oid.0].extensible = false;
            if let ObjectKind::WasmInstance(store) = &rt.heap[inst.0].kind {
                store.gc_wrappers.borrow_mut().insert(id, oid);
            }
            if let Some(rc) = gc_rc {
                rt.wasm_gc_wrappers
                    .insert(Rc::as_ptr(&rc) as usize, (Rc::downgrade(&rc), oid));
            }
            JsVal::Object(oid)
        }
        WasmVal::ExnRef(_) => {
            return Err(rt.throw_str("TypeError: exnref values cannot be converted at JS boundary"));
        }
        _ => JsVal::Number(v.to_f64_lossy()),
    })
}

fn reference(rt: &mut JsRuntime, ty: ValType, val: Option<&JsVal>) -> Result<Option<u32>, JsVal> {
    if matches!(val, Some(JsVal::Null)) {
        return Ok(None);
    }
    if ty == ValType::FuncRef {
        if val.is_none() {
            return Ok(None);
        }
        if let Some(JsVal::Object(o)) = val
            && matches!(
                rt.heap[o.0].kind,
                ObjectKind::Function(JsFunction::WasmExport(_))
            )
        {
            return Ok(Some(o.0 as u32));
        }
        return Err(rt.throw_str("TypeError: expected a WebAssembly function or null"));
    }
    let handle = match val {
        None | Some(JsVal::Undefined) => UNDEFINED,
        Some(JsVal::Object(o)) if !o.is_html_dda() => o.0 as u32,
        Some(v) => rt.alloc_obj(None, ObjectKind::WasmExtern(v.clone())).0 as u32,
    };
    Ok(Some(handle))
}

fn make_global(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let mutable = rt.get_prop(&desc, "mutable")?.to_bool();
    let val_type = type_name(rt, &desc, false)?;
    if let Some(msg) = js_boundary_error(val_type) {
        return Err(rt.throw_str(msg));
    }
    let (v, entry) = match args.get(1) {
        None => {
            let def = if val_type == ValType::ExternRef {
                WasmVal::Ref(Some(UNDEFINED))
            } else {
                WasmVal::default_for(val_type)
            };
            (def, None)
        }
        Some(JsVal::Undefined)
            if !matches!(val_type, ValType::ExternRef | ValType::Ref(HeapType::Any | HeapType::Extern, _)) =>
        {
            (WasmVal::default_for(val_type), None)
        }
        Some(arg) => {
            let item_owner = gc_owner(rt, arg);
            let v = to_wasm_in(rt, item_owner, val_type, arg)?;
            let entry = gc_entry_for_val(rt, val_type, arg, v, item_owner)?;
            (v, entry)
        }
    };
    let g = WasmGlobal::new_with_entry(GlobalType { val_type, mutable }, v, entry);
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[GLOBAL]),
        ObjectKind::WasmGlobal(g),
    )))
}

fn owner_instance(rt: &JsRuntime, oid: ObjId) -> Option<ObjId> {
    rt.heap[oid.0]
        .props
        .get("%wasm_instance%")
        .and_then(|slot| match slot.value {
            JsVal::Object(id) => Some(id),
            _ => None,
        })
}

fn global(rt: &mut JsRuntime, t: JsVal) -> Result<(ObjId, WasmGlobal), JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmGlobal(g) = &rt.heap[o.0].kind
    {
        return Ok((o, g.clone()));
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Global"))
}

fn global_value(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let (oid, g) = global(rt, t)?;
    if let Some(msg) = js_boundary_error(g.ty.val_type) {
        return Err(rt.throw_str(msg));
    }
    let owner = owner_instance(rt, oid);
    if let Some(inst) = owner {
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        let value = store
            .vm
            .global_get_val(&g)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
        from_wasm_in(rt, Some(inst), value)
    } else {
        let entry = g.gc_entry.borrow().clone();
        if let Some(fv) = entry {
            from_gc_entry(rt, &fv)
        } else {
            let value = *g.value.borrow();
            from_wasm_in(rt, None, value)
        }
    }
}

fn set_global(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (oid, g) = global(rt, t)?;
    if !g.ty.mutable {
        return Err(rt.throw_str("TypeError: immutable WebAssembly.Global"));
    }
    let owner = owner_instance(rt, oid);
    let arg = args.first().unwrap_or(&JsVal::Undefined);
    if let Some(inst) = owner {
        let v = to_wasm_in(rt, Some(inst), g.ty.val_type, arg)?;
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        store
            .vm
            .global_set_val(&g, v)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
    } else {
        let item_owner = gc_owner(rt, arg);
        let v = to_wasm_in(rt, item_owner, g.ty.val_type, arg)?;
        let entry = gc_entry_for_val(rt, g.ty.val_type, arg, v, item_owner)?;
        *g.value.borrow_mut() = v;
        *g.gc_entry.borrow_mut() = entry;
    }
    Ok(JsVal::Undefined)
}

fn make_table(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let elem_type = type_name(rt, &desc, true)?;
    if let Some(msg) = js_boundary_error(elem_type) {
        return Err(rt.throw_str(msg));
    }
    let limits = limits(rt, &desc, false)?;
    let table = WasmTable::new(TableType { elem_type, limits })
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))?;
    let (init, entry) = match args.get(1) {
        Some(v) => {
            let item_owner = gc_owner(rt, v);
            let init = to_wasm_in(rt, item_owner, elem_type, v)?;
            let entry = gc_entry_for_val(rt, elem_type, v, init, item_owner)?;
            (init, entry)
        }
        None => {
            let init = if elem_type == ValType::ExternRef {
                WasmVal::Ref(Some(UNDEFINED))
            } else {
                WasmVal::default_for(elem_type)
            };
            (init, None)
        }
    };
    let len = table.elements.borrow().len();
    if len > 0 {
        table
            .fill_field(0..len, init, entry)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
    }
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[TABLE]),
        ObjectKind::WasmTable(Box::new(table)),
    )))
}

fn table(rt: &mut JsRuntime, t: JsVal) -> Result<(ObjId, WasmTable), JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmTable(tb) = &rt.heap[o.0].kind
    {
        return Ok((o, tb.as_ref().clone()));
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Table"))
}

fn table_length(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let (_, tb) = table(rt, t)?;
    Ok(JsVal::Number(tb.elements.borrow().len() as f64))
}

fn table_get(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (oid, tb) = table(rt, t)?;
    if let Some(msg) = js_boundary_error(tb.elem_type) {
        return Err(rt.throw_str(msg));
    }
    let owner = owner_instance(rt, oid);
    let idx = u32_index(rt, args.first())?;
    if idx as usize >= tb.elements.borrow().len() {
        return Err(rt.throw_str("RangeError: table index out of bounds"));
    }
    if let Some(inst) = owner {
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        let value = store
            .vm
            .table_get_val(&tb, idx as usize)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
        from_wasm_in(rt, Some(inst), value)
    } else {
        let (raw, kind, entry) = tb
            .get_field(idx as usize)
            .ok_or_else(|| rt.throw_str("RangeError: table index out of bounds"))?;
        if let Some(fv) = entry {
            from_gc_entry(rt, &fv)
        } else {
            from_wasm_in(rt, None, kind.into_val(raw, tb.elem_type))
        }
    }
}

fn table_set(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (oid, tb) = table(rt, t)?;
    let owner = owner_instance(rt, oid);
    let idx = u32_index(rt, args.first())?;
    if idx as usize >= tb.elements.borrow().len() {
        return Err(rt.throw_str("RangeError: table index out of bounds"));
    }
    let arg = args.get(1).unwrap_or(&JsVal::Undefined);
    if let Some(inst) = owner {
        let value = to_wasm_in(rt, Some(inst), tb.elem_type, arg)?;
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        store
            .vm
            .table_set_val(&tb, idx as usize, value)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
    } else {
        let item_owner = gc_owner(rt, arg);
        let value = to_wasm_in(rt, item_owner, tb.elem_type, arg)?;
        let entry = gc_entry_for_val(rt, tb.elem_type, arg, value, item_owner)?;
        tb.set_field(idx as usize, value, entry)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?;
    }
    Ok(JsVal::Undefined)
}

fn table_grow(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (oid, tb) = table(rt, t)?;
    let owner = owner_instance(rt, oid);
    let delta = u32_index(rt, args.first())?;
    let old = if let Some(inst) = owner {
        let value = match args.get(1) {
            Some(v) => to_wasm_in(rt, Some(inst), tb.elem_type, v)?,
            None => {
                if tb.elem_type == ValType::ExternRef {
                    WasmVal::Ref(Some(UNDEFINED))
                } else {
                    WasmVal::default_for(tb.elem_type)
                }
            }
        };
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        store.vm.table_grow_val(&tb, delta, value)
    } else {
        let (value, entry) = match args.get(1) {
            Some(v) => {
                let item_owner = gc_owner(rt, v);
                let value = to_wasm_in(rt, item_owner, tb.elem_type, v)?;
                let entry = gc_entry_for_val(rt, tb.elem_type, v, value, item_owner)?;
                (value, entry)
            }
            None => {
                let value = if tb.elem_type == ValType::ExternRef {
                    WasmVal::Ref(Some(UNDEFINED))
                } else {
                    WasmVal::default_for(tb.elem_type)
                };
                (value, None)
            }
        };
        tb.grow_field(delta, value, entry)
    }
    .ok_or_else(|| rt.throw_str("RangeError: table limit exceeded"))?;
    Ok(JsVal::Number(old as f64))
}

fn read_array_like(
    rt: &mut JsRuntime,
    val: &JsVal,
    expected_len: Option<usize>,
) -> Result<Vec<JsVal>, JsVal> {
    if !matches!(val, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: WebAssembly sequence value must be an object"));
    }
    let len_val = rt.get_prop(val, "length")?;
    if matches!(len_val, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: WebAssembly sequence object has no 'length' property"));
    }
    let len_num = rt.number_checked(&len_val)?;
    if !len_num.is_finite()
        || len_num < 0.0
        || len_num.fract() != 0.0
        || len_num > u32::MAX as f64
    {
        return Err(rt.throw_str(
            "TypeError: WebAssembly sequence length must be a non-negative integer",
        ));
    }
    let len = len_num as usize;
    if let Some(expected) = expected_len
        && len != expected
    {
        return Err(rt.throw_str(
            "TypeError: WebAssembly.Exception payload length does not match tag parameters",
        ));
    }
    if len > 1_000_000 {
        return Err(rt.throw_str("RangeError: WebAssembly sequence length limit exceeded"));
    }
    let mut items = Vec::with_capacity(len);
    for i in 0..len {
        items.push(rt.get_prop(val, &i.to_string())?);
    }
    Ok(items)
}

fn make_tag(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let params_val = rt.get_prop(&desc, "parameters")?;
    let items = read_array_like(rt, &params_val, None)?;
    let mut params = Vec::with_capacity(items.len());
    for item in &items {
        let name = rt.checked_text(item)?;
        params.push(parse_val_type(rt, &name, false)?);
    }
    let tag = Rc::new(WasmTag::new(FuncType {
        params,
        results: Vec::new(),
    }));
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[TAG]),
        ObjectKind::WasmTag(tag),
    )))
}

fn tag(rt: &mut JsRuntime, val: Option<&JsVal>) -> Result<Rc<WasmTag>, JsVal> {
    if let Some(JsVal::Object(o)) = val
        && let ObjectKind::WasmTag(t) = &rt.heap[o.0].kind
    {
        return Ok(t.clone());
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Tag"))
}

fn tag_type(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let t = tag(rt, Some(&t))?;
    let params = t
        .func_type
        .params
        .iter()
        .map(|&vt| JsVal::str(val_type_name(vt)))
        .collect();
    let arr = rt.alloc_array(params);
    let obj = rt.alloc_plain_obj();
    rt.set_prop_raw(obj, "parameters", JsVal::Object(arr));
    Ok(JsVal::Object(obj))
}

pub(super) fn alloc_exception(
    rt: &mut JsRuntime,
    exn: Rc<WasmException>,
    stack: Option<String>,
    owner: Option<ObjId>,
) -> ObjId {
    let id = rt.alloc_obj(
        Some(rt.dom_interfaces[EXCEPTION]),
        ObjectKind::WasmException(exn),
    );
    if let Some(inst) = owner {
        rt.set_hidden(id, "%wasm_instance%", JsVal::Object(inst));
    }
    if let Some(s) = stack {
        rt.set_hidden(id, "%wasm_exn_stack%", JsVal::str(s));
    }
    id
}

fn make_exception(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let tag = tag(rt, args.first())?;
    let values_val = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let items = read_array_like(rt, &values_val, Some(tag.func_type.params.len()))?;
    let mut payload = Vec::with_capacity(items.len());
    let mut gc_payload = Vec::with_capacity(items.len());
    let mut exn_owner: Option<ObjId> = None;
    let expected_types = tag.type_defs.as_deref();
    for (&ty, item) in tag.func_type.params.iter().zip(&items) {
        let item_owner = gc_owner(rt, item);
        if exn_owner.is_none() {
            exn_owner = item_owner;
        }
        let val = to_wasm_with_types(rt, item_owner, expected_types, ty, item)?;
        let fv = gc_entry_for_val(rt, ty, item, val, item_owner)?;
        payload.push(val);
        gc_payload.push(fv);
    }
    let trace_stack = match args.get(2) {
        Some(opts @ JsVal::Object(_)) => rt.get_prop(opts, "traceStack")?.to_bool(),
        Some(JsVal::Undefined | JsVal::Null) | None => false,
        Some(_) => {
            return Err(rt.throw_str(
                "TypeError: WebAssembly.Exception options must be an object",
            ));
        }
    };
    let stack = trace_stack.then(|| crate::errors::capture_stack_string(rt));
    let exn = Rc::new(WasmException {
        tag,
        payload,
        gc_payload,
        js_handle: None,
    });
    Ok(JsVal::Object(alloc_exception(rt, exn, stack, exn_owner)))
}

fn exception(rt: &mut JsRuntime, t: JsVal) -> Result<(ObjId, Rc<WasmException>), JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmException(e) = &rt.heap[o.0].kind
    {
        return Ok((o, e.clone()));
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Exception"))
}

fn exn_is(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (_, exn) = exception(rt, t)?;
    let t = tag(rt, args.first())?;
    Ok(JsVal::Bool(exn.tag.identity == t.identity))
}

fn exn_get_arg(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let (oid, exn) = exception(rt, t)?;
    let t = tag(rt, args.first())?;
    if exn.tag.identity != t.identity {
        return Err(rt.throw_str(
            "TypeError: WebAssembly.Exception does not match the provided tag",
        ));
    }
    let idx = u32_index(rt, args.get(1))? as usize;
    if idx >= exn.payload.len() {
        return Err(rt.throw_str("RangeError: WebAssembly.Exception argument index out of range"));
    }
    let owner = owner_instance(rt, oid);
    let val = if let Some(inst) = owner {
        let store = match &rt.heap[inst.0].kind {
            ObjectKind::WasmInstance(store) => store.clone(),
            _ => return Err(rt.throw_str("RuntimeError: invalid WebAssembly instance")),
        };
        store
            .vm
            .exn_get_arg_val(&exn, idx)
            .map_err(|e| rt.throw_str(format!("RuntimeError: {e}")))?
    } else {
        exn.payload[idx]
    };
    from_wasm_in(rt, owner, val)
}

fn exn_stack(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let (oid, _) = exception(rt, t)?;
    Ok(rt.heap[oid.0]
        .props
        .get("%wasm_exn_stack%")
        .map_or(JsVal::Undefined, |s| s.value.clone()))
}
