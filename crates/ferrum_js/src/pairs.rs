//! Ordered web-platform name/value lists. Form field names are case-sensitive,
//! query keys may repeat, and HTTP headers have independent validation rules.
use crate::events;
use crate::forms;
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use crate::web_apis::unwrap_dom_node;
use ferrum_net::url::{encode_form_component, percent_decode};
use ferrum_net::{forbidden_request_header, is_valid_header_name};

type Entries = Vec<(String, JsVal)>;
type ResultVal = Result<JsVal, JsVal>;
const LIMIT: usize = 100_000;
#[derive(Clone, Copy, PartialEq)]
pub enum Guard {
    None,
    Request,
    NoCors,
    Response,
    Immutable,
}
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Query(Option<ObjId>),
    Form,
    Headers(Guard),
}
impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Query(_) => "URLSearchParams",
            Self::Form => "FormData",
            Self::Headers(_) => "Headers",
        }
    }
}
#[derive(Clone)]
pub struct Pairs {
    pub(crate) kind: Kind,
    pub(crate) list: Entries,
}
impl Pairs {
    pub(crate) fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        let owner = if let Kind::Query(owner) = self.kind {
            owner
        } else {
            None
        };
        owner
            .into_iter()
            .chain(self.list.iter().filter_map(|(_, v)| {
                if let JsVal::Object(id) = v {
                    Some(*id)
                } else {
                    None
                }
            }))
    }
    pub(crate) fn query_string(&self) -> String {
        let mut buf = String::new();
        for (k, v) in &self.list {
            let JsVal::Str(s) = v else { continue };
            if !buf.is_empty() {
                buf.push('&')
            }
            buf.push_str(&encode_form_component(k));
            buf.push('=');
            buf.push_str(&encode_form_component(s));
        }
        buf
    }
    pub(crate) fn form_pairs(&self, rt: &JsRuntime) -> Vec<(String, String)> {
        self.list
            .iter()
            .map(|(name, value)| {
                let v = match value {
                    JsVal::Str(s) => s.to_string(),
                    _ => crate::blob::read(rt, value)
                        .and_then(|blob| blob.file.as_ref().map(|file| file.0.clone()))
                        .unwrap_or_default(),
                };
                (name.clone(), v)
            })
            .collect()
    }
    pub(crate) fn string_pairs(&self) -> Vec<(String, String)> {
        self.list
            .iter()
            .filter_map(|(k, v)| {
                if let JsVal::Str(s) = v {
                    Some((k.clone(), s.to_string()))
                } else {
                    None
                }
            })
            .collect()
    }
}
pub(crate) fn parse_query(query: &str) -> Entries {
    let decode =
        |s: &str| String::from_utf8_lossy(&percent_decode(&s.replace('+', " "))).into_owned();
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(LIMIT)
        .map(|pair| {
            let (name, v) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(name), JsVal::str(decode(v)))
        })
        .collect()
}
pub(crate) fn new(rt: &mut JsRuntime, kind: Kind, list: Entries) -> ObjId {
    // A script may replace a global constructor (including with an
    // accessor). Platform-created objects still use the interface
    // prototype registered in the current realm.
    let proto = rt.dom_interfaces[kind.name()];
    rt.alloc_obj(
        Some(proto),
        ObjectKind::Pairs(Box::new(Pairs { kind, list })),
    )
}
pub(crate) fn linked_query(rt: &mut JsRuntime, id: ObjId, query: &str) -> ObjId {
    new(rt, Kind::Query(Some(id)), parse_query(query))
}
pub(crate) fn refresh_query(rt: &mut JsRuntime, id: ObjId, query: &str) {
    if let ObjectKind::Pairs(p) = &mut rt.heap[id.0].kind {
        p.list = parse_query(query)
    }
}
fn sync(rt: &mut JsRuntime, id: ObjId) {
    let ObjectKind::Pairs(p) = &rt.heap[id.0].kind else {
        return;
    };
    if let Kind::Query(Some(owner)) = p.kind {
        let raw = p.query_string();
        if let ObjectKind::WebUrl(url) = &mut rt.heap[owner.0].kind {
            url.parsed.query = (!raw.is_empty()).then_some(raw);
        }
    }
}
fn receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<(ObjId, Kind), JsVal> {
    if let &JsVal::Object(o) = this
        && let ObjectKind::Pairs(p) = &rt.heap[o.0].kind
    {
        return Ok((o, p.kind));
    }
    Err(rt.throw_str("TypeError: Invalid name/value list receiver"))
}
fn key(rt: &mut JsRuntime, kind: Kind, args: &[JsVal], write: bool) -> Result<String, JsVal> {
    let Some(k) = args.first() else {
        return Err(rt.throw_str("TypeError: Missing name"));
    };
    let mut k = rt.checked_text(k)?.to_string();
    if let Kind::Headers(guard) = kind {
        if !is_valid_header_name(&k) {
            return Err(rt.throw_str("TypeError: Invalid header name"));
        }
        if write && guard == Guard::Immutable {
            return Err(rt.throw_str("TypeError: Headers are immutable"));
        }
        k.make_ascii_lowercase();
    }
    Ok(k)
}
fn normalize(rt: &mut JsRuntime, kind: Kind, v: &JsVal, name: Option<&JsVal>) -> ResultVal {
    if kind == Kind::Form {
        return crate::blob::form_value(rt, v, name);
    }
    let s = rt.checked_text(v)?.to_string();
    if matches!(kind, Kind::Headers(_)) {
        let s = s.trim_matches([' ', '\t', '\n', '\r']);
        if s.contains(['\x00', '\r', '\n']) || s.chars().any(|c| (c as u32) > 255) {
            return Err(rt.throw_str("TypeError: Invalid header value"));
        }
        return Ok(JsVal::str(s));
    }
    Ok(JsVal::str(s))
}
fn upsert(list: &mut Entries, k: String, v: JsVal, replace: bool, header: bool) {
    if replace {
        if let Some(i) = list.iter().position(|(key, _)| key == &k) {
            list[i].1 = v;
            let mut first = true;
            list.retain(|(key, _)| key != &k || std::mem::take(&mut first));
            return;
        }
    } else if header
        && k != "set-cookie"
        && let Some((_, JsVal::Str(prev))) = list.iter_mut().find(|(key, _)| key == &k)
        && let JsVal::Str(value) = &v
    {
        *prev = format!("{prev}, {value}").into();
        return;
    }
    if header {
        let at = list.partition_point(|(key, _)| key <= &k);
        list.insert(at, (k, v));
    } else {
        list.push((k, v));
    }
}
fn forbidden(kind: Kind, k: &str, v: Option<&JsVal>) -> bool {
    let value = match v {
        Some(JsVal::Str(s)) => &**s,
        _ => "",
    };
    match kind {
        Kind::Headers(Guard::Request) => forbidden_request_header(k, value),
        Kind::Headers(Guard::NoCors) => {
            forbidden_request_header(k, value)
                || v.is_some() && !ferrum_net::simple_header(k, value)
        }
        Kind::Headers(Guard::Response) => matches!(k, "set-cookie" | "set-cookie2"),
        _ => false,
    }
}
// A series of individual appends cannot bypass the no-cors size limit.
fn blocked(kind: Kind, list: &Entries, k: &str, v: &JsVal, replace: bool) -> bool {
    if forbidden(kind, k, Some(v)) {
        return true;
    }
    if matches!(kind, Kind::Headers(Guard::NoCors))
        && !replace
        && let Some((_, JsVal::Str(old))) = list.iter().find(|(n, _)| n == k)
        && let JsVal::Str(value) = v
    {
        return !ferrum_net::simple_header(k, &format!("{old}, {value}"));
    }
    false
}
fn mutate(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], replace: bool) -> ResultVal {
    let (o, kind) = receiver(rt, &this)?;
    let k = key(rt, kind, args, true)?;
    let Some(v) = args.get(1) else {
        return Err(rt.throw_str("TypeError: Missing value"));
    };
    let v = normalize(rt, kind, v, args.get(2))?;
    if let ObjectKind::Pairs(p) = &mut rt.heap[o.0].kind {
        if blocked(kind, &p.list, &k, &v, replace) {
            return Ok(JsVal::Undefined);
        }
        if p.list.len() >= LIMIT {
            return Err(rt.throw_str("RangeError: Too many entries"));
        }
        upsert(&mut p.list, k, v, replace, matches!(kind, Kind::Headers(_)));
        sync(rt, o);
    }
    Ok(JsVal::Undefined)
}
fn extra(rt: &mut JsRuntime, kind: Kind, args: &[JsVal]) -> Option<JsVal> {
    if matches!(kind, Kind::Query(_))
        && let Some(v) = args.get(1).filter(|v| !matches!(v, JsVal::Undefined))
    {
        return Some(JsVal::str(rt.val_to_string(v)));
    }
    None
}
fn delete(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (o, kind) = receiver(rt, &this)?;
    let k = key(rt, kind, args, true)?;
    let value = extra(rt, kind, args);
    if forbidden(kind, &k, None) {
        return Ok(JsVal::Undefined);
    }
    if let ObjectKind::Pairs(p) = &mut rt.heap[o.0].kind {
        p.list
            .retain(|(key, v)| key != &k || value.as_ref().is_some_and(|val| !val.strict_eq(v)));
        sync(rt, o);
    }
    Ok(JsVal::Undefined)
}
fn get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], all: bool) -> ResultVal {
    let (o, kind) = receiver(rt, &this)?;
    let k = key(rt, kind, args, false)?;
    let ObjectKind::Pairs(p) = &rt.heap[o.0].kind else {
        return Ok(JsVal::Null);
    };
    let mut vals = p
        .list
        .iter()
        .filter(|(name, _)| name == &k)
        .map(|(_, v)| v.clone());
    if all {
        let a = vals.collect();
        return Ok(JsVal::Object(rt.alloc_array(a)));
    }
    if matches!(kind, Kind::Headers(_)) && k == "set-cookie" {
        let items: Vec<_> = vals
            .filter_map(|v| {
                if let JsVal::Str(s) = v {
                    Some(s.to_string())
                } else {
                    None
                }
            })
            .collect();
        return Ok(if items.is_empty() {
            JsVal::Null
        } else {
            JsVal::str(items.join(", "))
        });
    }
    Ok(vals.next().unwrap_or(JsVal::Null))
}
fn has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (o, kind) = receiver(rt, &this)?;
    let k = key(rt, kind, args, false)?;
    let value = extra(rt, kind, args);
    let yes = matches!(&rt.heap[o.0].kind,ObjectKind::Pairs(p) if p.list.iter().any(|(key,v)|key==&k&&value.as_ref().is_none_or(|val|val.strict_eq(v))));
    Ok(JsVal::Bool(yes))
}

