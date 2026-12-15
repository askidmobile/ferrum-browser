//! JS-facing store objects and explicit conversions at the host boundary.
use super::*;
use ferrum_wasm::{GlobalType, Limits, TableType};
pub(super) const MEMORY: &str = "%WebAssembly.Memory.prototype%";
pub(super) const TABLE: &str = "%WebAssembly.Table.prototype%";
pub(super) const GLOBAL: &str = "%WebAssembly.Global.prototype%";
pub(super) const UNDEFINED: u32 = u32::MAX;

pub(super) fn install(rt: &mut JsRuntime, ns: ObjId) {
    create_class(rt, ns, "Memory", "WebAssembly.Memory", MEMORY, make_memory);
    create_class(rt, ns, "Table", "WebAssembly.Table", TABLE, make_table);
    create_class(rt, ns, "Global", "WebAssembly.Global", GLOBAL, make_global);
    let mp = rt.dom_interfaces[MEMORY];
    let gp = rt.dom_interfaces[GLOBAL];
    let tp = rt.dom_interfaces[TABLE];
    rt.native_getter(mp, "buffer", "get buffer", memory_buffer);
    rt.native_getter(tp, "length", "get length", table_length);
    rt.native_getter(gp, "value", "get value", global_value);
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
fn descriptor(rt: &mut JsRuntime, args: &[JsVal]) -> Value {
    if let Some(v @ JsVal::Object(_)) = args.first() {
        return Ok(v.clone());
    }
    Err(rt.throw_str("TypeError: WebAssembly descriptor must be an object"))
}
fn limits(rt: &mut JsRuntime, desc: &JsVal) -> Result<Limits, JsVal> {
    let address = rt.get_prop(desc, "address")?;
    if !matches!(address, JsVal::Undefined) && &*rt.checked_text(&address)? != "i32" {
        return Err(rt.throw_str("TypeError: unsupported WebAssembly address type"));
    }
    let initial = rt.get_prop(desc, "initial")?;
    let min = u32_index(rt, Some(&initial))?;
    let maximum = rt.get_prop(desc, "maximum")?;
    let max = if matches!(maximum, JsVal::Undefined) {
        None
    } else {
        Some(u32_index(rt, Some(&maximum))?)
    };
    if max.is_some_and(|n| n < min) {
        return Err(rt.throw_str("RangeError: maximum below initial size"));
    }
    Ok(Limits {
        min,
        max,
        shared: false,
    })
}
fn make_memory(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let lim = limits(rt, &desc)?;
    let shared = rt.get_prop(&desc, "shared")?.to_bool();
    let mem = if shared {
        let Some(max) = lim.max else {
            return Err(rt.throw_str("TypeError: shared WebAssembly.Memory requires a maximum"));
        };
        WasmMemory::new_shared(lim.min, max)
            .map_err(|e| rt.throw_str(format!("RangeError: {e}")))?
    } else {
        WasmMemory::new(lim.min, lim.max).map_err(|e| rt.throw_str(format!("RangeError: {e}")))?
    };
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
    let delta = u32_index(rt, args.first())?;
    let old = m.grow(delta);
    if old < 0 {
        return Err(rt.throw_str("RangeError: WebAssembly.Memory.grow failed"));
    }
    Ok(JsVal::Number(old as f64))
}

fn type_name(rt: &mut JsRuntime, desc: &JsVal, table: bool) -> Result<ValType, JsVal> {
    let name = rt.get_prop(desc, if table { "element" } else { "value" })?;
    Ok(match &*rt.checked_text(&name)? {
        "anyfunc" => ValType::FuncRef,
        "externref" => ValType::ExternRef,
        "i32" if !table => ValType::I32,
        "i64" if !table => ValType::I64,
        "f32" if !table => ValType::F32,
        "f64" if !table => ValType::F64,
        _ => return Err(rt.throw_str("TypeError: invalid WebAssembly value type")),
    })
}

pub(super) fn to_wasm(rt: &mut JsRuntime, ty: ValType, v: &JsVal) -> Result<WasmVal, JsVal> {
    Ok(match ty {
        ValType::I32 => WasmVal::I32(JsVal::Number(rt.number_checked(v)?).to_i32()),
        ValType::I64 => WasmVal::I64(rt.to_bigint(v, false)?.modulo64() as i64),
        ValType::F32 => WasmVal::F32(rt.number_checked(v)? as f32),
        ValType::F64 => WasmVal::F64(rt.number_checked(v)?),
        ValType::FuncRef | ValType::ExternRef => WasmVal::Ref(reference(rt, ty, Some(v))?),
    })
}
pub(super) fn from_wasm(rt: &JsRuntime, v: WasmVal) -> JsVal {
    match v {
        WasmVal::I64(i) => JsVal::BigInt(BigInt::signed(i)),
        WasmVal::Ref(None) => JsVal::Null,
        WasmVal::Ref(Some(UNDEFINED)) => JsVal::Undefined,
        WasmVal::Ref(Some(index)) => {
            let o = ObjId::new(index as usize);
            if let ObjectKind::WasmExtern(v) = &rt.heap[o.0].kind {
                return v.clone();
            }
            JsVal::Object(o)
        }
        _ => JsVal::Number(v.to_f64_lossy()),
    }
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
                ObjectKind::Function(JsFunction::WasmExport { .. })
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
    let v = match args.get(1) {
        None | Some(JsVal::Undefined) => {
            if val_type == ValType::ExternRef {
                WasmVal::Ref(Some(UNDEFINED))
            } else {
                WasmVal::default_for(val_type)
            }
        }
        Some(v) => to_wasm(rt, val_type, v)?,
    };
    let g = WasmGlobal {
        ty: GlobalType { val_type, mutable },
        value: Rc::new(RefCell::new(v)),
    };
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[GLOBAL]),
        ObjectKind::WasmGlobal(g),
    )))
}
fn global(rt: &mut JsRuntime, t: JsVal) -> Result<WasmGlobal, JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmGlobal(g) = &rt.heap[o.0].kind
    {
        return Ok(g.clone());
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Global"))
}
fn global_value(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let g = global(rt, t)?;
    Ok(from_wasm(rt, *g.value.borrow()))
}
fn set_global(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let g = global(rt, t)?;
    if !g.ty.mutable {
        return Err(rt.throw_str("TypeError: immutable WebAssembly.Global"));
    }
    let v = to_wasm(rt, g.ty.val_type, args.first().unwrap_or(&JsVal::Undefined))?;
    *g.value.borrow_mut() = v;
    Ok(JsVal::Undefined)
}

