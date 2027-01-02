//! WebAssembly byte compilation and JS API. Streaming entry points wait
//! for a genuine Response, then consume its body through the Fetch slots.
//! No method on a page-provided object is used as the byte source.
use super::*;
use ferrum_wasm::{
    ExportKind, FuncType, ImportKind, ValType, WasmException, WasmExecError, WasmGlobal,
    WasmMemory, WasmModule, WasmTable, WasmTag, WasmVal, decode_module, validate_wasm,
};
mod link;
mod objects;
pub use link::Instance;
pub(super) use link::{invoke, trace_with_js_exns};

const MODULE: &str = "%WebAssembly.Module.prototype%";
const INSTANCE: &str = "%WebAssembly.Instance.prototype%";
type Value = Result<JsVal, JsVal>;

fn create_class(
    rt: &mut JsRuntime,
    ns: ObjId,
    name: &'static str,
    tag: &'static str,
    key: &'static str,
    f: NativeFn,
) -> ObjId {
    let ctor = rt.alloc_native_fn(name, f);
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(key, proto);
    rt.heap[ctor.0].native_length = 1;
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.heap[ctor.0].props.get_mut("prototype").unwrap().writable = false;
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(tag));
    rt.heap[proto.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    rt.set_hidden(ns, name, JsVal::Object(ctor));
    ctor
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let ns = rt.alloc_plain_obj();
    rt.set_global("WebAssembly", JsVal::Object(ns));
    rt.set_hidden(ns, "@@toStringTag", JsVal::str("WebAssembly"));
    rt.heap[ns.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    rt.set_native_method(ns, "validate", |rt, _, args| {
        let buf = args
            .first()
            .and_then(|v| rt.extract_buffer_source(v))
            .ok_or_else(|| {
                rt.throw_str("TypeError: WebAssembly.validate expects a BufferSource")
            })?;
        Ok(JsVal::Bool(validate_wasm(&buf)))
    });
    objects::install(rt, ns);
    for name in ["CompileError", "RuntimeError", "LinkError"] {
        if let Some(proto) = crate::errors::intrinsic(rt, name) {
            let ctor = rt.heap[proto.0].props["constructor"].value.clone();
            rt.set_hidden(ns, name, ctor)
        }
    }
    let ctor = create_class(rt, ns, "Module", "WebAssembly.Module", MODULE, compile);
    rt.set_native_method(ctor, "imports", members::<true>);
    rt.set_native_method(ctor, "customSections", custom_sections);
    if let JsVal::Object(f) = rt.heap[ctor.0].props["customSections"].value {
        rt.heap[f.0].native_length = 2;
    }
    rt.set_native_method(ctor, "exports", members::<false>);
    create_class(
        rt,
        ns,
        "Instance",
        "WebAssembly.Instance",
        INSTANCE,
        instantiate,
    );
    rt.native_getter(
        rt.dom_interfaces[INSTANCE],
        "exports",
        "get exports",
        link::exports,
    );
    rt.set_native_method(ns, "compile", |rt, t, args| {
        let v = compile(rt, t, args);
        promise(rt, v)
    });
    rt.set_native_method(ns,"instantiate",|rt,t,args|{
        let v=if matches!(args.first(),Some(JsVal::Object(id)) if matches!(rt.heap[id.0].kind,ObjectKind::WasmModule(_))){
            instantiate(rt,t,args)
        }else{
            compile(rt,t,args).and_then(|obj|pair(rt,obj,args.get(1)))
        };
        promise(rt,v)
    });
    rt.set_native_method(ns, "compileStreaming", stream::<false>);
    rt.set_native_method(ns, "instantiateStreaming", stream::<true>);
    for (owner, names) in [
        (
            ns,
            &[
                "validate",
                "compile",
                "compileStreaming",
                "instantiate",
                "instantiateStreaming",
            ][..],
        ),
        (ctor, &["imports", "exports"][..]),
    ] {
        for &key in names {
            if let JsVal::Object(f) = rt.heap[owner.0].props[key].value {
                rt.heap[f.0].native_length = 1;
            }
        }
    }
}
fn promise(rt: &mut JsRuntime, value: Value) -> Value {
    let promise = rt.create_promise(PromiseState::Pending);
    match value {
        Ok(v) => rt.settle_promise(promise, v, false),
        Err(e) => rt.settle_promise(promise, e, true),
    }
    Ok(JsVal::Object(promise))
}
pub(crate) fn instance_proto(rt: &JsRuntime) -> ObjId {
    rt.dom_interfaces[INSTANCE]
}

fn members<const IMPORTS: bool>(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let m = module(rt, args.first())?;
    let mut rows = Vec::new();
    if IMPORTS {
        for i in &m.imports {
            let kind = match i.kind {
                ImportKind::Func(_) => "function",
                ImportKind::Memory(_) => "memory",
                ImportKind::Table(_) => "table",
                ImportKind::Global(_) => "global",
                ImportKind::Tag(_) => "tag",
            };
            rows.push(member(rt, Some(&i.module), &i.name, kind));
        }
    } else {
        for e in &m.exports {
            let kind = match e.kind {
                ExportKind::Func(_) => "function",
                ExportKind::Memory(_) => "memory",
                ExportKind::Table(_) => "table",
                ExportKind::Global(_) => "global",
                ExportKind::Tag(_) => "tag",
            };
            rows.push(member(rt, None, &e.name, kind));
        }
    }
    Ok(JsVal::Object(rt.alloc_array(rows)))
}
fn custom_sections(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let m = module(rt, args.first())?;
    let value = args
        .get(1)
        .ok_or_else(|| rt.throw_str("TypeError: missing section name"))?;
    let name = rt.checked_text(value)?;
    let mut out = Vec::new();
    for (key, data) in &m.custom_sections {
        if &*name == key {
            let id = rt.register_buffer(data.clone().into(), None);
            out.push(JsVal::Object(id));
        }
    }
    Ok(JsVal::Object(rt.alloc_array(out)))
}
fn member(rt: &mut JsRuntime, source: Option<&str>, name: &str, kind: &str) -> JsVal {
    let id = rt.alloc_plain_obj();
    if let Some(src) = source {
        rt.set_prop_raw(id, "module", JsVal::str(src));
    }
    rt.set_prop_raw(id, "name", JsVal::str(name));
    rt.set_prop_raw(id, "kind", JsVal::str(kind));
    JsVal::Object(id)
}
fn module(rt: &mut JsRuntime, val: Option<&JsVal>) -> Result<Rc<WasmModule>, JsVal> {
    if let Some(JsVal::Object(id)) = val
        && let ObjectKind::WasmModule(m) = &rt.heap[id.0].kind
    {
        return Ok(m.clone());
    }
    Err(rt.throw_str("TypeError: expected a WebAssembly.Module"))
}
pub(super) fn compile_bytes(rt: &mut JsRuntime, bytes: &[u8]) -> Result<ObjId, JsVal> {
    if rt.csp.as_ref().is_some_and(|c| !c.allows_wasm()) {
        return Err(rt.throw_str(
            "CompileError: WebAssembly compilation blocked by Content Security Policy",
        ));
    }
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(rt.throw_str("CompileError: WebAssembly source size limit"));
    }
    let m = decode_module(bytes).map_err(|e| rt.throw_str(format!("CompileError: {e}")))?;
    Ok(rt.alloc_obj(
        Some(rt.dom_interfaces[MODULE]),
        ObjectKind::WasmModule(Rc::new(m)),
    ))
}
fn compile(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let bytes = args
        .first()
        .and_then(|v| rt.extract_buffer_source(v))
        .ok_or_else(|| rt.throw_str("TypeError: WebAssembly compilation expects a BufferSource"))?;
    compile_bytes(rt, &bytes).map(JsVal::Object)
}
fn instantiate(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let m = module(rt, args.first())?;
    create_instance(rt, m, args.get(1))
}
pub(super) fn instance_exports(rt: &mut JsRuntime, instance: JsVal) -> Value {
    link::exports(rt, instance, &[])
}
pub(super) fn create_instance(
    rt: &mut JsRuntime,
    m: Rc<WasmModule>,
    imports: Option<&JsVal>,
) -> Value {
    if imports.is_some_and(|v| !matches!(v, JsVal::Object(_) | JsVal::Undefined)) {
        return Err(rt.throw_str("TypeError: WebAssembly imports must be an object"));
    }
    link::instantiate(rt, m, imports)
}
fn pair(rt: &mut JsRuntime, obj: JsVal, imports: Option<&JsVal>) -> Value {
    let m = module(rt, Some(&obj))?;
    let instance = create_instance(rt, m, imports)?;
    let pair = rt.alloc_plain_obj();
    rt.set_prop_raw(pair, "module", obj);
    rt.set_prop_raw(pair, "instance", instance);
    Ok(JsVal::Object(pair))
}
fn stream<const INSTANTIATE: bool>(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let value = args.first().cloned().unwrap_or(JsVal::Undefined);
    let source = rt.resolved(value);
    let promise = rt.create_promise(PromiseState::Pending);
    let callback = rt.alloc_native_fn("", finish::<INSTANTIATE>);
    let imports = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let f = promise::closure(rt, callback, promise, vec![imports], 1);
    rt.attach_reaction(source, Some(f), None, ReactionTarget::Promise(promise));
    Ok(JsVal::Object(promise))
}
fn finish<const INSTANTIATE: bool>(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let source = crate::body::wasm_stream(rt, args.get(1).unwrap_or(&JsVal::Undefined))?;
    let imports = if INSTANTIATE {
        Some(args.first().cloned().unwrap_or(JsVal::Undefined))
    } else {
        None
    };
    let Some(id) = source else {
        return finish_bytes(rt, &[], imports);
    };
    if crate::byte_stream::buffered(rt, id) {
        let bytes = crate::byte_stream::data(rt, id, true)?;
        finish_bytes(rt, &bytes, imports)
    } else {
        crate::streams::consume(rt, id, crate::streams::Target::Wasm(imports))
    }
}
pub(crate) fn finish_bytes(rt: &mut JsRuntime, bytes: &[u8], imports: Option<JsVal>) -> Value {
    let module = JsVal::Object(compile_bytes(rt, bytes)?);
    if let Some(imports) = imports {
        pair(rt, module, Some(&imports))
    } else {
        Ok(module)
    }
}
