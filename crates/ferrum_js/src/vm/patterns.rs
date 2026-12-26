//! ECMAScript RegExp and the symbol hooks used by String.prototype.
//! Compiled instructions belong to the pattern. lastIndex and custom
//! exec methods belong to individual JS objects.
use super::*;
use crate::regexp::{Pattern, RegexMatch};
type Value = Result<JsVal, JsVal>;
const MAX_RESULTS: usize = 100_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const FLAGS: [(&str, char); 8] = [
    ("hasIndices", 'd'),
    ("global", 'g'),
    ("ignoreCase", 'i'),
    ("multiline", 'm'),
    ("dotAll", 's'),
    ("unicode", 'u'),
    ("unicodeSets", 'v'),
    ("sticky", 'y'),
];

fn object(rt: &mut JsRuntime, v: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = v {
        Ok(*id)
    } else {
        Err(rt.throw_str("TypeError: RegExp requires an object receiver"))
    }
}
fn text(rt: &mut JsRuntime, v: &JsVal) -> Result<JsString, JsVal> {
    match rt.primitive(v, "string")? {
        JsVal::Symbol(_) => Err(rt.throw_str("TypeError: Cannot convert a Symbol to a string")),
        JsVal::Str(s) => Ok(s),
        other => Ok(JsString::from(rt.default_string(&other))),
    }
}
fn number(rt: &mut JsRuntime, v: &JsVal) -> Result<f64, JsVal> {
    rt.number_checked(v)
}
fn limit(rt: &mut JsRuntime, v: &JsVal) -> Result<usize, JsVal> {
    Ok((number(rt, v)? as usize).min(9007199254740991))
}
fn string_property(rt: &mut JsRuntime, v: &JsVal, key: &str) -> Result<JsString, JsVal> {
    let raw = rt.get_prop(v, key)?;
    text(rt, &raw)
}
fn arg(args: &[JsVal], n: usize) -> &JsVal {
    args.get(n).unwrap_or(&JsVal::Undefined)
}

const LEGACY_STATE_KEY: &str = "@@legacyRegExpStatics";
const LEGACY_PAREN_KEYS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

fn legacy_state(rt: &JsRuntime) -> ObjId {
    match rt.heap[rt.regexp_ctor.0]
        .props
        .get(LEGACY_STATE_KEY)
        .map(|slot| &slot.value)
    {
        Some(JsVal::Object(id)) => *id,
        _ => unreachable!("RegExp legacy state is installed with the constructor"),
    }
}
fn legacy_check_receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<(), JsVal> {
    if matches!(this, JsVal::Object(id) if *id == rt.regexp_ctor) {
        Ok(())
    } else {
        Err(rt.throw_str(
            "TypeError: RegExp legacy static property requires the RegExp constructor",
        ))
    }
}
fn legacy_get(rt: &mut JsRuntime, this: JsVal, field: &str) -> Value {
    legacy_check_receiver(rt, &this)?;
    let state = legacy_state(rt);
    Ok(rt.heap[state.0]
        .props
        .get(field)
        .map_or(JsVal::Undefined, |slot| slot.value.clone()))
}
fn legacy_set(rt: &mut JsRuntime, this: JsVal, field: &str, value: &JsVal) -> Value {
    legacy_check_receiver(rt, &this)?;
    let value = text(rt, value)?;
    let state = legacy_state(rt);
    rt.set_prop_raw(state, field, JsVal::Str(value));
    Ok(JsVal::Undefined)
}
fn legacy_update(rt: &mut JsRuntime, input: &JsString, m: &RegexMatch<JsString>) {
    let state = legacy_state(rt);
    let full = m
        .captures
        .first()
        .cloned()
        .flatten()
        .unwrap_or_else(|| JsString::from(""));
    let len = input.utf16_len();
    let left = rt.string_index.substring(input, 0, m.start.min(len));
    let right = rt.string_index.substring(input, m.end.min(len), len);
    rt.set_prop_raw(state, "input", JsVal::Str(input.clone()));
    rt.set_prop_raw(state, "lastMatch", JsVal::Str(full));
    rt.set_prop_raw(state, "leftContext", JsVal::Str(left));
    rt.set_prop_raw(state, "rightContext", JsVal::Str(right));
    let empty = JsVal::str("");
    for (i, capture) in m.captures.iter().enumerate().skip(1).take(9) {
        let value = capture
            .as_ref()
            .map_or_else(|| empty.clone(), |s| JsVal::Str(s.clone()));
        rt.set_prop_raw(state, LEGACY_PAREN_KEYS[i - 1], value);
    }
    for i in m.captures.len().max(1)..=9 {
        rt.set_prop_raw(state, LEGACY_PAREN_KEYS[i - 1], empty.clone());
    }
    let last_paren = if m.captures.len() > 1 {
        m.captures
            .last()
            .cloned()
            .flatten()
            .map_or_else(|| JsVal::str(""), JsVal::Str)
    } else {
        JsVal::str("")
    };
    rt.set_prop_raw(state, "lastParen", last_paren);
}

macro_rules! legacy_getter {
    ($name:ident, $field:literal) => {
        fn $name(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
            legacy_get(rt, this, $field)
        }
    };
}
legacy_getter!(legacy_input_get, "input");
legacy_getter!(legacy_last_match_get, "lastMatch");
legacy_getter!(legacy_last_paren_get, "lastParen");
legacy_getter!(legacy_left_context_get, "leftContext");
legacy_getter!(legacy_right_context_get, "rightContext");
legacy_getter!(legacy_paren1_get, "1");
legacy_getter!(legacy_paren2_get, "2");
legacy_getter!(legacy_paren3_get, "3");
legacy_getter!(legacy_paren4_get, "4");
legacy_getter!(legacy_paren5_get, "5");
legacy_getter!(legacy_paren6_get, "6");
legacy_getter!(legacy_paren7_get, "7");
legacy_getter!(legacy_paren8_get, "8");
legacy_getter!(legacy_paren9_get, "9");

