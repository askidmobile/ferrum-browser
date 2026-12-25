//! Shared Web IDL member descriptors. ECMAScript built-ins and Web IDL
//! operations have different enumeration and receiver rules.
use super::*;

/// Finish an interface once all its own attributes and operations have been
/// installed. The constructor inherits from the parent interface object.
pub(crate) fn finish(
    rt: &mut JsRuntime,
    name: &str,
    parent: Option<&str>,
    arity: u8,
    one: &str,
    two: &str,
) {
    let proto = rt.dom_interfaces[name];
    let JsVal::Object(ctor) = rt.heap[proto.0].props["constructor"].value else {
        return;
    };
    if let Some(parent) = parent
        && let Some(base) = crate::events::prototype(rt, parent)
    {
        rt.heap[proto.0].set_proto(Some(base));
        if let Some(JsVal::Object(c)) = rt.heap[base.0]
            .props
            .get("constructor")
            .map(|p| p.value.clone())
        {
            rt.heap[ctor.0].set_proto(Some(c));
        }
    }
    rt.heap[ctor.0].native_length = arity;
    if let Some(slot) = rt.heap[rt.global_obj.0].props.get_mut(name) {
        slot.enumerable = false;
    }
    if let Some(slot) = rt.heap[ctor.0].props.get_mut("prototype") {
        slot.writable = false;
        slot.enumerable = false;
        slot.configurable = false;
    }
    if let Some(slot) = rt.heap[proto.0].props.get_mut("@@toStringTag") {
        slot.writable = false;
    }
    for owner in [ctor, proto] {
        let names = rt.heap[owner.0]
            .props
            .keys()
            .filter(|k| {
                !k.starts_with("@@")
                    && !matches!(&***k, "constructor" | "prototype")
                    && (owner == proto || !matches!(&***k, "name" | "length"))
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in names {
            let slot = rt.heap[owner.0].props.get_mut(&key).unwrap();
            slot.enumerable = true;
            let setter = slot.setter();
            if let JsVal::Object(op) = slot.value {
                let n = if one.split_ascii_whitespace().any(|k| k == &*key) {
                    1
                } else if two.split_ascii_whitespace().any(|k| k == &*key) {
                    2
                } else {
                    0
                };
                rt.heap[op.0].native_length = n;
            }
            if let Some(f) = setter {
                rt.heap[f.0].native_length = 1;
            }
        }
    }
}
