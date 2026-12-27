//! Trusted Types. The authority lives in realm-private slots, never in
//! user properties, prototype identity or a JavaScript stringifier.
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{JsString, NativeFn, ObjectKind},
};
use ferrum_html::{Namespace, NodeId};
use std::collections::{HashMap, HashSet};

type ResultVal = Result<JsVal, JsVal>;
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Type {
    Html,
    Script,
    Url,
}
use Type::*;
impl Type {
    fn name(self) -> &'static str {
        match self {
            Html => "TrustedHTML",
            Script => "TrustedScript",
            Url => "TrustedScriptURL",
        }
    }
    fn method(self) -> &'static str {
        match self {
            Html => "createHTML",
            Script => "createScript",
            Url => "createScriptURL",
        }
    }
}

struct Policy {
    name: JsString,
    callbacks: [Option<ObjId>; 3],
}

#[derive(Default)]
pub(crate) struct State {
    factory: Option<ObjId>,
    default: Option<ObjId>,
    empty: [Option<ObjId>; 2],
    policies: HashMap<ObjId, Policy>,
    names: HashSet<JsString>,
    values: HashMap<ObjId, (Type, JsString)>,
    // The script text is compared to the actual text again at preparation.
    scripts: HashMap<NodeId, String>,
}
impl State {
    pub(crate) fn pinned_nodes(&self, out: &mut HashSet<NodeId>) {
        out.extend(self.scripts.keys().copied());
    }
    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.scripts.retain(|node, _| !freed.contains(node));
    }
    pub(crate) fn swap_realm_handles(
        &mut self,
        factory: &mut Option<ObjId>,
        default: &mut Option<ObjId>,
        empty: &mut [Option<ObjId>; 2],
        names: &mut HashSet<JsString>,
    ) {
        std::mem::swap(&mut self.factory, factory);
        std::mem::swap(&mut self.default, default);
        std::mem::swap(&mut self.empty, empty);
        std::mem::swap(&mut self.names, names);
    }
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.factory
            .into_iter()
            .chain(self.default)
            .chain(self.empty.into_iter().flatten())
    }
    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.policies.keys().copied()
    }
    pub(crate) fn edges(&self, id: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        self.policies
            .get(&id)
            .into_iter()
            .flat_map(|p| p.callbacks)
            .flatten()
    }
    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        self.values.retain(|id, _| marked[id.0]);
        self.policies.retain(|id, _| marked[id.0]);
    }
    pub(crate) fn is_platform_object(&self, id: ObjId) -> bool {
        Some(id) == self.factory || self.policies.contains_key(&id) || self.values.contains_key(&id)
    }
    pub(crate) fn get(&self, v: &JsVal, ty: Type) -> Option<JsString> {
        let JsVal::Object(obj) = v else { return None };
        self.values
            .get(obj)
            .filter(|(t, _)| *t == ty)
            .map(|(_, s)| s.clone())
    }
}
fn incompatible(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: Illegal invocation")
}
fn factory(rt: &mut JsRuntime, this: JsVal) -> Result<(), JsVal> {
    if matches!(this,JsVal::Object(id) if Some(id)==rt.trusted.factory) {
        Ok(())
    } else {
        Err(incompatible(rt))
    }
}
fn policy(rt: &mut JsRuntime, this: JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.trusted.policies.contains_key(&id)
    {
        Ok(id)
    } else {
        Err(incompatible(rt))
    }
}
fn new_value(rt: &mut JsRuntime, ty: Type, data: JsString) -> ObjId {
    let id = rt.alloc_obj(Some(rt.dom_interfaces[ty.name()]), ObjectKind::Ordinary);
    rt.trusted.values.insert(id, (ty, data));
    id
}
fn create_policy(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    factory(rt, this)?;
    let Some(name) = args.first() else {
        return Err(rt.throw_str("TypeError: policy name is required"));
    };
    let name = rt.checked_text(name)?;
    let mut callbacks = [None; 3];
    if let Some(options) = args.get(1).filter(|v| !v.is_nullish()) {
        if !matches!(options, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: expected policy options"));
        }
        for ty in [Html, Script, Url] {
            match rt.get_prop(options, ty.method())? {
                JsVal::Undefined => {}
                JsVal::Object(f) if rt.is_callable(f) => callbacks[ty as usize] = Some(f),
                _ => return Err(rt.throw_str("TypeError: expected a policy callback")),
            }
        }
    }
    let is_default = &*name == "default";
    if (is_default && rt.trusted.default.is_some())
        || rt
            .csp
            .as_ref()
            .is_some_and(|c| !c.allows_trusted_policy(&name, rt.trusted.names.contains(&name)))
    {
        return Err(rt.throw_str("TypeError: Trusted Types policy name is not allowed"));
    }
    let p = rt.alloc_obj(
        Some(rt.dom_interfaces["TrustedTypePolicy"]),
        ObjectKind::Ordinary,
    );
    rt.trusted.names.insert(name.clone());
    rt.trusted.policies.insert(p, Policy { name, callbacks });
    if is_default {
        rt.trusted.default = Some(p);
    }
    Ok(JsVal::Object(p))
}
fn call(
    rt: &mut JsRuntime,
    p: ObjId,
    ty: Type,
    input: JsString,
    args: &[JsVal],
    explicit: bool,
) -> Result<Option<JsString>, JsVal> {
    let Some(f) = rt.trusted.policies[&p].callbacks[ty as usize] else {
        if explicit {
            return Err(rt.throw_str(format!("TypeError: no {} callback", ty.method())));
        }
        return Ok(None);
    };
    let mut vals = Vec::with_capacity(args.len() + 1);
    vals.push(JsVal::Str(input));
    vals.extend_from_slice(args);
    let result = rt.call_function(f, JsVal::Undefined, &vals)?;
    if result.is_nullish() {
        return Ok(explicit.then(|| JsString::from("")));
    }
    rt.checked_text(&result).map(Some)
}
fn create(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], ty: Type) -> ResultVal {
    let p = policy(rt, this)?;
    let Some(v) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a string"));
    };
    let input = rt.checked_text(v)?;
    let text = call(rt, p, ty, input, &args[1..], true)?.unwrap();
    Ok(JsVal::Object(new_value(rt, ty, text)))
}
fn check(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], ty: Type) -> ResultVal {
    factory(rt, this)?;
    let Some(v) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a value"));
    };
    Ok(JsVal::Bool(rt.trusted.get(v, ty).is_some()))
}
fn to_string(rt: &mut JsRuntime, this: JsVal, ty: Type) -> ResultVal {
    rt.trusted
        .get(&this, ty)
        .map(JsVal::Str)
        .ok_or_else(|| incompatible(rt))
}
fn interface(rt: &mut JsRuntime, name: &'static str) -> ObjId {
    crate::channels::interface(
        rt,
        name,
        |rt, _, _| Err(rt.throw_str("TypeError: illegal constructor")),
        false,
    )
    .1
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let f = interface(rt, "TrustedTypePolicyFactory");
    let p = interface(rt, "TrustedTypePolicy");
    let factory_id = rt.alloc_obj(Some(f), ObjectKind::Ordinary);
    rt.trusted.factory = Some(factory_id);
    rt.set_global("trustedTypes", JsVal::Object(factory_id));
    rt.native_getter(p, "name", "get name", |rt, t, _| {
        let id = policy(rt, t)?;
        Ok(JsVal::Str(rt.trusted.policies[&id].name.clone()))
    });
    rt.native_getter(f, "defaultPolicy", "get defaultPolicy", |rt, t, _| {
        factory(rt, t)?;
        Ok(rt.trusted.default.map(JsVal::Object).unwrap_or(JsVal::Null))
    });
    rt.set_native_method(f, "createPolicy", create_policy);
    rt.set_native_method(f, "getAttributeType", |rt, t, a| describe(rt, t, a, true));
    rt.set_native_method(f, "getPropertyType", |rt, t, a| describe(rt, t, a, false));
    macro_rules! ty {
        ($ty:expr,$query:literal) => {{
            let proto = interface(rt, $ty.name());
            let stringify: NativeFn = |rt, t, _| to_string(rt, t, $ty);
            rt.set_native_method(proto, "toString", stringify);
            rt.set_native_method(proto, "toJSON", stringify);
            crate::web_apis::idl::finish(rt, $ty.name(), None, 0, "", "");
            rt.set_native_method(p, $ty.method(), |rt, t, a| create(rt, t, a, $ty));
            rt.set_native_method(f, $query, |rt, t, a| check(rt, t, a, $ty));
        }};
    }
    ty!(Html, "isHTML");
    ty!(Script, "isScript");
    ty!(Url, "isScriptURL");
    for (ty, name, getter) in [
        (Html, "emptyHTML", "get emptyHTML"),
        (Script, "emptyScript", "get emptyScript"),
    ] {
        rt.trusted.empty[ty as usize] = Some(new_value(rt, ty, JsString::from("")));
        let read: NativeFn = if ty == Html {
            |rt, t, _| empty(rt, t, Html)
        } else {
            |rt, t, _| empty(rt, t, Script)
        };
        rt.native_getter(f, name, getter, read);
    }
}
fn empty(rt: &mut JsRuntime, this: JsVal, ty: Type) -> ResultVal {
    factory(rt, this)?;
    Ok(JsVal::Object(rt.trusted.empty[ty as usize].unwrap()))
}