fn next(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let JsVal::Object(o) = this else {
        return Err(rt.throw_str("TypeError: Invalid iterator"));
    };
    let ObjectKind::PairIter {
        source,
        index,
        mode,
    } = rt.heap[o.0].kind
    else {
        return Err(rt.throw_str("TypeError: Invalid iterator"));
    };
    let res = rt.alloc_plain_obj();
    let entry = match &rt.heap[source.0].kind {
        ObjectKind::Pairs(p) => p.list.get(index).cloned(),
        _ => None,
    };
    let done = entry.is_none();
    let value = if let Some((k, v)) = entry {
        rt.heap[o.0].kind = ObjectKind::PairIter {
            source,
            index: index + 1,
            mode,
        };
        match mode {
            0 => JsVal::str(k),
            1 => v,
            _ => JsVal::Object(rt.alloc_array(vec![JsVal::str(k), v])),
        }
    } else {
        JsVal::Undefined
    };
    rt.set_prop_raw(res, "value", value);
    rt.set_prop_raw(res, "done", JsVal::Bool(done));
    Ok(JsVal::Object(res))
}
fn iter(rt: &mut JsRuntime, this: JsVal, mode: u8) -> ResultVal {
    let (source, kind) = receiver(rt, &this)?;
    let tag = match kind {
        Kind::Headers(_) => "Headers Iterator",
        Kind::Form => "FormData Iterator",
        Kind::Query(_) => "URLSearchParams Iterator",
    };
    let proto = if let Some(&p) = rt.dom_interfaces.get(tag) {
        p
    } else {
        let p = rt.alloc_obj(Some(rt.iterator_prototype()), ObjectKind::Ordinary);
        rt.set_native_method(p, "next", next);
        rt.heap[p.0].props.get_mut("next").unwrap().enumerable = true;
        rt.set_hidden(p, "@@toStringTag", JsVal::str(tag));
        rt.dom_interfaces.insert(tag, p);
        p
    };
    let it = rt.alloc_obj(
        Some(proto),
        ObjectKind::PairIter {
            source,
            index: 0,
            mode,
        },
    );
    Ok(JsVal::Object(it))
}
fn for_each(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let (o, _) = receiver(rt, &this)?;
    let Some(&JsVal::Object(cb))=args.first().filter(|v|matches!(v,JsVal::Object(f) if matches!(rt.heap[f.0].kind,ObjectKind::Function(_)|ObjectKind::Proxy{..})))else{
        return Err(rt.throw_str("TypeError: Expected a callback"))
    };
    let ctx = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    for i in 0..LIMIT {
        let ObjectKind::Pairs(p) = &rt.heap[o.0].kind else {
            break;
        };
        let Some((k, v)) = p.list.get(i).cloned() else {
            break;
        };
        rt.call_function(cb, ctx.clone(), &[v, JsVal::str(k), this.clone()])?;
    }
    Ok(JsVal::Undefined)
}

