//! MutationObserver bindings. DOM records are collected synchronously and
//! exposed in one microtask per checkpoint, interleaved with promise jobs.
use crate::collections::{self, Source};
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::{ConsoleEntry, JsRuntime, LogLevel};
use crate::web_apis::{unwrap_dom_node, wrap_dom_node};
use ferrum_html::mutation::{Change, Options};

fn receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && matches!(rt.heap[id.0].kind, ObjectKind::MutationObserver(_))
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: expected MutationObserver"))
}
fn observe(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let observer = receiver(rt, &this)?;
    let Some(root) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(rt.throw_str("TypeError: expected Node"));
    };
    let Some(options @ JsVal::Object(_)) = args.get(1) else {
        return Err(rt.throw_str("TypeError: observe requires an options dictionary"));
    };
    let attr = rt.get_prop(options, "attributes")?;
    let data = rt.get_prop(options, "characterData")?;
    let attr_old = rt.get_prop(options, "attributeOldValue")?;
    let data_old = rt.get_prop(options, "characterDataOldValue")?;
    let filter = match rt.get_prop(options, "attributeFilter")? {
        JsVal::Undefined => None,
        v @ JsVal::Object(_) => Some(
            rt.iterable_to_vec(&v)?
                .iter()
                .map(|v| rt.val_to_string(v))
                .collect::<Vec<_>>(),
        ),
        _ => return Err(rt.throw_str("TypeError: attributeFilter must be a sequence")),
    };
    let attributes = if matches!(attr, JsVal::Undefined) {
        !matches!(attr_old, JsVal::Undefined) || filter.is_some()
    } else {
        attr.to_bool()
    };
    let character_data = if matches!(data, JsVal::Undefined) {
        !matches!(data_old, JsVal::Undefined)
    } else {
        data.to_bool()
    };
    let opt = Options {
        child_list: rt.get_prop(options, "childList")?.to_bool(),
        subtree: rt.get_prop(options, "subtree")?.to_bool(),
        attribute_old_value: attr_old.to_bool(),
        character_data_old_value: data_old.to_bool(),
        attributes,
        character_data,
        filter,
    };
    if !(attributes || character_data || opt.child_list)
        || (!attributes && (opt.attribute_old_value || opt.filter.is_some()))
        || (!character_data && opt.character_data_old_value)
    {
        return Err(rt.throw_str("TypeError: invalid mutation observation options"));
    }
    rt.doc.mutations.register(observer.0, root, opt);
    Ok(JsVal::Undefined)
}

fn take(rt: &mut JsRuntime, id: ObjId) -> JsVal {
    let pending = rt.doc.mutations.take(id.0);
    let mut items = Vec::with_capacity(pending.len());
    let empty_nodes: std::rc::Rc<Vec<ferrum_html::NodeId>> = std::rc::Rc::new(Vec::new());
    for record in pending {
        let obj = rt.alloc_obj(
            Some(rt.dom_interfaces["MutationRecord"]),
            ObjectKind::Ordinary,
        );
        let mut prev = JsVal::Null;
        let mut next = JsVal::Null;
        let mut added: Option<Vec<ferrum_html::NodeId>> = None;
        let mut removed: Option<Vec<ferrum_html::NodeId>> = None;
        let mut name = JsVal::Null;
        let mut attr_ns = JsVal::Null;
        let ty = match record.change.as_ref() {
            Change::Attribute {
                local_name,
                namespace,
            } => {
                name = JsVal::str(local_name);
                if let Some(ns) = namespace {
                    attr_ns = JsVal::str(ns);
                }
                "attributes"
            }
            Change::Data => "characterData",
            Change::ChildList(kids) => {
                if let Some(n) = kids.previous {
                    prev = wrap_dom_node(rt, n);
                }
                if let Some(n) = kids.next {
                    next = wrap_dom_node(rt, n);
                }
                if !kids.added.is_empty() {
                    added = Some(kids.added.clone());
                }
                if !kids.removed.is_empty() {
                    removed = Some(kids.removed.clone());
                }
                "childList"
            }
        };
        let target = wrap_dom_node(rt, record.target);
        let added_rc = added.map(std::rc::Rc::new).unwrap_or_else(|| std::rc::Rc::clone(&empty_nodes));
        let removed_rc = removed.map(std::rc::Rc::new).unwrap_or_else(|| std::rc::Rc::clone(&empty_nodes));
        let added = collections::create(rt, record.target, Source::Snapshot(added_rc));
        let removed = collections::create(rt, record.target, Source::Snapshot(removed_rc));
        for (k, v) in [
            ("target", target),
            ("type", JsVal::str(ty)),
            ("attributeName", name),
            ("attributeNamespace", attr_ns),
            ("previousSibling", prev),
            ("nextSibling", next),
            (
                "oldValue",
                record
                    .old_value
                    .as_deref()
                    .map(JsVal::str)
                    .unwrap_or(JsVal::Null),
            ),
            ("addedNodes", added),
            ("removedNodes", removed),
        ] {
            rt.set_prop_raw(obj, k, v);
        }
        items.push(JsVal::Object(obj));
    }
    JsVal::Object(rt.alloc_array(items))
}

pub(crate) fn notify(rt: &mut JsRuntime) {
    let mut listeners = rt.doc.mutations.delivery();
    while let Some(index) = listeners.pop_front() {
        if rt.step_budget == 0 {
            listeners.push_front(index);
            rt.doc.mutations.defer_delivery(listeners);
            break;
        }
        rt.doc.mutations.expire_detached(index);
        let ObjectKind::MutationObserver(callback) = rt.heap[index].kind else {
            continue;
        };
        let obs_realm = rt.heap.get(index).map_or(0, |o| o.realm);
        if !rt.is_live_context_realm(obs_realm) {
            let _ = rt.doc.mutations.take(index);
            continue;
        }
        let observer = JsVal::Object(ObjId::new(index));
        rt.with_realm(obs_realm, |rt| {
            let records = take(rt, ObjId::new(index));
            if let JsVal::Object(id) = records
                && matches!(&rt.heap[id.0].kind, ObjectKind::Array(v) if v.is_empty())
            {
                return;
            }
            if let Err(e) = rt.call_function(callback, observer.clone(), &[records, observer]) {
                let text = rt.format_console_val(&e, 0);
                rt.push_console_entry(ConsoleEntry {
                    level: LogLevel::Error,
                    text: format!("MutationObserver: {text}"),
                });
            }
        });
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let ctor=rt.alloc_native_fn("MutationObserver",|rt,_,args|{
        let Some(&JsVal::Object(callback))=args.first().filter(|v|matches!(v,JsVal::Object(f) if matches!(rt.heap[f.0].kind,ObjectKind::Function(_)|ObjectKind::Proxy{..}))) else{
            return Err(rt.throw_str("TypeError: MutationObserver requires a callback"))
        };
        let proto=rt.dom_interfaces["MutationObserver"];
        Ok(JsVal::Object(rt.alloc_obj(Some(proto),ObjectKind::MutationObserver(callback))))
    });
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("MutationObserver", proto);
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    rt.set_global("MutationObserver", JsVal::Object(ctor));
    rt.set_global("WebKitMutationObserver", JsVal::Object(ctor));
    rt.set_native_method(proto, "observe", observe);
    rt.set_native_method(proto, "takeRecords", |rt, this, _| {
        let id = receiver(rt, &this)?;
        Ok(take(rt, id))
    });
    rt.set_native_method(proto, "disconnect", |rt, this, _| {
        let id = receiver(rt, &this)?;
        rt.doc.mutations.disconnect(id.0);
        Ok(JsVal::Undefined)
    });
}