const HTML: &str = "http://www.w3.org/1999/xhtml";
const SVG: &str = "http://www.w3.org/2000/svg";
const MATH: &str = "http://www.w3.org/1998/Math/MathML";
const XLINK: &str = "http://www.w3.org/1999/xlink";

// Only real handler attributes are script. Keep dispatch and the
// Trusted Types table in sync, including synthetic event dispatch.
pub(crate) fn handler(attr: &str) -> bool {
    matches!(
        attr,
        "onabort"
            | "onafterprint"
            | "onanimationcancel"
            | "onanimationend"
            | "onanimationiteration"
            | "onanimationstart"
            | "onauxclick"
            | "onbeforeinput"
            | "onbeforematch"
            | "onbeforeprint"
            | "onbeforetoggle"
            | "onbeforeunload"
            | "onbeforexrselect"
            | "onblur"
            | "oncancel"
            | "oncanplay"
            | "oncanplaythrough"
            | "onchange"
            | "onclick"
            | "onclose"
            | "oncommand"
            | "oncompositionstart"
            | "oncompositionupdate"
            | "oncompositionend"
            | "oncontentvisibilityautostatechange"
            | "oncontextlost"
            | "oncontextmenu"
            | "oncontextrestored"
            | "oncopy"
            | "oncuechange"
            | "oncut"
            | "ondblclick"
            | "ondevicemotion"
            | "ondeviceorientation"
            | "ondrag"
            | "ondragend"
            | "ondragenter"
            | "ondragleave"
            | "ondragover"
            | "ondragstart"
            | "ondrop"
            | "ondurationchange"
            | "onemptied"
            | "onended"
            | "onerror"
            | "onfocus"
            | "onfocusin"
            | "onfocusout"
            | "onformdata"
            | "onfullscreenchange"
            | "onfullscreenerror"
            | "ongotpointercapture"
            | "onhashchange"
            | "oninput"
            | "oninvalid"
            | "onkeydown"
            | "onkeypress"
            | "onkeyup"
            | "onlanguagechange"
            | "onload"
            | "onloadeddata"
            | "onloadedmetadata"
            | "onloadstart"
            | "onlostpointercapture"
            | "onmessage"
            | "onmessageerror"
            | "onmousedown"
            | "onmouseenter"
            | "onmouseleave"
            | "onmousemove"
            | "onmouseout"
            | "onmouseover"
            | "onmouseup"
            | "onmousewheel"
            | "onoffline"
            | "ononline"
            | "onorientationchange"
            | "onpagehide"
            | "onpagereveal"
            | "onpageshow"
            | "onpageswap"
            | "onpaste"
            | "onpause"
            | "onplay"
            | "onplaying"
            | "onpointercancel"
            | "onpointerdown"
            | "onpointerenter"
            | "onpointerleave"
            | "onpointermove"
            | "onpointerout"
            | "onpointerover"
            | "onpointerrawupdate"
            | "onpointerup"
            | "onpopstate"
            | "onprogress"
            | "onratechange"
            | "onrejectionhandled"
            | "onreset"
            | "onresize"
            | "onscroll"
            | "onscrollend"
            | "onscrollsnapchange"
            | "onscrollsnapchanging"
            | "onsearch"
            | "onsecuritypolicyviolation"
            | "onseeked"
            | "onseeking"
            | "onselect"
            | "onselectionchange"
            | "onselectstart"
            | "onslotchange"
            | "onstalled"
            | "onstorage"
            | "onsubmit"
            | "onsuspend"
            | "ontimeupdate"
            | "ontoggle"
            | "ontouchcancel"
            | "ontouchend"
            | "ontouchmove"
            | "ontouchstart"
            | "ontransitioncancel"
            | "ontransitionend"
            | "ontransitionrun"
            | "ontransitionstart"
            | "onunhandledrejection"
            | "onunload"
            | "onvolumechange"
            | "onwaiting"
            | "onwebkitanimationend"
            | "onwebkitanimationiteration"
            | "onwebkitanimationstart"
            | "onwebkittransitionend"
            | "onwheel"
    )
}
fn attr_type(ns: &str, tag: &str, name: &str, attr_ns: &str) -> Option<(Type, &'static str)> {
    Some(match (ns, tag, name, attr_ns) {
        (HTML, "iframe", "srcdoc", "") => (Html, "HTMLIFrameElement"),
        (HTML, "script", "src", "") => (Url, "HTMLScriptElement"),
        (SVG, "script", "href", "" | XLINK) => (Url, "SVGScriptElement"),
        (HTML | SVG | MATH, _, _, "") if handler(name) => (Script, "Element"),
        _ => return None,
    })
}
fn describe(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], attribute: bool) -> ResultVal {
    factory(rt, this)?;
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: expected tag and name"));
    }
    let tag = rt.checked_text(&args[0])?.to_ascii_lowercase();
    let name = rt.checked_text(&args[1])?;
    let mut namespace = |i: usize| -> Result<JsString, JsVal> {
        match args.get(i) {
            Some(s) if !s.is_nullish() => rt.checked_text(s),
            _ => Ok(JsString::from("")),
        }
    };
    let ns = namespace(2)?;
    let ns = if ns.is_empty() { HTML } else { &ns };
    let t = if attribute {
        attr_type(ns, &tag, &name.to_ascii_lowercase(), &namespace(3)?).map(|v| v.0)
    } else {
        match (ns, tag.as_str(), &*name) {
            (_, _, "innerHTML" | "outerHTML") | (HTML, "iframe", "srcdoc") => Some(Html),
            (HTML, "script", "innerText" | "text" | "textContent") => Some(Script),
            (HTML, "script", "src") => Some(Url),
            _ => None,
        }
    };
    Ok(t.map(|ty| JsVal::str(ty.name())).unwrap_or(JsVal::Null))
}
pub(crate) fn required(rt: &JsRuntime) -> bool {
    rt.csp.as_ref().is_some_and(|c| c.requires_trusted_types())
}
pub(crate) fn input(
    rt: &mut JsRuntime,
    value: &JsVal,
    ty: Type,
    sink: &str,
) -> Result<JsString, JsVal> {
    if let Some(s) = rt.trusted.get(value, ty) {
        return Ok(s);
    }
    let text = rt.checked_text(value)?;
    if !required(rt) {
        return Ok(text);
    }
    if let Some(p) = rt.trusted.default
        && let Some(value) = call(
            rt,
            p,
            ty,
            text,
            &[JsVal::str(ty.name()), JsVal::str(sink)],
            false,
        )?
    {
        return Ok(value);
    }
    Err(rt.throw_str(format!("TypeError: {sink} requires {}", ty.name())))
}
pub(crate) fn html(rt: &mut JsRuntime, value: &JsVal, sink: &str) -> Result<JsString, JsVal> {
    input(rt, value, Html, sink)
}
pub(crate) fn attribute(
    rt: &mut JsRuntime,
    node: NodeId,
    name: &str,
    value: &JsVal,
) -> Result<String, JsVal> {
    let key = name.to_ascii_lowercase();
    // Our attribute store flattens prefixes. Apply the check to the
    // effective key, even for namespaced writes with an arbitrary prefix.
    if let Some(el) = rt.doc.as_element(node) {
        let ns = match el.namespace {
            Namespace::Html => HTML,
            Namespace::Svg => SVG,
        };
        if let Some((ty, interface)) = attr_type(ns, &el.tag_name, &key, "") {
            return Ok(input(rt, value, ty, &format!("{interface} {key}"))?.to_string());
        }
    }
    Ok(rt.checked_text(value)?.to_string())
}
pub(crate) fn document_write(
    rt: &mut JsRuntime,
    args: &[JsVal],
    sink: &str,
) -> Result<String, JsVal> {
    let mut text = String::new();
    let mut trusted = true;
    for value in args {
        if let Some(s) = rt.trusted.get(value, Html) {
            text.push_str(&s)
        } else {
            trusted = false;
            text.push_str(&rt.checked_text(value)?);
        }
    }
    if !trusted && required(rt) {
        return Ok(html(rt, &JsVal::str(text), sink)?.to_string());
    }
    Ok(text)
}
pub(crate) fn script_text(
    rt: &mut JsRuntime,
    node: NodeId,
    key: &str,
    value: &JsVal,
) -> Result<String, JsVal> {
    let val = if key == "textContent" && matches!(value, JsVal::Null) {
        &JsVal::str("")
    } else {
        value
    };
    if rt
        .doc
        .as_element(node)
        .is_some_and(|e| e.namespace == Namespace::Html && e.tag_name == "script")
    {
        let s = input(rt, val, Script, &format!("HTMLScriptElement {key}"))?.to_string();
        if rt.created_scripts.contains(&node) && required(rt) {
            rt.trusted.scripts.insert(node, s.clone());
        }
        return Ok(s);
    }
    Ok(rt.checked_text(val)?.to_string())
}
pub(crate) fn prepare(rt: &mut JsRuntime, node: NodeId, code: String) -> Result<String, JsVal> {
    let already = rt.trusted.scripts.remove(&node);
    if !required(rt) || already.as_ref() == Some(&code) {
        return Ok(code);
    }
    let svg = rt
        .doc
        .as_element(node)
        .is_some_and(|el| el.namespace == Namespace::Svg);
    let sink = if svg {
        "SVGScriptElement text"
    } else {
        "HTMLScriptElement text"
    };
    Ok(input(rt, &JsVal::str(code), Script, sink)?.to_string())
}
pub(crate) fn compile(
    rt: &mut JsRuntime,
    code: &JsString,
    sink: &str,
    all_trusted: bool,
) -> Result<(), JsVal> {
    if !all_trusted
        && required(rt)
        && !input(rt, &JsVal::Str(code.clone()), Script, sink).is_ok_and(|v| v == *code)
    {
        return Err(rt.throw_str("EvalError: TrustedScript required for string compilation"));
    }
    if rt.csp.as_ref().is_some_and(|c| !c.allows_eval()) {
        return Err(rt.throw_str("EvalError: Content Security Policy blocks string compilation"));
    }
    Ok(())
}

impl JsRuntime {
    /// javascript: navigations are string sinks, even when the URL
    /// originated as a link. The default policy sees the encoded source.
    pub fn eval_javascript_url(&mut self, encoded: &str) {
        if !self.scripting_enabled || self.csp.as_ref().is_some_and(|p| !p.allows_inline_script()) {
            return;
        }
        let Ok(checked) = input(self, &JsVal::str(encoded), Script, "Location href") else {
            return;
        };
        let decoded = ferrum_net::url::percent_decode(&checked);
        if let Ok(JsVal::Str(text)) = self.eval_script(&String::from_utf8_lossy(&decoded)) {
            crate::web_apis::replace_document_with_javascript_html(self, text.as_ref());
        }
    }
}
