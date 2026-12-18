//! Native JavaScript errors and DOM exceptions. Creating an internal error
//! must not execute a page-provided constructor or getter.
use crate::{
    JsRuntime, JsVal, ObjId,
    events::prototype,
    value::{DomError, ErrorData, JsFunction, NativeFn, ObjectKind},
};

const NAMES: [&str; 12] = [
    "Error",
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "URIError",
    "EvalError",
    "AggregateError",
    "CompileError",
    "LinkError",
    "RuntimeError",
    "SuppressedError",
];
const DOM_NAMES: [&str; 26] = [
    "",
    "IndexSizeError",
    "DOMStringSizeError",
    "HierarchyRequestError",
    "WrongDocumentError",
    "InvalidCharacterError",
    "NoDataAllowedError",
    "NoModificationAllowedError",
    "NotFoundError",
    "NotSupportedError",
    "InUseAttributeError",
    "InvalidStateError",
    "SyntaxError",
    "InvalidModificationError",
    "NamespaceError",
    "InvalidAccessError",
    "ValidationError",
    "TypeMismatchError",
    "SecurityError",
    "NetworkError",
    "AbortError",
    "URLMismatchError",
    "QuotaExceededError",
    "TimeoutError",
    "InvalidNodeTypeError",
    "DataCloneError",
];

pub(crate) fn intrinsic(rt: &JsRuntime, name: &str) -> Option<ObjId> {
    NAMES
        .iter()
        .position(|&key| key == name)
        .map(|i| rt.error_prototypes[i])
        .filter(|id| id.0 != 0)
}
pub(crate) fn aggregate(rt: &mut JsRuntime, errors: ObjId) -> JsVal {
    let id = object(rt, "AggregateError");
    rt.set_hidden(id, "errors", JsVal::Object(errors));
    JsVal::Object(id)
}
pub(crate) fn suppressed(rt: &mut JsRuntime, error: JsVal, suppressed: JsVal) -> JsVal {
    let id = object(rt, "SuppressedError");
    rt.set_hidden(id, "error", error);
    rt.set_hidden(id, "suppressed", suppressed);
    JsVal::Object(id)
}

fn object(rt: &mut JsRuntime, name: &str) -> ObjId {
    let proto = intrinsic(rt, name)
        .or_else(|| prototype(rt, name))
        .unwrap_or(rt.object_proto);
    // Capture only JS call names. Never retain a closure/environment or put
    // a host path, source text, receiver or argument into a page-visible trace.
    let mut trace = String::new();
    for name in rt
        .active_calls
        .iter()
        .rev()
        .filter_map(|id| {
            if let ObjectKind::Function(JsFunction::User { ast, .. }) = &rt.heap[id.0].kind {
                Some(
                    ast.name
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("<anonymous>"),
                )
            } else {
                None
            }
        })
        .take(24)
    {
        trace.push_str("\n    at ");
        trace.extend(
            name.chars()
                .take(128)
                .map(|c| if c.is_control() { ' ' } else { c }),
        );
    }
    let label = NAMES
        .into_iter()
        .find(|&n| n == name)
        .unwrap_or("DOMException");
    rt.alloc_obj(
        Some(proto),
        ObjectKind::Error(Box::new(ErrorData {
            label,
            trace: trace.into(),
            dom: None,
        })),
    )
}
pub(crate) fn exception(rt: &mut JsRuntime, message: &str) -> JsVal {
    let (name, msg) = message
        .split_once(": ")
        .filter(|(n, _)| NAMES.contains(n) || DOM_NAMES[1..].contains(n))
        .unwrap_or(("Error", message));
    if !NAMES.contains(&name) {
        return dom(rt, name, msg, None);
    }
    let id = object(rt, name);
    rt.set_hidden(id, "message", JsVal::str(msg));
    JsVal::Object(id)
}