fn legacy_input_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    legacy_set(rt, this, "input", arg(args, 0))
}
fn install_legacy_accessors(rt: &mut JsRuntime, ctor: ObjId) {
    let state = rt.alloc_plain_obj();
    for field in [
        "input",
        "lastMatch",
        "lastParen",
        "leftContext",
        "rightContext",
        "1",
        "2",
        "3",
        "4",
        "5",
        "6",
        "7",
        "8",
        "9",
    ] {
        rt.set_hidden(state, field, JsVal::str(""));
    }
    rt.set_hidden(ctor, LEGACY_STATE_KEY, JsVal::Object(state));
    let getters: [(&str, &'static str, NativeFn); 19] = [
        ("input", "get input", legacy_input_get),
        ("$_", "get $_", legacy_input_get),
        ("lastMatch", "get lastMatch", legacy_last_match_get),
        ("$&", "get $&", legacy_last_match_get),
        ("lastParen", "get lastParen", legacy_last_paren_get),
        ("$+", "get $+", legacy_last_paren_get),
        ("leftContext", "get leftContext", legacy_left_context_get),
        ("$`", "get $`", legacy_left_context_get),
        ("rightContext", "get rightContext", legacy_right_context_get),
        ("$'", "get $'", legacy_right_context_get),
        ("$1", "get $1", legacy_paren1_get),
        ("$2", "get $2", legacy_paren2_get),
        ("$3", "get $3", legacy_paren3_get),
        ("$4", "get $4", legacy_paren4_get),
        ("$5", "get $5", legacy_paren5_get),
        ("$6", "get $6", legacy_paren6_get),
        ("$7", "get $7", legacy_paren7_get),
        ("$8", "get $8", legacy_paren8_get),
        ("$9", "get $9", legacy_paren9_get),
    ];
    for (prop, name, func) in getters {
        rt.native_getter(ctor, prop, name, func);
    }
    for (prop, name) in [("input", "set input"), ("$_", "set $_")] {
        let setter = rt.alloc_native_fn(name, legacy_input_set);
        rt.heap[setter.0].constructible = false;
        rt.heap[setter.0].native_length = 1;
        rt.heap[ctor.0].accessor(prop, setter, false, false);
    }
}
fn write_index(rt: &mut JsRuntime, rx: &JsVal, value: JsVal) -> Result<(), JsVal> {
    if let JsVal::Object(id) = rx
        && matches!(rt.heap[id.0].kind, ObjectKind::Regex { .. })
        && let Some(slot) = rt.heap[id.0].props.get_mut("lastIndex")
        && !slot.accessor
        && slot.writable
        && matches!(slot.value, JsVal::Number(_))
        && let JsVal::Number(number) = &value
    {
        slot.value = JsVal::Number(*number);
        return Ok(());
    }
    let obj = object(rt, rx)?;
    if !rt.set_through(obj, "lastIndex", value, rx)? {
        return Err(rt.throw_str("TypeError: Cannot assign to RegExp.lastIndex"));
    }
    Ok(())
}
fn read_index(rt: &mut JsRuntime, rx: &JsVal) -> Result<usize, JsVal> {
    if let JsVal::Object(id) = rx
        && matches!(rt.heap[id.0].kind, ObjectKind::Regex { .. })
        && let Some(slot) = rt.heap[id.0].props.get("lastIndex")
        && !slot.accessor
        && let JsVal::Number(n) = &slot.value
    {
        return Ok((*n as usize).min(9007199254740991));
    }
    let raw = rt.get_prop(rx, "lastIndex")?;
    limit(rt, &raw)
}
fn advance(rt: &mut JsRuntime, text: &JsString, i: usize, unicode: bool) -> usize {
    let pair = unicode
        && matches!(rt.string_index.unit(text, i), Some(0xd800..=0xdbff))
        && matches!(rt.string_index.unit(text, i + 1), Some(0xdc00..=0xdfff));
    i.saturating_add(if pair { 2 } else { 1 })
}

pub(super) fn is_regex(rt: &mut JsRuntime, v: &JsVal) -> Result<bool, JsVal> {
    let JsVal::Object(id) = v else {
        return Ok(false);
    };
    // Intrinsic RegExp with the untouched built-in @@match hook is a regexp
    // without reading through the full property dispatch path. Function
    // pointer identity (`fn_addr_eq`) distinguishes the intrinsic hook from
    // a user replacement.
    let obj = &rt.heap[id.0];
    if matches!(obj.kind, ObjectKind::Regex { .. })
        && obj.proto() == Some(rt.regexp_proto)
        && !obj.props.contains_key("@@match")
        && let Some(slot) = rt.heap[rt.regexp_proto.0].props.get("@@match")
        && !slot.accessor
        && let JsVal::Object(hook) = &slot.value
        && matches!(
            &rt.heap[hook.0].kind,
            ObjectKind::Function(JsFunction::Native { func, .. })
                if std::ptr::fn_addr_eq(*func, symbol_match as NativeFn)
        )
    {
        return Ok(true);
    }
    let custom = rt.get_prop(v, "@@match")?;
    if matches!(custom, JsVal::Undefined) {
        Ok(matches!(rt.heap[id.0].kind, ObjectKind::Regex { .. }))
    } else {
        Ok(custom.to_bool())
    }
}
pub(super) fn wrap_with_proto(
    rt: &mut JsRuntime,
    rx: std::sync::Arc<Pattern>,
    proto: ObjId,
) -> JsVal {
    let id = rt.alloc_obj(Some(proto), ObjectKind::Regex { rx });
    let mut slot = PropSlot::data(JsVal::Number(0.));
    slot.configurable = false;
    slot.enumerable = false;
    rt.heap[id.0].put("lastIndex", slot);
    JsVal::Object(id)
}
pub(super) fn wrap(rt: &mut JsRuntime, rx: std::sync::Arc<Pattern>) -> JsVal {
    wrap_with_proto(rt, rx, rt.regexp_proto)
}
fn compile(rt: &mut JsRuntime, source: &JsVal, flags: &JsVal) -> Result<std::sync::Arc<Pattern>, JsVal> {
    let s = if matches!(source, JsVal::Undefined) {
        String::new()
    } else {
        text(rt, source)?.to_string()
    };
    let f = if matches!(flags, JsVal::Undefined) {
        String::new()
    } else {
        text(rt, flags)?.to_string()
    };
    Pattern::new(s, f).map_err(|e| rt.throw_str(e))
}
pub(super) fn construct_with_target(rt: &mut JsRuntime, args: &[JsVal], target: ObjId) -> Value {
    // ES262 22.2.3.1: read internal [[OriginalSource]]/[[OriginalFlags]] (or
    // source/flags properties) before RegExpAlloc(newTarget) accesses
    // newTarget.prototype, then run RegExpInitialize.
    let (pattern, flags) = (arg(args, 0), arg(args, 1));
    let re = is_regex(rt, pattern)?;
    enum Spec {
        Cloned(std::sync::Arc<Pattern>),
        Compile(JsVal, JsVal),
    }
    let spec = if let JsVal::Object(id) = pattern
        && let ObjectKind::Regex { rx } = &rt.heap[id.0].kind
    {
        if matches!(flags, JsVal::Undefined) {
            Spec::Cloned(std::sync::Arc::clone(rx))
        } else {
            Spec::Compile(JsVal::str(&rx.source), flags.clone())
        }
    } else if re {
        let src = rt.get_prop(pattern, "source")?;
        let f = if matches!(flags, JsVal::Undefined) {
            rt.get_prop(pattern, "flags")?
        } else {
            flags.clone()
        };
        Spec::Compile(src, f)
    } else {
        Spec::Compile(pattern.clone(), flags.clone())
    };
    let proto = rt.prototype_from_target(target, rt.regexp_proto)?;
    let rx = match spec {
        Spec::Cloned(rx) => rx,
        Spec::Compile(src, f) => compile(rt, &src, &f)?,
    };
    Ok(wrap_with_proto(rt, rx, proto))
}
pub(super) fn construct(rt: &mut JsRuntime, args: &[JsVal], as_fn: bool) -> Value {
    let (pattern, flags) = (arg(args, 0), arg(args, 1));
    let re = is_regex(rt, pattern)?;
    if as_fn
        && re
        && matches!(flags, JsVal::Undefined)
        && rt
            .get_prop(pattern, "constructor")?
            .strict_eq(&JsVal::Object(rt.regexp_ctor))
    {
        return Ok(pattern.clone());
    }
    let rx = if let JsVal::Object(id) = pattern
        && let ObjectKind::Regex { rx } = &rt.heap[id.0].kind
    {
        let rx = std::sync::Arc::clone(rx);
        if matches!(flags, JsVal::Undefined) {
            rx
        } else {
            compile(rt, &JsVal::str(&rx.source), flags)?
        }
    } else if re {
        let src = rt.get_prop(pattern, "source")?;
        let f = if matches!(flags, JsVal::Undefined) {
            rt.get_prop(pattern, "flags")?
        } else {
            flags.clone()
        };
        compile(rt, &src, &f)?
    } else {
        compile(rt, pattern, flags)?
    };
    Ok(wrap(rt, rx))
}

fn source(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    let obj = object(rt, &this)?;
    if obj == rt.regexp_proto {
        return Ok(JsVal::str("(?:)"));
    }
    let ObjectKind::Regex { rx } = &rt.heap[obj.0].kind else {
        return Err(rt.throw_str("TypeError: incompatible RegExp receiver"));
    };
    if rx.source.is_empty() {
        return Ok(JsVal::str("(?:)"));
    }
    let mut escaped = false;
    let mut class = false;
    let mut out = String::with_capacity(rx.source.len());
    for c in rx.source.chars() {
        match c {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                if !escaped {
                    out.push('\\')
                }
                out.push_str(match c {
                    '\n' => "n",
                    '\r' => "r",
                    '\u{2028}' => "u2028",
                    _ => "u2029",
                });
            }
            _ => {
                if !escaped {
                    if c == '/' && !class {
                        out.push('\\')
                    }
                    if c == '[' {
                        class = true
                    }
                    if c == ']' {
                        class = false
                    }
                }
                out.push(c)
            }
        }
        escaped = !escaped && c == '\\';
    }
    Ok(JsVal::Str(out.into()))
}
fn flag(rt: &mut JsRuntime, this: JsVal, c: char) -> Value {
    let obj = object(rt, &this)?;
    if obj == rt.regexp_proto {
        return Ok(JsVal::Undefined);
    }
    if let ObjectKind::Regex { rx } = &rt.heap[obj.0].kind {
        return Ok(JsVal::Bool(rx.flags.contains(c)));
    }
    Err(rt.throw_str("TypeError: incompatible RegExp receiver"))
}
fn get_has_indices(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'd')
}
fn get_global(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'g')
}
fn get_ignore_case(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'i')
}
fn get_multiline(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'm')
}
fn get_dot_all(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 's')
}
fn get_unicode(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'u')
}
fn get_unicode_sets(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'v')
}
fn get_sticky(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    flag(rt, this, 'y')
}
fn flag_getter(name: &str) -> Option<NativeFn> {
    Some(match name {
        "hasIndices" => get_has_indices as NativeFn,
        "global" => get_global,
        "ignoreCase" => get_ignore_case,
        "multiline" => get_multiline,
        "dotAll" => get_dot_all,
        "unicode" => get_unicode,
        "unicodeSets" => get_unicode_sets,
        "sticky" => get_sticky,
        _ => return None,
    })
}
/// Canonical flags string when `this` is an unmodified RegExp: the `flags`
/// accessor and all eight individual flag accessors on the intrinsic
/// `RegExp.prototype` are still the built-ins and no own property shadows
/// them. Any other case returns None so callers take the observable Get path.
fn builtin_flags(rt: &JsRuntime, this: &JsVal) -> Option<JsString> {
    let JsVal::Object(id) = this else {
        return None;
    };
    let obj = &rt.heap[id.0];
    let ObjectKind::Regex { rx } = &obj.kind else {
        return None;
    };
    if obj.proto() != Some(rt.regexp_proto) {
        return None;
    }
    // Own properties shadow the prototype getters (normally only lastIndex).
    for (key, _) in &obj.props {
        if &**key == "flags" || FLAGS.iter().any(|&(name, _)| name == &**key) {
            return None;
        }
    }
    let proto = &rt.heap[rt.regexp_proto.0];
    let mut seen = 0u16;
    for (key, slot) in &proto.props {
        let (expected, bit): (NativeFn, u16) = match &**key {
            "flags" => (flags as NativeFn, 1u16),
            name => {
                let Some(i) = FLAGS.iter().position(|&(n, _)| n == name) else {
                    continue;
                };
                let Some(expected) = flag_getter(name) else {
                    continue;
                };
                (expected, 2u16 << i)
            }
        };
        // Native entry point identity (`fn_addr_eq`) catches replaced
        // prototype accessors while allowing accessor pairs to be shared.
        let is_builtin = slot.accessor
            && slot.getter().is_some_and(|getter| {
                matches!(
                    &rt.heap[getter.0].kind,
                    ObjectKind::Function(JsFunction::Native { func, .. })
                        if std::ptr::fn_addr_eq(*func, expected)
                )
            });
        if !is_builtin {
            return None;
        }
        seen |= bit;
    }
    if seen != 0x1FF {
        return None;
    }
    Some(JsString::from(rx.flags.as_str()))
}
fn flags_of(rt: &mut JsRuntime, this: &JsVal) -> Result<JsString, JsVal> {
    if let Some(flags) = builtin_flags(rt, this) {
        return Ok(flags);
    }
    string_property(rt, this, "flags")
}
fn flags(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    object(rt, &this)?;
    if let Some(result) = builtin_flags(rt, &this) {
        return Ok(JsVal::Str(result));
    }
    let mut result = String::with_capacity(8);
    for (name, c) in FLAGS {
        if rt.get_prop(&this, name)?.to_bool() {
            result.push(c)
        }
    }
    Ok(JsVal::str(result))
}