fn make_table(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let desc = descriptor(rt, args)?;
    let elem_type = type_name(rt, &desc, true)?;
    let limits = limits(rt, &desc)?;
    let value = reference(rt, elem_type, args.get(1))?;
    let table = WasmTable::new(TableType { elem_type, limits })
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))?;
    if value.is_some() {
        table.elements.borrow_mut().fill(value)
    }
    Ok(JsVal::Object(rt.alloc_obj(
        Some(rt.dom_interfaces[TABLE]),
        ObjectKind::WasmTable(table),
    )))
}
fn table(rt: &mut JsRuntime, t: JsVal) -> Result<WasmTable, JsVal> {
    if let JsVal::Object(o) = t
        && let ObjectKind::WasmTable(tb) = &rt.heap[o.0].kind
    {
        return Ok(tb.clone());
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Table"))
}
fn table_length(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> Value {
    let tb = table(rt, t)?;
    Ok(JsVal::Number(tb.elements.borrow().len() as f64))
}
fn table_get(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let tb = table(rt, t)?;
    let idx = u32_index(rt, args.first())?;
    let value = tb
        .elements
        .borrow()
        .get(idx as usize)
        .copied()
        .ok_or_else(|| rt.throw_str("RangeError: table index out of bounds"))?;
    Ok(from_wasm(rt, WasmVal::Ref(value)))
}
fn table_set(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let tb = table(rt, t)?;
    let idx = u32_index(rt, args.first())?;
    if idx as usize >= tb.elements.borrow().len() {
        return Err(rt.throw_str("RangeError: table index out of bounds"));
    }
    let value = reference(rt, tb.elem_type, args.get(1))?;
    tb.elements.borrow_mut()[idx as usize] = value;
    Ok(JsVal::Undefined)
}
fn table_grow(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> Value {
    let tb = table(rt, t)?;
    let delta = u32_index(rt, args.first())?;
    let value = reference(rt, tb.elem_type, args.get(1))?;
    let old = tb
        .grow(delta, value)
        .ok_or_else(|| rt.throw_str("RangeError: table limit exceeded"))?;
    Ok(JsVal::Number(old as f64))
}