pub(crate) fn dom(rt: &mut JsRuntime, name: &str, message: &str, code: Option<u16>) -> JsVal {
    let code = code.unwrap_or_else(|| {
        DOM_NAMES
            .iter()
            .position(|s| *s == name)
            .unwrap_or_default() as u16
    });
    let name = if name.ends_with("_ERR") {
        DOM_NAMES.get(code as usize).copied().unwrap_or(name)
    } else {
        name
    };
    let limits=(name=="QuotaExceededError").then_some((None,None));
    JsVal::Object(from_dom(rt,DomError{name:name.into(),message:message.into(),code,limits}))
}
fn construct<const I: usize>(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let id = object(rt, NAMES[I]);
    let offset = if I == 11 { 2 } else { usize::from(I == 7) };
    if let Some(msg) = args.get(offset).filter(|v| !matches!(v, JsVal::Undefined)) {
        let text = rt.checked_text(msg)?;
        rt.set_hidden(id, "message", JsVal::Str(text));
    }
    if I == 11 {
        rt.set_hidden(id, "error", args.first().cloned().unwrap_or(JsVal::Undefined));
        rt.set_hidden(id, "suppressed", args.get(1).cloned().unwrap_or(JsVal::Undefined));
    } else if let Some(options @ JsVal::Object(o)) = args.get(offset + 1)
        && rt.has_property(*o, "cause")?
    {
        let cause = rt.get_prop(options, "cause")?;
        rt.set_hidden(id, "cause", cause);
    }
    if I == 7 {
        let list = rt.collect_iterated(args.first().unwrap_or(&JsVal::Undefined))?;
        let arr = rt.alloc_array(list);
        rt.set_hidden(id, "errors", JsVal::Object(arr));
    }
    Ok(JsVal::Object(id))
}
fn stringify(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    if !matches!(this, JsVal::Object(_)) {
        return Err(rt.throw_str("TypeError: Invalid Error receiver"));
    }
    let name = rt.get_prop(&this, "name")?;
    let name = if matches!(name, JsVal::Undefined) {
        "Error".into()
    } else {
        rt.checked_text(&name)?.to_string()
    };
    let message = rt.get_prop(&this, "message")?;
    let message = if matches!(message, JsVal::Undefined) {
        String::new()
    } else {
        rt.checked_text(&message)?.to_string()
    };
    Ok(JsVal::str(if message.is_empty() {
        name
    } else if name.is_empty() {
        message
    } else {
        format!("{name}: {message}")
    }))
}
fn get_stack(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: invalid stack receiver"));
    };
    let err = &rt.heap[id.0];
    let ObjectKind::Error(err_data) = &err.kind else {
        return Ok(JsVal::Undefined);
    };
    let ErrorData { label, trace, dom } = &**err_data;
    if let Some(detail)=dom{return Ok(JsVal::str(format!("{}{}",detail.text(),trace)))}
    // Reading a trace must not recurse into user-defined accessors.
    let data = |key: &str| match err.props.get(key) {
        Some(slot) if !slot.accessor => match &slot.value {
            JsVal::Str(s) => Some(&**s),
            _ => None,
        },
        _ => None,
    };
    let mut result = data("name").unwrap_or(label).to_owned();
    if let Some(message) = data("message").filter(|m| !m.is_empty()) {
        if !result.is_empty() {
            result.push_str(": ");
        }
        result.push_str(message);
    }
    result.push_str(trace);
    Ok(JsVal::str(result))
}
fn set_stack(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (JsVal::Object(id), Some(value @ JsVal::Str(_))) = (this, args.first()) else {
        return Err(rt.throw_str("TypeError: stack requires an object and a string"));
    };
    rt.set_own_or_create(id, rt.error_prototypes[0], "stack", value.clone())
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let base = rt.alloc_plain_obj();
    rt.set_native_method(base, "toString", stringify);
    rt.native_getter(base, "stack", "get stack", get_stack);
    let setter = rt.alloc_native_fn("set stack", set_stack);
    rt.heap[setter.0].constructible = false;
    rt.heap[setter.0].native_length = 1;
    rt.heap[base.0].accessor("stack", setter, false, false);
    let functions: [NativeFn; 12] = [
        construct::<0>,
        construct::<1>,
        construct::<2>,
        construct::<3>,
        construct::<4>,
        construct::<5>,
        construct::<6>,
        construct::<7>,
        construct::<8>,
        construct::<9>,
        construct::<10>,
        construct::<11>,
    ];
    let mut root = None;
    for (i, (name, make)) in NAMES.into_iter().zip(functions).enumerate() {
        let proto = if name == "Error" {
            base
        } else {
            rt.alloc_obj(Some(base), ObjectKind::Ordinary)
        };
        rt.error_prototypes[i] = proto;
        rt.set_hidden(proto, "name", JsVal::str(name));
        rt.set_hidden(proto, "message", JsVal::str(""));
        let ctor = rt.alloc_native_fn(name, make);
        if let Some(parent) = root {
            rt.heap[ctor.0].proto = Some(parent)
        } else {
            root = Some(ctor);
            rt.set_native_method(ctor,"isError",|rt,_,args|{
                let found=matches!(args.first(),Some(JsVal::Object(o)) if matches!(rt.heap[o.0].kind,ObjectKind::Error(_)));
                Ok(JsVal::Bool(found))
            });
        }
        rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
        if i<8 || i==11{
            rt.set_global(name, JsVal::Object(ctor));
        }else{
            rt.heap[ctor.0].native_length=1;
            rt.heap[ctor.0].props.get_mut("prototype").unwrap().writable=false;
        }
    }
}
pub(crate) fn from_dom(rt:&mut JsRuntime,details:DomError)->ObjId{
    let interface=if details.limits.is_some(){"QuotaExceededError"}else{"DOMException"};
    let id=object(rt,interface);
    if let Some(&proto)=rt.dom_interfaces.get(interface){
        rt.heap[id.0].proto=Some(proto);
    }
    if let ObjectKind::Error(err)=&mut rt.heap[id.0].kind{
        err.dom=Some(std::rc::Rc::new(details));
    }
    id
}
fn read_dom(rt:&mut JsRuntime,t:JsVal,k:&str)->Result<JsVal,JsVal>{
    if let JsVal::Object(id)=t && let ObjectKind::Error(err)=&rt.heap[id.0].kind && let Some(details)=&err.dom{
        match k{
            "code"=>return Ok(JsVal::Number(details.code as f64)),
            "name"=>return Ok(JsVal::str(&details.name)),
            "message"=>return Ok(JsVal::str(&details.message)),
            _=>if let Some((quota,requested))=details.limits{
                return Ok((if k=="quota"{quota}else{requested}).map_or(JsVal::Null,JsVal::Number))
            }
        }
    }
    Err(rt.throw_str("TypeError: Invalid exception receiver"))
}
fn message(rt:&mut JsRuntime,args:&[JsVal])->Result<String,JsVal>{
    match args.first(){
        Some(v) if !matches!(v,JsVal::Undefined)=>Ok(rt.checked_text(v)?.to_string()),
        _=>Ok(String::new())
    }
}
fn construct_quota(rt:&mut JsRuntime,t:JsVal,args:&[JsVal])->Result<JsVal,JsVal>{
    if !matches!(t,JsVal::Object(id) if id!=rt.global_obj){
        return Err(rt.throw_str("TypeError: QuotaExceededError requires new"))
    }
    let message=message(rt,args)?;
    let mut limits=[None;2];
    if let Some(opt)=args.get(1).filter(|v|!v.is_nullish()){
        if !matches!(opt,JsVal::Object(_)){return Err(rt.throw_str("TypeError: Expected exception options"))}
        for (i,k) in ["quota","requested"].into_iter().enumerate(){
            let v=rt.get_prop(opt,k)?;
            if !matches!(v,JsVal::Undefined){
                let n=rt.number_checked(&v)?;
                if !n.is_finite(){return Err(rt.throw_str("TypeError: Expected a finite number"))}
                limits[i]=Some(n);
            }
        }
    }
    if limits.iter().flatten().any(|x|*x<0.){return Err(rt.throw_str("RangeError: Negative quota"))}
    Ok(JsVal::Object(from_dom(rt,DomError{name:"QuotaExceededError".into(),message,code:22,limits:Some((limits[0],limits[1]))})))
}
pub(crate) fn install_dom(rt: &mut JsRuntime) -> (ObjId, ObjId) {
    let (ctor,proto)=crate::channels::interface(rt,"DOMException",|rt,t,args|{
        if !matches!(t,JsVal::Object(id) if id!=rt.global_obj){
            return Err(rt.throw_str("TypeError: DOMException requires new"))
        }
        let message=message(rt,args)?;
        let name=match args.get(1){
            Some(v) if !matches!(v,JsVal::Undefined)=>rt.checked_text(v)?.to_string(),
            _=>"Error".to_owned()
        };
        let code=DOM_NAMES.iter().position(|s|*s==name).unwrap_or_default() as u16;
        Ok(JsVal::Object(from_dom(rt,DomError{name,message,code,limits:None})))
    },false);
    rt.heap[proto.0].proto=intrinsic(rt,"Error").or(Some(rt.object_proto));
    let (_,quota)=crate::channels::interface(rt,"QuotaExceededError",construct_quota,false);
    macro_rules! fields{
        ($owner:ident,$($key:literal),+)=>{$(
            rt.native_getter($owner,$key,concat!("get ",$key),|rt,t,_|read_dom(rt,t,$key));
        )+};
    }
    fields!(proto,"name","message","code");
    fields!(quota,"quota","requested");
    crate::web_apis::idl::finish(rt,"DOMException",None,0,"","");
    crate::web_apis::idl::finish(rt,"QuotaExceededError",Some("DOMException"),0,"","");
    (ctor, proto)
}
