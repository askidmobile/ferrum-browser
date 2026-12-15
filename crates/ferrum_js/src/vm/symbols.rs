//! Symbols have a unique identity or registry key, distinct from their
//! optional description. Well-known symbols have the standard Symbol.* names.
use super::*;
const WELL_KNOWN: &[(&str, &str)] = &[
    ("asyncDispose", "Symbol.asyncDispose"),
    ("asyncIterator", "Symbol.asyncIterator"),
    ("dispose", "Symbol.dispose"),
    ("hasInstance", "Symbol.hasInstance"),
    ("isConcatSpreadable", "Symbol.isConcatSpreadable"),
    ("iterator", "Symbol.iterator"),
    ("match", "Symbol.match"),
    ("matchAll", "Symbol.matchAll"),
    ("replace", "Symbol.replace"),
    ("search", "Symbol.search"),
    ("species", "Symbol.species"),
    ("split", "Symbol.split"),
    ("toPrimitive", "Symbol.toPrimitive"),
    ("toStringTag", "Symbol.toStringTag"),
    ("unscopables", "Symbol.unscopables"),
];

// Preserve unmatched UTF-16 surrogates without making two different registry
// keys compare equal via their lossy display strings.
fn encode(s: &JsString) -> String {
    if s.raw_units().is_none() && !s.starts_with('\0') {
        return s.to_string();
    }
    let mut out = String::from("\0");
    use std::fmt::Write;
    for unit in s.units() {
        let _ = write!(out, "{unit:04x}");
    }
    out
}
fn decode(text: &str) -> JsString {
    if let Some(raw) = text.strip_prefix('\0')
        && raw.is_ascii()
        && raw.len() % 4 == 0
    {
        let units: Option<Vec<u16>> = (0..raw.len())
            .step_by(4)
            .map(|i| u16::from_str_radix(&raw[i..i + 4], 16).ok())
            .collect();
        if let Some(units) = units {
            return JsString::from_units(&units);
        }
    }
    JsString::from(text)
}
pub(super) fn description(key: &str) -> Option<JsString> {
    if let Some(reg) = key.strip_prefix("@@global:") {
        return Some(decode(reg));
    }
    if let Some(raw) = key.strip_prefix("@@sym:") {
        return raw.split_once(':').map(|(_, n)| decode(n));
    }
    let name = key.strip_prefix("@@")?;
    WELL_KNOWN
        .iter()
        .find(|&&(n, _)| n == name)
        .map(|&(_, s)| JsString::from(s))
}
pub(super) fn display(key: &str) -> JsString {
    let mut s = JsString::from("Symbol(");
    if let Some(d) = description(key) {
        s.append_js(&d)
    }
    s.append(")");
    s
}
fn symbol(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> Result<JsVal, JsVal> {
    let name = match a.first() {
        None | Some(JsVal::Undefined) => None,
        Some(v) => Some(encode(&rt.checked_text(v)?)),
    };
    rt.next_symbol_id = rt
        .next_symbol_id
        .checked_add(1)
        .ok_or_else(|| rt.throw_str("RangeError: symbol registry exhausted"))?;
    let id = rt.next_symbol_id;
    Ok(JsVal::symbol(match name {
        Some(name) => format!("@@sym:{id}:{name}"),
        None => format!("@@sym:{id}"),
    }))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let c = rt.alloc_native_fn("Symbol", symbol);
    for &(name, _) in WELL_KNOWN {
        rt.set_hidden(c, name, JsVal::symbol(format!("@@{name}")));
    }
    rt.set_native_method(c, "for", |rt, _, a| {
        let key = rt.checked_text(a.first().unwrap_or(&JsVal::Undefined))?;
        Ok(JsVal::symbol(format!("@@global:{}", encode(&key))))
    });
    rt.set_native_method(c, "keyFor", |rt, _, a| {
        let Some(JsVal::Symbol(s)) = a.first() else {
            return Err(rt.throw_str("TypeError: expected a symbol"));
        };
        Ok(s.strip_prefix("@@global:")
            .map_or(JsVal::Undefined, |k| JsVal::Str(decode(k))))
    });
    let p = rt.alloc_plain_obj();
    rt.symbol_proto = p;
    rt.set_hidden(p, "constructor", JsVal::Object(c));
    rt.set_native_method(p, "valueOf", |rt, t, _| primitives::unwrap(rt, t, "Symbol"));
    rt.set_native_method(p, "toString", |rt, t, _| {
        let JsVal::Symbol(k) = primitives::unwrap(rt, t, "Symbol")? else {
            unreachable!()
        };
        Ok(JsVal::Str(display(&k)))
    });
    rt.native_getter(p, "description", "get description", |rt, t, _| {
        let JsVal::Symbol(k) = primitives::unwrap(rt, t, "Symbol")? else {
            unreachable!()
        };
        Ok(description(&k).map_or(JsVal::Undefined, JsVal::Str))
    });
    let f = rt.alloc_native_fn("[Symbol.toPrimitive]", |rt, t, _| {
        primitives::unwrap(rt, t, "Symbol")
    });
    rt.heap[f.0].constructible = false;
    rt.heap[f.0].native_length = 1;
    rt.set_hidden(p, "@@toPrimitive", JsVal::Object(f));
    rt.heap[p.0]
        .props
        .get_mut("@@toPrimitive")
        .unwrap()
        .writable = false;
    rt.set_hidden(p, "@@toStringTag", JsVal::str("Symbol"));
    rt.set_hidden(c, "prototype", JsVal::Object(p));
    rt.set_global("Symbol", JsVal::Object(c));
}

// The VM uses @@ names internally for symbol keys. Escape user strings in
// that namespace, including the escape prefix itself. Property tables keep
// their allocation-free lookup path for ordinary names and numeric indices.
pub(crate) fn escape(name: &str) -> std::borrow::Cow<'_, str> {
    if name.starts_with("@@") || name.starts_with('\0') {
        std::borrow::Cow::Owned(format!("\0{name}"))
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}
pub(crate) fn ordinary(name: &str) -> &str {
    name.strip_prefix('\0').unwrap_or(name)
}
pub(crate) fn encode_name(name: JsString) -> JsString {
    if name.raw_units().is_some() {
        return JsString::from(format!("\0u{}", encode(&name)));
    }
    if name.starts_with("@@") || name.starts_with('\0') {
        JsString::from(format!("\0{name}"))
    } else {
        name
    }
}
pub(crate) fn key(name: &str) -> JsVal {
    if name.starts_with("@@") {
        JsVal::symbol(name)
    } else if let Some(raw) = name.strip_prefix("\0u") {
        JsVal::Str(decode(raw))
    } else {
        JsVal::str(ordinary(name))
    }
}