fn initial(rt: &mut JsRuntime, kind: Kind, value: &JsVal) -> Result<Entries, JsVal> {
    if matches!(value, JsVal::Undefined) {
        return Ok(Vec::new());
    }
    let JsVal::Object(o) = value else {
        if matches!(kind, Kind::Query(_)) {
            let raw = rt.val_to_string(value);
            return Ok(parse_query(raw.strip_prefix('?').unwrap_or(&raw)));
        }
        return Err(rt.throw_str("TypeError: Expected a sequence or record"));
    };
    let mut list = Vec::new();
    let mut push = |rt: &mut JsRuntime, k: JsVal, v: JsVal| -> Result<(), JsVal> {
        let key = key(rt, kind, &[k], false)?;
        let val = normalize(rt, kind, &v, None)?;
        if blocked(kind, &list, &key, &val, false) {
            return Ok(());
        }
        if list.len() >= LIMIT {
            return Err(rt.throw_str("RangeError: Too many entries"));
        }
        upsert(&mut list, key, val, false, matches!(kind, Kind::Headers(_)));
        Ok(())
    };
    if matches!(
        rt.heap[o.0].kind,
        ObjectKind::Array(_) | ObjectKind::Map(_) | ObjectKind::Set(_)
    ) || !rt.get_prop(value, "@@iterator")?.is_nullish()
    {
        for item in rt.iterable_to_vec(value)? {
            if !matches!(item, JsVal::Object(_)) {
                return Err(rt.throw_str("TypeError: Invalid sequence entry"));
            }
            let mut pair = rt.iterable_to_vec(&item)?;
            if pair.len() != 2 {
                return Err(rt.throw_str("TypeError: Expected key and value"));
            }
            let v = pair.pop().unwrap();
            push(rt, pair.pop().unwrap(), v)?;
        }
    } else {
        // Web IDL records check each descriptor and convert its key
        // before the value getter runs. Proxies can observe this order.
        for k in rt.checked_keys(value, false, true)? {
            if !rt.checked_slot(*o, &k)?.is_some_and(|slot| slot.enumerable) {
                continue;
            }
            let name = crate::vm::symbols::key(&k);
            if matches!(name, JsVal::Symbol(_))
                || matches!(kind, Kind::Headers(_)) && k.chars().any(|c| c as u32 > 255)
            {
                return Err(rt.throw_str("TypeError: Invalid record name"));
            }
            let v = rt.get_prop(value, &k)?;
            push(rt, name, v)?;
        }
    }
    Ok(list)
}
pub(crate) fn init_headers(
    rt: &mut JsRuntime,
    value: &JsVal,
    guard: Guard,
) -> Result<Vec<(String, String)>, JsVal> {
    let kind = Kind::Headers(guard);
    let pairs = Pairs {
        kind,
        list: initial(rt, kind, value)?,
    };
    Ok(pairs.string_pairs())
}
pub(crate) fn headers(rt: &mut JsRuntime, items: &[(String, String)], guard: Guard) -> ObjId {
    let mut list = Vec::new();
    for (k, v) in items {
        let k = k.to_ascii_lowercase();
        if matches!(guard, Guard::Immutable | Guard::Response)
            && matches!(k.as_str(), "set-cookie" | "set-cookie2")
        {
            continue;
        }
        upsert(
            &mut list,
            k,
            JsVal::str(v.trim_matches([' ', '\t'])),
            false,
            true,
        );
    }
    new(rt, Kind::Headers(guard), list)
}
pub(crate) fn from_form(
    rt: &mut JsRuntime,
    form: ferrum_html::NodeId,
    submitter: Option<ferrum_html::NodeId>,
) -> Result<ObjId, JsVal> {
    if rt.form_data_stack.contains(&form) {
        return Err(rt.throw_str("InvalidStateError: Already constructing the entry list"));
    }
    let list = forms::entries(&rt.doc, form, submitter)
        .into_iter()
        .map(|(k, v)| (k, JsVal::str(v)))
        .collect();
    let o = new(rt, Kind::Form, list);
    rt.form_data_stack.push(form);
    let ev = events::create(rt, "formdata", true);
    rt.set_prop_raw(ev, "formData", JsVal::Object(o));
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
    events::dispatch_dom(rt, Some(form), ev);
    rt.form_data_stack.pop();
    Ok(o)
}
fn form_data(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let Some(input) = args.first().filter(|v| !matches!(v, JsVal::Undefined)) else {
        return Ok(JsVal::Object(new(rt, Kind::Form, Vec::new())));
    };
    let Some(form) = unwrap_dom_node(rt, input)
        .filter(|&n| rt.doc.as_element(n).is_some_and(|e| e.tag_name == "form"))
    else {
        return Err(rt.throw_str("TypeError: Expected a form"));
    };
    let submitter = if let Some(value) = args.get(1).filter(|v| !v.is_nullish()) {
        let Some(n) = unwrap_dom_node(rt, value).filter(|&n| {
            rt.doc
                .as_element(n)
                .is_some_and(|e| matches!(forms::control_kind(e).as_str(), "submit" | "image"))
        }) else {
            return Err(rt.throw_str("TypeError: Expected a submit button"));
        };
        if forms::owner(&rt.doc, n) != Some(form) {
            return Err(rt.throw_str("NotFoundError: Not a member of the form"));
        }
        Some(n)
    } else {
        None
    };
    Ok(JsVal::Object(from_form(rt, form, submitter)?))
}
fn setup(rt: &mut JsRuntime, kind: Kind, make: crate::value::NativeFn) {
    let proto = rt.alloc_plain_obj();
    let ctor = rt.alloc_native_fn(kind.name(), make);
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_global(kind.name(), JsVal::Object(ctor));
    rt.set_native_method(proto, "append", |rt, this, args| {
        mutate(rt, this, args, false)
    });
    rt.set_native_method(proto, "set", |rt, this, args| mutate(rt, this, args, true));
    rt.set_native_method(proto, "delete", delete);
    rt.set_native_method(proto, "get", |rt, this, args| get(rt, this, args, false));
    rt.set_native_method(proto, "has", has);
    if matches!(kind, Kind::Headers(_)) {
        rt.set_native_method(proto, "getSetCookie", |rt, this, _| {
            get(rt, this, &[JsVal::str("set-cookie")], true)
        });
    } else {
        rt.set_native_method(proto, "getAll", |rt, this, args| get(rt, this, args, true));
    }
    if matches!(kind, Kind::Query(_)) {
        rt.set_native_method(proto, "sort", |rt, this, _| {
            let (id, _) = receiver(rt, &this)?;
            if let ObjectKind::Pairs(p) = &mut rt.heap[id.0].kind {
                p.list
                    .sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
                sync(rt, id);
            }
            Ok(JsVal::Undefined)
        });
        rt.set_native_method(proto, "toString", |rt, this, _| {
            let (id, _) = receiver(rt, &this)?;
            if let ObjectKind::Pairs(p) = &rt.heap[id.0].kind {
                return Ok(JsVal::str(p.query_string()));
            }
            Ok(JsVal::str(""))
        });
    }
    rt.set_native_method(proto, "forEach", for_each);
    rt.set_native_method(proto, "keys", |rt, this, _| iter(rt, this, 0));
    rt.set_native_method(proto, "values", |rt, this, _| iter(rt, this, 1));
    let entries = rt.alloc_native_fn("entries", |rt, this, _| iter(rt, this, 2));
    rt.set_hidden(proto, "entries", JsVal::Object(entries));
    rt.set_hidden(proto, "@@iterator", JsVal::Object(entries));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(kind.name()));
    rt.dom_interfaces.insert(kind.name(), proto);
    crate::web_apis::idl::finish(rt,kind.name(),None,0,
        "get getAll has delete forEach", "set append");

}
pub(crate) fn install(rt: &mut JsRuntime) {
    setup(rt, Kind::Query(None), |rt, _, args| {
        let kind = Kind::Query(None);
        let list = initial(rt, kind, args.first().unwrap_or(&JsVal::Undefined))?;
        Ok(JsVal::Object(new(rt, kind, list)))
    });
    setup(rt, Kind::Headers(Guard::None), |rt, _, args| {
        let kind = Kind::Headers(Guard::None);
        let list = initial(rt, kind, args.first().unwrap_or(&JsVal::Undefined))?;
        Ok(JsVal::Object(new(rt, kind, list)))
    });
    setup(rt, Kind::Form, form_data);
}