fn escape(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    use std::fmt::Write;
    let JsVal::Str(input) = arg(args, 0) else {
        return Err(rt.throw_str("TypeError: RegExp.escape expects a string"));
    };
    let mut out = String::with_capacity(input.len());
    for (i, item) in char::decode_utf16(input.units()).enumerate() {
        let ch = match item {
            Ok(c) => c,
            Err(e) => {
                let _ = write!(out, "\\u{:04x}", e.unpaired_surrogate());
                continue;
            }
        };
        if r"^$\.*+?()[]{}|/".contains(ch) {
            out.push('\\');
            out.push(ch)
        } else if let Some(code) = match ch {
            '\t' => Some('t'),
            '\n' => Some('n'),
            '\r' => Some('r'),
            '\u{b}' => Some('v'),
            '\u{c}' => Some('f'),
            _ => None,
        } {
            out.push('\\');
            out.push(code)
        } else if i == 0 && ch.is_ascii_alphanumeric()
            || ",-=<>#&!%:;@~'\"`".contains(ch)
            || crate::regexp::is_js_whitespace(ch)
        {
            if (ch as u32) <= 255 {
                let _ = write!(out, "\\x{:02x}", ch as u32);
            } else {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
        } else {
            out.push(ch)
        }
        if out.len() > MAX_BYTES {
            return Err(rt.throw_str("RangeError: Invalid string length"));
        }
    }
    Ok(JsVal::Str(out.into()))
}

fn named(rt: &mut JsRuntime, rx: &Pattern, values: &[JsVal]) -> JsVal {
    if rx.code.names.is_empty() {
        return JsVal::Undefined;
    }
    let groups = rt.alloc_obj(None, ObjectKind::Ordinary);
    for (name, index) in &rx.code.names {
        let val = values[*index].clone();
        if !matches!(val, JsVal::Undefined) || !rt.heap[groups.0].props.contains_key(name) {
            rt.set_prop_raw(groups, name, val);
        }
    }
    JsVal::Object(groups)
}
fn match_array(
    rt: &mut JsRuntime,
    rx: &Pattern,
    input: &JsString,
    m: RegexMatch<JsString>,
) -> JsVal {
    let mut items: Vec<JsVal> = m
        .captures
        .into_iter()
        .map(|c| c.map_or(JsVal::Undefined, |s| JsVal::Str(s)))
        .collect();
    let groups = named(rt, rx, &items);
    let result = rt.alloc_array(std::mem::take(&mut items));
    rt.set_prop_raw(result, "index", JsVal::Number(m.start as f64));
    rt.set_prop_raw(result, "input", JsVal::Str(input.clone()));
    rt.set_prop_raw(result, "groups", groups);
    if rx.code.indices {
        let pairs: Vec<_> = m
            .indices
            .into_iter()
            .map(|pair| {
                pair.map_or(JsVal::Undefined, |(a, b)| {
                    JsVal::Object(
                        rt.alloc_array(vec![JsVal::Number(a as f64), JsVal::Number(b as f64)]),
                    )
                })
            })
            .collect();
        let named_indices = named(rt, rx, &pairs);
        let indices = rt.alloc_array(pairs);
        rt.set_prop_raw(indices, "groups", named_indices);
        rt.set_prop_raw(result, "indices", JsVal::Object(indices));
    }
    JsVal::Object(result)
}
fn builtin(rt: &mut JsRuntime, obj: ObjId, input: &JsString, only_test: bool) -> Value {
    if !matches!(rt.heap[obj.0].kind, ObjectKind::Regex { .. }) {
        return Err(rt.throw_str("TypeError: not a regular expression"));
    }
    let this = JsVal::Object(obj);
    // ES262 22.2.7.2: ToLength(Get(R, "lastIndex")) can invoke user code that
    // recompiles R via RegExp.prototype.compile(); read [[RegExpMatcher]] and
    // [[OriginalFlags]] only after step 2 completes.
    let idx = read_index(rt, &this)?;
    let ObjectKind::Regex { rx } = &rt.heap[obj.0].kind else {
        return Err(rt.throw_str("TypeError: not a regular expression"));
    };
    let rx = Arc::clone(rx);
    let update = rx.flags.contains(['g', 'y']);
    let start = if update { idx } else { 0 };
    let found = if only_test {
        rx.code.test_match(input, start)
    } else {
        rx.code.matches(input, start, false, false).into_iter().next()
    };
    if update {
        write_index(
            rt,
            &this,
            JsVal::Number(found.as_ref().map_or(0, |m| m.end) as f64),
        )?
    }
    if let Some(m) = &found {
        legacy_update(rt, input, m);
    }
    if only_test {
        return Ok(JsVal::Bool(found.is_some()));
    }
    Ok(found.map_or(JsVal::Null, |m| match_array(rt, &rx, input, m)))
}

fn uses_builtin_exec(rt: &JsRuntime, this: &JsVal) -> bool {
    let JsVal::Object(id) = *this else {
        return false;
    };
    let obj = &rt.heap[id.0];
    if !matches!(obj.kind, ObjectKind::Regex { .. })
        || obj.proto() != Some(rt.regexp_proto)
        || obj.props.contains_key("exec")
    {
        return false;
    }
    rt.heap[rt.regexp_proto.0]
        .props
        .get("exec")
        .is_some_and(|slot| !slot.accessor && slot.value.strict_eq(&JsVal::Object(rt.regexp_exec)))
}
fn exec(rt: &mut JsRuntime, this: &JsVal, input: &JsString, only_test: bool) -> Value {
    let obj = object(rt, this)?;
    if !uses_builtin_exec(rt, this)
        && let JsVal::Object(method) = rt.get_prop(this, "exec")?
        && method != rt.regexp_exec
        && rt.is_callable(method)
    {
        let out = rt.call_function(method, this.clone(), &[JsVal::Str(input.clone())])?;
        if !matches!(out, JsVal::Object(_) | JsVal::Null) {
            return Err(rt.throw_str("TypeError: invalid RegExp.exec result"));
        }
        if only_test {
            return Ok(JsVal::Bool(!matches!(out, JsVal::Null)));
        }
        return Ok(out);
    }
    builtin(rt, obj, input, only_test)
}

fn quick(rt: &JsRuntime, this: &JsVal) -> Option<std::sync::Arc<Pattern>> {
    if !uses_builtin_exec(rt, this) {
        return None;
    }
    let JsVal::Object(id) = *this else {
        return None;
    };
    let ObjectKind::Regex { rx } = &rt.heap[id.0].kind else {
        return None;
    };
    Some(std::sync::Arc::clone(rx))
}
fn advance_empty(
    rt: &mut JsRuntime,
    this: &JsVal,
    input: &JsString,
    unicode: bool,
) -> Result<(), JsVal> {
    let at = read_index(rt, this)?;
    let end = advance(rt, input, at, unicode);
    write_index(rt, this, JsVal::Number(end as f64))
}
fn count(rt: &mut JsRuntime, n: usize) -> Result<(), JsVal> {
    if rt.step_budget == 0 || n >= MAX_RESULTS {
        return Err(rt.throw_str("RangeError: regular expression iteration limit"));
    }
    rt.step_budget -= 1;
    Ok(())
}
fn symbol_match(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    object(rt, &this)?;
    let input = text(rt, arg(args, 0))?;
    let flags = flags_of(rt, &this)?;
    if !flags.contains('g') {
        return exec(rt, &this, &input, false);
    }
    let unicode = flags.contains(['u', 'v']);
    write_index(rt, &this, JsVal::Number(0.))?;
    let mut out = Vec::new();
    if let Some(rx) = quick(rt, &this)
        && rx.flags == flags.as_ref()
    {
        let found = rx.code.matches(&input, 0, true, false);
        if let Some(last) = found.last() {
            legacy_update(rt, &input, last);
        }
        for m in found {
            let val = m
                .captures
                .into_iter()
                .next()
                .flatten()
                .unwrap_or_else(|| JsString::from(""));
            out.push(JsVal::Str(val))
        }
    } else {
        loop {
            count(rt, out.len())?;
            let m = exec(rt, &this, &input, false)?;
            if matches!(m, JsVal::Null) {
                break;
            }
            let full = string_property(rt, &m, "0")?;
            if full.is_empty() {
                advance_empty(rt, &this, &input, unicode)?
            }
            out.push(JsVal::Str(full))
        }
    }
    if out.is_empty() {
        Ok(JsVal::Null)
    } else {
        Ok(JsVal::Object(rt.alloc_array(out)))
    }
}
fn symbol_search(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    object(rt, &this)?;
    let input = text(rt, arg(args, 0))?;
    let before = rt.get_prop(&this, "lastIndex")?;
    if !objects::same_value(&before, &JsVal::Number(0.)) {
        write_index(rt, &this, JsVal::Number(0.))?
    }
    let result = exec(rt, &this, &input, false)?;
    let after = rt.get_prop(&this, "lastIndex")?;
    if !objects::same_value(&before, &after) {
        write_index(rt, &this, before)?
    }
    if matches!(result, JsVal::Null) {
        Ok(JsVal::Number(-1.))
    } else {
        rt.get_prop(&result, "index")
    }
}
fn species(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    let ctor = rt.get_prop(this, "constructor")?;
    if matches!(ctor, JsVal::Undefined) {
        return Ok(rt.regexp_ctor);
    }
    object(rt, &ctor)?;
    match rt.get_prop(&ctor, "@@species")? {
        JsVal::Undefined | JsVal::Null => Ok(rt.regexp_ctor),
        JsVal::Object(s) if rt.is_constructor(s) => Ok(s),
        _ => Err(rt.throw_str("TypeError: invalid RegExp species")),
    }
}
fn symbol_match_all(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    object(rt, &this)?;
    let input = text(rt, arg(args, 0))?;
    let ctor = species(rt, &this)?;
    let f = flags_of(rt, &this)?;
    let global = f.contains('g');
    let unicode = f.contains(['u', 'v']);
    let matcher = rt.construct_with_target(ctor, &[this.clone(), JsVal::Str(f)], ctor)?;
    let index = read_index(rt, &this)?;
    write_index(rt, &matcher, JsVal::Number(index as f64))?;
    let id = object(rt, &matcher)?;
    let iter = rt.alloc_obj(
        Some(rt.regexp_iterator),
        ObjectKind::RegExpIterator(Box::new(RegExpIteratorData {
            matcher: Some(id),
            input,
            global,
            unicode,
        })),
    );
    Ok(JsVal::Object(iter))
}
fn next(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Value {
    let id = object(rt, &this)?;
    let ObjectKind::RegExpIterator(data) = &rt.heap[id.0].kind else {
        return Err(rt.throw_str("TypeError: incompatible RegExp String Iterator"));
    };
    let RegExpIteratorData {
        matcher,
        input,
        global,
        unicode,
    } = (**data).clone();
    let mut value = JsVal::Undefined;
    let mut done = true;
    if let Some(matcher) = matcher {
        let rx = JsVal::Object(matcher);
        let m = exec(rt, &rx, &input, false)?;
        done = matches!(m, JsVal::Null);
        if !global || done {
            if let ObjectKind::RegExpIterator(data) = &mut rt.heap[id.0].kind {
                data.matcher = None;
                data.input = JsString::from("");
            }
        } else if string_property(rt, &m, "0")?.is_empty() {
            advance_empty(rt, &rx, &input, unicode)?
        }
        if !done {
            value = m;
        }
    }
    let result = rt.alloc_plain_obj();
    rt.set_prop_raw(result, "value", value);
    rt.set_prop_raw(result, "done", JsVal::Bool(done));
    Ok(JsVal::Object(result))
}

// The species-created splitter is sticky. A plain, unmodified intrinsic
// splitter can search for its next match directly instead of retrying
// every offset from JavaScript.
fn symbol_split(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    object(rt, &this)?;
    let s = text(rt, arg(args, 0))?;
    let ctor = species(rt, &this)?;
    let mut f = flags_of(rt, &this)?;
    let unicode = f.contains(['u', 'v']);
    if !f.contains('y') {
        f.append("y")
    }
    let split = rt.construct_with_target(ctor, &[this, JsVal::Str(f)], ctor)?;
    let cap = if matches!(arg(args, 1), JsVal::Undefined) {
        u32::MAX as usize
    } else {
        JsVal::Number(number(rt, arg(args, 1))?).to_u32() as usize
    }
    .min(MAX_RESULTS);
    let mut out = Vec::new();
    if cap == 0 {
        return Ok(JsVal::Object(rt.alloc_array(out)));
    }
    if s.is_empty() {
        if matches!(exec(rt, &split, &s, false)?, JsVal::Null) {
            out.push(JsVal::str(""))
        }
        return Ok(JsVal::Object(rt.alloc_array(out)));
    }
    let mut last = 0;
    if let Some(rx) = quick(rt, &split) {
        let found = rx.code.matches(&s, 0, true, true);
        if let Some(last_match) = found.last() {
            legacy_update(rt, &s, last_match);
        }
        for m in found {
            if m.end == last || m.start == s.utf16_len() {
                continue;
            }
            out.push(JsVal::Str(rt.string_index.substring(&s, last, m.start)));
            last = m.end;
            for group in m.captures.into_iter().skip(1).take(cap - out.len()) {
                out.push(group.map_or(JsVal::Undefined, |g| JsVal::Str(g)));
            }
            if out.len() >= cap {
                break;
            }
        }
    } else {
        let mut at = 0;
        let n = s.utf16_len();
        let mut previous = 0;
        while at < n {
            count(rt, out.len())?;
            write_index(rt, &split, JsVal::Number(at as f64))?;
            let result = exec(rt, &split, &s, false)?;
            if matches!(result, JsVal::Null) {
                at = advance(rt, &s, at, unicode);
                continue;
            }
            let end = read_index(rt, &split)?.min(n);
            if end == previous {
                at = advance(rt, &s, at, unicode);
                continue;
            }
            out.push(JsVal::Str(rt.string_index.substring(
                &s,
                last,
                at.max(last),
            )));
            if out.len() >= cap {
                break;
            }
            previous = end;
            last = end;
            at = end;
            let raw = rt.get_prop(&result, "length")?;
            let n = limit(rt, &raw)?;
            for k in 1..n {
                out.push(rt.get_prop(&result, &k.to_string())?);
                if out.len() >= cap {
                    break;
                }
            }
            if out.len() >= cap {
                break;
            }
        }
    }
    if out.len() < cap {
        out.push(JsVal::Str(rt.string_index.substring(
            &s,
            last,
            s.utf16_len(),
        )))
    }
    Ok(JsVal::Object(rt.alloc_array(out)))
}

// Accumulate valid UTF-8 cheaply. If a replacement or range ends
// between halves of a surrogate pair, keep the raw units up to it.
// Following pieces can complete the pair again.
#[derive(Default)]
struct Output {
    bytes: String,
    units: Vec<u16>,
}
impl Output {
    fn push(&mut self, rt: &mut JsRuntime, value: &JsString) -> Result<(), JsVal> {
        if let Some(units) = value.raw_units() {
            if self.units.len() + self.bytes.len() + units.len() > MAX_BYTES {
                return Err(rt.throw_str("RangeError: Invalid string length"));
            }
            self.units.extend(self.bytes.encode_utf16());
            self.bytes.clear();
            self.units.extend_from_slice(units);
            Ok(())
        } else {
            checked_push(rt, self, value)
        }
    }
    fn range(
        &mut self,
        rt: &mut JsRuntime,
        s: &JsString,
        start: usize,
        end: usize,
    ) -> Result<(), JsVal> {
        if start >= end {
            return Ok(());
        }
        if s.utf16_len() == s.len() {
            return checked_push(rt, self, &s[start..end]);
        }
        let piece = rt.string_index.substring(s, start, end);
        self.push(rt, &piece)
    }
    fn finish(self) -> Value {
        Ok(JsVal::Str(JsString::finish_literal(self.units, self.bytes)))
    }
}
fn checked_push(rt: &mut JsRuntime, out: &mut Output, part: &str) -> Result<(), JsVal> {
    if out.units.len() + out.bytes.len() + part.len() > MAX_BYTES {
        return Err(rt.throw_str("RangeError: Invalid string length"));
    }
    out.bytes.push_str(part);
    Ok(())
}
enum Replacer {
    Function(ObjId),
    Literal(JsString),
}
impl Replacer {
    fn from(rt: &mut JsRuntime, replacer: &JsVal) -> Result<Self, JsVal> {
        if let JsVal::Object(id) = replacer
            && rt.is_callable(*id)
        {
            Ok(Self::Function(*id))
        } else {
            Ok(Self::Literal(text(rt, replacer)?))
        }
    }
}
struct Substitution<'a> {
    source: &'a JsString,
    start: usize,
    end: usize,
    captures: Vec<JsVal>,
    named: JsVal,
}
impl Substitution<'_> {
    fn apply(
        mut self,
        rt: &mut JsRuntime,
        replacer: &Replacer,
        out: &mut Output,
    ) -> Result<(), JsVal> {
        let rep = match replacer {
            Replacer::Function(id) => {
                self.captures.push(JsVal::Number(self.start as f64));
                self.captures.push(JsVal::Str(self.source.clone()));
                if !matches!(self.named, JsVal::Undefined) {
                    self.captures.push(self.named)
                }
                let answer = rt.call_function(*id, JsVal::Undefined, &self.captures)?;
                let part = text(rt, &answer)?;
                return out.push(rt, &part);
            }
            Replacer::Literal(rep) if !rep.contains('$') && !matches!(self.named, JsVal::Null) => {
                return out.push(rt, rep);
            }
            Replacer::Literal(rep) => rep.as_ref(),
        };
        if matches!(self.named, JsVal::Null) {
            return Err(rt.throw_str("TypeError: missing capture groups object"));
        }
        let mut tail = rep;
        while let Some(pos) = tail.find('$') {
            checked_push(rt, out, &tail[..pos])?;
            tail = &tail[pos + 1..];
            let Some(&c) = tail.as_bytes().first() else {
                checked_push(rt, out, "$")?;
                break;
            };
            let mut n = 1;
            match c {
                b'$' => checked_push(rt, out, "$")?,
                b'&' => {
                    if let JsVal::Str(full) = &self.captures[0] {
                        out.push(rt, full)?
                    }
                }
                96 => out.range(rt, self.source, 0, self.start)?,
                b'\'' => out.range(rt, self.source, self.end, self.source.utf16_len())?,
                b'0'..=b'9' => {
                    let mut id = (c - b'0') as usize;
                    if let Some(&b @ b'0'..=b'9') = tail.as_bytes().get(1) {
                        let candidate = 10 * id + (b - b'0') as usize;
                        if candidate > 0 && candidate < self.captures.len() {
                            id = candidate;
                            n = 2;
                        }
                    }
                    if id == 0 || id >= self.captures.len() {
                        checked_push(rt, out, "$")?;
                        n = 0;
                    } else if let JsVal::Str(s) = &self.captures[id] {
                        out.push(rt, s)?
                    }
                }
                b'<' if !matches!(self.named, JsVal::Undefined)
                    && let Some(end) = tail.find('>') =>
                {
                    let value = rt.get_prop(&self.named, &tail[1..end])?;
                    if !matches!(value, JsVal::Undefined) {
                        let part = text(rt, &value)?;
                        out.push(rt, &part)?;
                    }
                    n = end + 1;
                }
                _ => {
                    checked_push(rt, out, "$")?;
                    n = 0;
                }
            }
            tail = &tail[n..];
        }
        checked_push(rt, out, tail)
    }
}
fn symbol_replace(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    object(rt, &this)?;
    let s = text(rt, arg(args, 0))?;
    let r = Replacer::from(rt, arg(args, 1))?;
    let flags = flags_of(rt, &this)?;
    let global = flags.contains('g');
    let unicode = flags.contains(['u', 'v']);
    if global {
        write_index(rt, &this, JsVal::Number(0.))?
    }
    let mut out = Output::default();
    let mut cursor = 0;
    if global
        && let Some(rx) = quick(rt, &this)
        && rx.flags == flags.as_ref()
    {
        let found = rx.code.matches(&s, 0, true, false);
        if let Some(last) = found.last() {
            legacy_update(rt, &s, last);
        }
        for m in found {
            out.range(rt, &s, cursor, m.start)?;
            let captures: Vec<_> = m
                .captures
                .into_iter()
                .map(|g| g.map_or(JsVal::Undefined, |g| JsVal::Str(g)))
                .collect();
            let groups = named(rt, &rx, &captures);
            let sub = Substitution {
                source: &s,
                start: m.start,
                end: m.end,
                captures,
                named: groups,
            };
            sub.apply(rt, &r, &mut out)?;
            cursor = m.end;
        }
    } else {
        // Collect every result before invoking any replacement callback.
        let mut results = Vec::new();
        loop {
            count(rt, results.len())?;
            let result = exec(rt, &this, &s, false)?;
            if matches!(result, JsVal::Null) {
                break;
            }
            if global && string_property(rt, &result, "0")?.is_empty() {
                advance_empty(rt, &this, &s, unicode)?
            }
            results.push(result);
            if !global {
                break;
            }
        }
        for m in results {
            let raw = rt.get_prop(&m, "length")?;
            let n = limit(rt, &raw)?;
            if n > MAX_RESULTS {
                return Err(rt.throw_str("RangeError: Too many captures"));
            }
            let full = string_property(rt, &m, "0")?;
            let position = rt.get_prop(&m, "index")?;
            let start = limit(rt, &position)?.min(s.utf16_len());
            let end = (start + full.utf16_len()).min(s.utf16_len());
            let mut captures = vec![JsVal::Str(full)];
            for k in 1..n {
                let v = rt.get_prop(&m, &k.to_string())?;
                captures.push(if matches!(v, JsVal::Undefined) {
                    v
                } else {
                    JsVal::Str(text(rt, &v)?)
                });
            }
            let groups = rt.get_prop(&m, "groups")?;
            let sub = Substitution {
                source: &s,
                start,
                end,
                captures,
                named: groups,
            };
            if start >= cursor {
                out.range(rt, &s, cursor, start)?;
                sub.apply(rt, &r, &mut out)?;
                cursor = end;
            } else {
                sub.apply(rt, &r, &mut Output::default())?
            }
        }
    }
    if cursor == 0 && out.bytes.is_empty() && out.units.is_empty() {
        return Ok(JsVal::Str(s));
    }
    out.range(rt, &s, cursor, s.utf16_len())?;
    out.finish()
}
fn literal_replace(rt: &mut JsRuntime, s: JsString, args: &[JsVal], all: bool) -> Value {
    let pat = text(rt, arg(args, 0))?;
    let r = Replacer::from(rt, arg(args, 1))?;
    let mut out = Output::default();
    let mut cursor = 0;
    let mut n = 0;
    let mut apply = |rt: &mut JsRuntime, at: usize| -> Result<(), JsVal> {
        count(rt, n)?;
        n += 1;
        let end = at + pat.utf16_len();
        out.range(rt, &s, cursor, at)?;
        Substitution {
            source: &s,
            start: at,
            end,
            captures: vec![JsVal::Str(pat.clone())],
            named: JsVal::Undefined,
        }
        .apply(rt, &r, &mut out)?;
        cursor = end;
        Ok(())
    };
    if pat.is_empty() {
        let len = if all { s.utf16_len() } else { 0 };
        for at in 0..=len {
            apply(rt, at)?
        }
    } else if pat.raw_units().is_some() || s.raw_units().is_some() {
        let mut error = Ok(());
        strings::unit_matches(&s, &pat, 0, false, |at| {
            error = apply(rt, at);
            all && error.is_ok()
        });
        error?;
    } else {
        let mut last = 0;
        let mut units = 0;
        for (byte, _) in s.match_indices(pat.as_ref()) {
            units += strings::len(&s[last..byte]);
            apply(rt, units)?;
            if !all {
                break;
            }
            last = byte;
        }
    }
    if n == 0 {
        return Ok(JsVal::Str(s));
    }
    out.range(rt, &s, cursor, s.utf16_len())?;
    out.finish()
}
fn literal_split(rt: &mut JsRuntime, s: &JsString, args: &[JsVal]) -> Value {
    let cap = if matches!(arg(args, 1), JsVal::Undefined) {
        u32::MAX as usize
    } else {
        JsVal::Number(number(rt, arg(args, 1))?).to_u32() as usize
    }
    .min(MAX_RESULTS);
    let sep = text(rt, arg(args, 0))?;
    let parts = if cap == 0 {
        vec![]
    } else if matches!(arg(args, 0), JsVal::Undefined) {
        vec![JsVal::Str(s.clone())]
    } else if sep.is_empty() {
        s.units()
            .take(cap)
            .map(|u| JsVal::Str(JsString::unit(u)))
            .collect()
    } else if sep.raw_units().is_some() || s.raw_units().is_some() {
        let mut parts = Vec::new();
        let mut last = 0;
        strings::unit_matches(s, &sep, 0, false, |at| {
            parts.push(JsVal::Str(rt.string_index.substring(s, last, at)));
            last = at + sep.utf16_len();
            parts.len() < cap
        });
        if parts.len() < cap {
            parts.push(JsVal::Str(rt.string_index.substring(
                s,
                last,
                s.utf16_len(),
            )))
        }
        parts
    } else {
        s.split(sep.as_ref()).take(cap).map(JsVal::str).collect()
    };
    Ok(JsVal::Object(rt.alloc_array(parts)))
}
fn dispatch(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], key: &str, all: bool) -> Value {
    if this.is_nullish() {
        return Err(rt.throw_str("TypeError: invalid string receiver"));
    }
    let pattern = arg(args, 0);
    if matches!(pattern, JsVal::Object(_)) {
        if all && is_regex(rt, pattern)? {
            let flags = match builtin_flags(rt, pattern) {
                Some(flags) => JsVal::Str(flags),
                None => rt.get_prop(pattern, "flags")?,
            };
            if flags.is_nullish() || !text(rt, &flags)?.contains('g') {
                return Err(rt.throw_str("TypeError: expected a global regular expression"));
            }
        }
        let method = rt.get_prop(pattern, key)?;
        if !method.is_nullish() {
            if let JsVal::Object(id) = method
                && rt.is_callable(id)
            {
                if matches!(key, "@@split" | "@@replace") {
                    return rt.call_function(id, pattern.clone(), &[this, arg(args, 1).clone()]);
                }
                return rt.call_function(id, pattern.clone(), &[this]);
            }
            return Err(rt.throw_str("TypeError: string hook is not callable"));
        }
    }
    let s = text(rt, &this)?;
    match key {
        "@@replace" => literal_replace(rt, s, args, all),
        "@@split" => literal_split(rt, &s, args),
        _ => {
            let f = if all {
                JsVal::str("g")
            } else {
                JsVal::Undefined
            };
            let rx = compile(rt, pattern, &f)?;
            let wrapper = wrap(rt, rx);
            let JsVal::Object(method) = rt.get_prop(&wrapper, key)? else {
                return Err(rt.throw_str("TypeError: missing RegExp method"));
            };
            rt.call_function(method, wrapper, &[JsVal::Str(s)])
        }
    }
}

pub(super) fn install(rt: &mut JsRuntime) {
    let ctor = rt.alloc_native_fn("RegExp", |rt, _, args| construct(rt, args, true));
    let p = rt.alloc_plain_obj();
    rt.regexp_proto = p;
    rt.regexp_ctor = ctor;
    rt.set_hidden(p, "constructor", JsVal::Object(ctor));
    rt.native_getter(ctor, "@@species", "get [Symbol.species]", |_, this, _| {
        Ok(this)
    });
    rt.set_native_method(ctor, "escape", escape);
    rt.native_getter(p, "hasIndices", "get hasIndices", get_has_indices);
    rt.native_getter(p, "global", "get global", get_global);
    rt.native_getter(p, "ignoreCase", "get ignoreCase", get_ignore_case);
    rt.native_getter(p, "multiline", "get multiline", get_multiline);
    rt.native_getter(p, "dotAll", "get dotAll", get_dot_all);
    rt.native_getter(p, "unicode", "get unicode", get_unicode);
    rt.native_getter(p, "unicodeSets", "get unicodeSets", get_unicode_sets);
    rt.native_getter(p, "sticky", "get sticky", get_sticky);
    rt.native_getter(p, "source", "get source", source);
    rt.native_getter(p, "flags", "get flags", flags);

    let builtin_exec = rt.alloc_native_fn("exec", |rt, this, args| {
        let id = object(rt, &this)?;
        if !matches!(rt.heap[id.0].kind, ObjectKind::Regex { .. }) {
            return Err(rt.throw_str("TypeError: not a regular expression"));
        }
        let s = text(rt, arg(args, 0))?;
        builtin(rt, id, &s, false)
    });
    rt.heap[builtin_exec.0].constructible = false;
    rt.regexp_exec = builtin_exec;
    rt.set_hidden(p, "exec", JsVal::Object(builtin_exec));
    rt.set_native_method(p, "test", |rt, this, args| {
        object(rt, &this)?;
        let s = text(rt, arg(args, 0))?;
        exec(rt, &this, &s, true)
    });
    rt.set_native_method(p, "toString", |rt, this, _| {
        object(rt, &this)?;
        let pat = string_property(rt, &this, "source")?;
        let flags = flags_of(rt, &this)?;
        Ok(JsVal::str(format!("/{pat}/{flags}")))
    });
    rt.set_native_method(p, "compile", |rt, this, args| {
        let id = object(rt, &this)?;
        if !matches!(rt.heap[id.0].kind, ObjectKind::Regex { .. })
            || rt.heap[id.0].proto() != Some(rt.regexp_proto)
        {
            return Err(rt.throw_str("TypeError: invalid compile receiver"));
        }
        let rx = if let JsVal::Object(src) = arg(args, 0)
            && let ObjectKind::Regex { rx } = &rt.heap[src.0].kind
        {
            if !matches!(arg(args, 1), JsVal::Undefined) {
                return Err(rt.throw_str("TypeError: flags with a RegExp argument"));
            }
            std::sync::Arc::clone(rx)
        } else {
            compile(rt, arg(args, 0), arg(args, 1))?
        };
        rt.heap[id.0].kind = ObjectKind::Regex { rx };
        write_index(rt, &this, JsVal::Number(0.))?;
        Ok(this)
    });
    for (key, name, f) in [
        ("@@match", "[Symbol.match]", symbol_match as NativeFn),
        ("@@matchAll", "[Symbol.matchAll]", symbol_match_all),
        ("@@search", "[Symbol.search]", symbol_search),
        ("@@split", "[Symbol.split]", symbol_split),
        ("@@replace", "[Symbol.replace]", symbol_replace),
    ] {
        let method = rt.alloc_native_fn(name, f);
        rt.heap[method.0].constructible = false;
        rt.set_hidden(p, key, JsVal::Object(method));
    }
    let iter = rt.alloc_obj(Some(rt.iterator_prototype()),ObjectKind::Ordinary);
    rt.regexp_iterator = iter;
    rt.set_native_method(iter, "next", next);
    rt.set_hidden(iter, "@@toStringTag", JsVal::str("RegExp String Iterator"));
    rt.heap[iter.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(p));
    install_legacy_accessors(rt, ctor);
    rt.set_global("RegExp", JsVal::Object(ctor));
}
pub(super) fn string_methods(rt: &mut JsRuntime, sp: ObjId) {
    rt.set_native_method(sp, "match", |rt, this, args| {
        dispatch(rt, this, args, "@@match", false)
    });
    rt.set_native_method(sp, "matchAll", |rt, this, args| {
        dispatch(rt, this, args, "@@matchAll", true)
    });
    rt.set_native_method(sp, "search", |rt, this, args| {
        dispatch(rt, this, args, "@@search", false)
    });
    rt.set_native_method(sp, "split", |rt, this, args| {
        dispatch(rt, this, args, "@@split", false)
    });
    rt.set_native_method(sp, "replace", |rt, this, args| {
        dispatch(rt, this, args, "@@replace", false)
    });
    rt.set_native_method(sp, "replaceAll", |rt, this, args| {
        dispatch(rt, this, args, "@@replace", true)
    });
}
