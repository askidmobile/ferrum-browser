//! JS string offsets use UTF-16 code units. A string iterator yields one
//! Unicode code point at a time and retains only the input and byte cursor.
use super::*;

pub(super) fn len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}
// Rust strings are UTF-8. Repeatedly seeking a UTF-16 index from the
// beginning makes even a simple JS character loop quadratic. Cache the
// code units of frequently accessed long strings by allocation identity.
// An ASCII entry needs no second copy. Keep both count and bytes bounded.
#[derive(Default)]
pub(super) struct IndexCache {
    entries: VecDeque<(JsString, Option<Box<[u16]>>)>,
    bytes: usize,
}
impl IndexCache {
    const LIMIT: usize = 8 * 1024 * 1024;
    fn cacheable(s: &str) -> bool {
        (96..=Self::LIMIT).contains(&s.len())
    }
    fn units(&mut self, s: &JsString) -> Option<&[u16]> {
        if s.raw_units().is_some() || !Self::cacheable(s) {
            return None;
        }
        if let Some(at) = self.entries.iter().position(|(key, _)| s.same_buffer(key)) {
            if at != 0 {
                let hit = self.entries.remove(at).unwrap();
                self.entries.push_front(hit);
            }
        } else {
            while self.entries.len() >= 16 || self.bytes + s.len() > Self::LIMIT {
                self.bytes -= self.entries.pop_back().unwrap().0.len();
            }
            let units = (!s.is_ascii()).then(|| s.encode_utf16().collect());
            self.bytes += s.len();
            self.entries.push_front((s.clone(), units));
        }
        self.entries[0].1.as_deref()
    }
    pub(super) fn len(&mut self, s: &JsString) -> usize {
        s.utf16_len()
    }
    pub(super) fn unit(&mut self, s: &JsString, i: usize) -> Option<u16> {
        if let Some(u) = s.raw_units() {
            return u.get(i).copied();
        }
        let len = s.len();
        if i >= len {
            return None;
        }
        // UTF-8 and UTF-16 lengths are equal only for ASCII. Long strings
        // store their UTF-16 length, so this check is O(1) and avoids both
        // the unit cache lookup and re-scanning bytes on every charCodeAt.
        if s.utf16_len() == len {
            return Some(s.as_bytes()[i] as u16);
        }
        if !Self::cacheable(s) {
            return s.encode_utf16().nth(i);
        }
        match self.units(s) {
            Some(units) => units.get(i).copied(),
            None => Some(s.as_bytes()[i] as u16),
        }
    }
    pub(super) fn substring(&mut self, s: &JsString, start: usize, end: usize) -> JsString {
        if let Some(u) = s.raw_units() {
            return JsString::from_units(&u[start..end]);
        }
        if s.utf16_len() == s.len() {
            return JsString::from(&s[start..end]);
        }
        if let Some(units) = self.units(s) {
            return JsString::from_units(&units[start..end]);
        }
        if s.is_ascii() {
            return JsString::from(&s[start..end]);
        }
        let units = s
            .encode_utf16()
            .skip(start)
            .take(end - start)
            .collect::<Vec<_>>();
        JsString::from_units(&units)
    }
}

fn integer(rt: &mut JsRuntime, v: Option<&JsVal>, fallback: i64) -> Result<i64, JsVal> {
    match v {
        None | Some(JsVal::Undefined) => Ok(fallback),
        Some(JsVal::Number(n)) => Ok(*n as i64),
        Some(x) => Ok(rt.number_checked(x)?.trunc() as i64),
    }
}
fn relative(n: i64, size: i64) -> i64 {
    if n < 0 {
        (size + n).max(0)
    } else {
        n.min(size)
    }
}
fn string(rt: &mut JsRuntime, this: JsVal) -> Result<JsString, JsVal> {
    match this {
        JsVal::Str(s) => Ok(s),
        JsVal::Null | JsVal::Undefined => {
            Err(rt.throw_str("TypeError: expected a string receiver"))
        }
        _ => as_text(rt, &this),
    }
}

fn trim(rt: &mut JsRuntime, this: JsVal, start: bool, end: bool) -> Result<JsVal, JsVal> {
    let text = string(rt, this)?;
    let left = if start {
        text.trim_start_matches(js_space)
    } else {
        &text
    };
    let trimmed = if end { left.trim_end_matches(js_space) } else { left };
    if trimmed.len() == text.len() {
        return Ok(JsVal::Str(text));
    }
    // Only whitespace was discarded. Each trimmed code point outside
    // the string is a single code unit, including FEFF. Keep the original
    // spelling of any unpaired surrogates in the retained portion.
    if let Some(raw) = text.raw_units() {
        let from = text[..text.len() - left.len()].chars().count();
        let to = raw.len() - left[trimmed.len()..].chars().count();
        return Ok(JsVal::Str(JsString::from_units(&raw[from..to])));
    }
    Ok(JsVal::str(trimmed))
}

fn change_case(rt: &mut JsRuntime, this: JsVal, upper: bool) -> Result<JsVal, JsVal> {
    let text = string(rt, this)?;
    text.transform(|s| Ok(if upper { s.to_uppercase() } else { s.to_lowercase() }))
        .map(JsVal::Str)
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))
}

fn normalize(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let text = string(rt, this)?;
    let form = match args.first() {
        None | Some(JsVal::Undefined) => JsString::from("NFC"),
        Some(form) => as_text(rt, form)?,
    };
    text.transform(|s| ferrum_net::unicode::normalize(s, &form))
        .map(JsVal::Str)
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))
}

enum Slice {
    Slice,
    Substring,
    Substr,
}
fn slice(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], method: Slice) -> Result<JsVal, JsVal> {
    let s = string(rt, this)?;
    let size = rt.string_index.len(&s) as i64;
    let a = integer(rt, args.first(), 0)?;
    let b = integer(rt, args.get(1), size)?;
    let (start, end) = match method {
        Slice::Slice => (relative(a, size), relative(b, size)),
        Slice::Substring => (a.min(b).clamp(0, size), a.max(b).clamp(0, size)),
        Slice::Substr => {
            let start = relative(a, size);
            (start, start + b.clamp(0, size).min(size - start))
        }
    };
    if end <= start {
        return Ok(JsVal::str(""));
    }
    if start == 0 && end == size {
        return Ok(JsVal::Str(s));
    }
    let result = rt.string_index.substring(&s, start as usize, end as usize);
    Ok(JsVal::Str(result))
}

// Linear-time matching for the case in which the needle or haystack
// contains unpaired surrogates. Well-formed text uses str::find.
pub(super) fn unit_matches(
    haystack: &JsString,
    needle: &JsString,
    start: usize,
    overlap: bool,
    mut on_match: impl FnMut(usize) -> bool,
) {
    let mut matched = 0;
    let pattern = needle.units().collect::<Vec<_>>();
    if pattern.is_empty() {
        for i in start..=haystack.utf16_len() {
            if !on_match(i) {
                break;
            }
        }
        return;
    }
    if pattern.len() > haystack.utf16_len().saturating_sub(start) {
        return;
    }
    let mut prefixes = vec![0u32; pattern.len()];
    for i in 1..pattern.len() {
        while matched > 0 && pattern[i] != pattern[matched] {
            matched = prefixes[matched - 1] as usize
        }
        if pattern[i] == pattern[matched] {
            matched += 1
        }
        prefixes[i] = matched as u32;
    }
    matched = 0;
    for (i, u) in haystack.units().enumerate().skip(start) {
        while matched > 0 && u != pattern[matched] {
            matched = prefixes[matched - 1] as usize
        }
        if u == pattern[matched] {
            matched += 1
        }
        if matched == pattern.len() {
            if !on_match(i + 1 - matched) {
                break;
            }
            matched = if overlap {
                prefixes[matched - 1] as usize
            } else {
                0
            };
        }
    }
}

enum Search {
    Index,
    Last,
    Includes,
    Starts,
    Ends,
}
fn search(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], mode: Search) -> Result<JsVal, JsVal> {
    let s = if !this.is_nullish() {
        as_text(rt, &this)?
    } else {
        return Err(rt.throw_str("TypeError: invalid String receiver"));
    };
    if !matches!(mode, Search::Index | Search::Last)
        && patterns::is_regex(rt, args.first().unwrap_or(&JsVal::Undefined))?
    {
        return Err(rt.throw_str("TypeError: a regular expression is not a string search argument"));
    }
    let sub = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    let size = rt.string_index.len(&s);
    let default_pos = if matches!(mode, Search::Last | Search::Ends) {
        size
    } else {
        0
    };
    let pos = match args.get(1) {
        None | Some(JsVal::Undefined) => default_pos,
        Some(v) => {
            let n = rt.number_checked(v)?;
            if matches!(mode, Search::Last) && n.is_nan() {
                size
            } else {
                (n.trunc() as usize).min(size)
            }
        }
    };
    if s.raw_units().is_some() || sub.raw_units().is_some() {
        let mut index = None;
        let start = match mode {
            Search::Last => 0,
            Search::Ends => pos.saturating_sub(sub.utf16_len()),
            _ => pos,
        };
        unit_matches(&s, &sub, start, true, |at| {
            if matches!(mode, Search::Last) && at > pos {
                return false;
            }
            index = Some(at);
            matches!(mode, Search::Last)
        });
        return Ok(match mode {
            Search::Ends => JsVal::Bool(index.is_some_and(|i| i + sub.utf16_len() == pos)),
            Search::Starts => JsVal::Bool(index == Some(pos)),
            Search::Includes => JsVal::Bool(index.is_some()),
            _ => JsVal::Number(index.map_or(-1., |x| x as f64)),
        });
    }
    let sub = sub.as_ref();
    // Convert a UTF-16 boundary to a UTF-8 byte offset. No valid UTF-8
    // string can start or finish between the halves of a surrogate pair.
    let offset = |at: usize, ceil: bool| -> (usize, bool) {
        if at == 0 {
            return (0, true);
        }
        if at >= size {
            return (s.len(), true);
        }
        if s.is_ascii() {
            return (at, true);
        }
        let mut n = 0;
        for (i, c) in s.char_indices() {
            if n == at {
                return (i, true);
            }
            n += c.len_utf16();
            if n > at {
                return (if ceil { i + c.len_utf8() } else { i }, false);
            }
        }
        (s.len(), true)
    };
    let index = match mode {
        Search::Ends => {
            let (end, exact) = offset(pos, false);
            return Ok(JsVal::Bool(
                sub.is_empty() || exact && s[..end].ends_with(&sub),
            ));
        }
        Search::Starts => {
            let (start, exact) = offset(pos, true);
            return Ok(JsVal::Bool(
                sub.is_empty() || exact && s[start..].starts_with(&sub),
            ));
        }
        Search::Last => {
            if sub.is_empty() {
                return Ok(JsVal::Number(pos as f64));
            }
            let (end, _) = offset(pos + len(&sub), false);
            s[..end].rfind(&sub)
        }
        Search::Includes | Search::Index => {
            if sub.is_empty() {
                return Ok(if matches!(mode, Search::Includes) {
                    JsVal::Bool(true)
                } else {
                    JsVal::Number(pos as f64)
                });
            }
            let (start, _) = offset(pos, true);
            let found = s[start..].find(&sub);
            if matches!(mode, Search::Includes) {
                return Ok(JsVal::Bool(found.is_some()));
            }
            found.map(|v| v + start)
        }
    };
    Ok(JsVal::Number(
        index.map(|i| len(&s[..i]) as f64).unwrap_or(-1.),
    ))
}
fn char_at(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    relative: bool,
) -> Result<JsVal, JsVal> {
    let s = string(rt, this)?;
    let mut index = integer(rt, args.first(), 0)?;
    if index < 0 && relative {
        index += rt.string_index.len(&s) as i64;
    }
    Ok(match rt.string_index.unit(&s, index as usize) {
        Some(c) => JsVal::Str(JsString::unit(c)),
        None if relative => JsVal::Undefined,
        None => JsVal::str(""),
    })
}

// Kept as a named intrinsic so the numeric loop compiler can check its
// identity before specializing a call on a primitive string.
pub(super) fn char_at_method(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    char_at(rt, this, args, false)
}

pub(super) fn char_code_at(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, JsVal> {
    let text = string(rt, this)?;
    let i = integer(rt, args.first(), 0)? as usize;
    Ok(JsVal::Number(
        rt.string_index.unit(&text, i).map(f64::from).unwrap_or(f64::NAN),
    ))
}

fn next(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let ch = if let JsVal::Object(id) = this
        && let ObjectKind::StringIterator { text, cursor } = &mut rt.heap[id.0].kind
    {
        if let Some(u) = text.raw_units() {
            if let Some(&unit) = u.get(*cursor) {
                let n = if (0xd800..=0xdbff).contains(&unit)
                    && matches!(u.get(*cursor + 1), Some(0xdc00..=0xdfff))
                {
                    2
                } else {
                    1
                };
                let part = JsString::from_units(&u[*cursor..*cursor + n]);
                *cursor += n;
                Some(part)
            } else {
                None
            }
        } else {
            text[*cursor..].chars().next().map(|c| {
                *cursor += c.len_utf8();
                JsString::from(&*c.encode_utf8(&mut [0; 4]))
            })
        }
    } else {
        return Err(rt.throw_str("TypeError: expected string iterator"));
    };
    let item = rt.alloc_plain_obj();
    rt.set_prop_raw(item, "done", JsVal::Bool(ch.is_none()));
    rt.set_prop_raw(
        item,
        "value",
        ch.map(JsVal::Str).unwrap_or(JsVal::Undefined),
    );
    Ok(JsVal::Object(item))
}
pub(crate) fn as_text(rt: &mut JsRuntime, v: &JsVal) -> Result<JsString, JsVal> {
    let v = rt.primitive(v, "string")?;
    match v {
        JsVal::Symbol(_) => {
            Err(rt.throw_str("TypeError: Cannot convert a Symbol value to a string"))
        }
        JsVal::Str(s) => Ok(s),
        _ => Ok(JsString::from(rt.val_to_string(&v))),
    }
}

fn pad(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], start: bool) -> Result<JsVal, JsVal> {
    if this.is_nullish() {
        return Err(rt.throw_str("TypeError: Invalid string receiver"));
    }
    let text = as_text(rt, &this)?;
    let target = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
    // ToLength clamps negative integers to zero. Casting the value to a
    // wrapping u32 would attempt a multi-gigabyte allocation for -1.
    let n = target.trunc().clamp(0., 9_007_199_254_740_991.) as usize;
    let count = n.saturating_sub(text.utf16_len());
    if count == 0 {
        return Ok(JsVal::Str(text));
    }
    let fill = match args.get(1) {
        None | Some(JsVal::Undefined) => JsString::from(" "),
        Some(s) => as_text(rt, s)?,
    };
    if fill.is_empty() {
        return Ok(JsVal::Str(text));
    }
    let units = fill.utf16_len();
    let full = count / units;
    let remaining = count % units;
    let base = full.saturating_mul(fill.len()).saturating_add(text.len());
    if base.saturating_add(remaining) > MAX_CONCAT {
        return Err(rt.throw_str("RangeError: Invalid string length"));
    }
    let tail = if remaining == 0 {
        JsString::from("")
    } else {
        rt.string_index.substring(&fill, 0, remaining)
    };
    if base.saturating_add(tail.len()) > MAX_CONCAT {
        return Err(rt.throw_str("RangeError: Invalid string length"));
    }
    if text.raw_units().is_some() || fill.raw_units().is_some() || tail.raw_units().is_some() {
        let mut units = Vec::with_capacity(count + text.utf16_len());
        if !start {
            units.extend(text.units());
        }
        let pattern = fill.units().collect::<Vec<_>>();
        units.extend(pattern.iter().copied().cycle().take(count));
        if start {
            units.extend(text.units())
        }
        return Ok(JsVal::Str(JsString::from_units(&units)));
    }
    let mut out = String::with_capacity(base + tail.len());
    if !start {
        out.push_str(&text);
    }
    if full > 0 {
        let offset = out.len();
        out.push_str(&fill);
        let mut done = 1;
        while done < full {
            let next = done.min(full - done);
            out.extend_from_within(offset..offset + next * fill.len());
            done += next;
        }
    }
    out.push_str(&tail);
    if start {
        out.push_str(&text);
    }
    Ok(JsVal::Str(out.into()))
}

// Annex B.2.3.2 CreateHTML: RequireObjectCoercible and ToString on the
// receiver happen before the optional attribute value is coerced. Only
// quotation marks are escaped in the attribute value.
fn create_html(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    tag: &'static str,
    attribute: Option<&'static str>,
) -> Result<JsVal, JsVal> {
    let s = string(rt, this)?;
    let mut out = JsString::from("<");
    out.append_js(&JsString::from(tag));
    if let Some(attribute) = attribute {
        let value = as_text(rt, args.first().unwrap_or(&JsVal::Undefined))?;
        let escaped = match value.raw_units() {
            Some(units) => {
                let mut escaped = Vec::with_capacity(units.len());
                for &unit in units {
                    if unit == b'"' as u16 {
                        escaped.extend("&quot;".encode_utf16());
                    } else {
                        escaped.push(unit);
                    }
                }
                JsString::from_units(&escaped)
            }
            None => JsString::from(value.replace('"', "&quot;")),
        };
        out.append_js(&JsString::from(" "));
        out.append_js(&JsString::from(attribute));
        out.append_js(&JsString::from("=\""));
        out.append_js(&escaped);
        out.append_js(&JsString::from("\""));
    }
    out.append_js(&JsString::from(">"));
    out.append_js(&s);
    out.append_js(&JsString::from("</"));
    out.append_js(&JsString::from(tag));
    out.append_js(&JsString::from(">"));
    Ok(JsVal::Str(out))
}

// Built-in methods have a per-method `length`; setting it at installation
// keeps the legacy HTML methods self-contained here.
fn legacy_method(
    rt: &mut JsRuntime,
    sp: ObjId,
    name: &'static str,
    length: u8,
    func: NativeFn,
) {
    let id = rt.alloc_native_fn(name, func);
    rt.heap[id.0].constructible = false;
    rt.heap[id.0].native_length = length;
    rt.set_hidden(sp, name, JsVal::Object(id));
}

pub(super) fn install(rt: &mut JsRuntime, sp: ObjId) {
    rt.set_native_method(sp, "toLowerCase", |rt, t, _| change_case(rt, t, false));
    rt.set_native_method(sp, "toUpperCase", |rt, t, _| change_case(rt, t, true));
    rt.set_native_method(sp, "normalize", normalize);
    rt.set_native_method(sp, "trim", |rt, t, _| trim(rt, t, true, true));
    rt.set_native_method(sp, "trimStart", |rt, t, _| trim(rt, t, true, false));
    rt.set_native_method(sp, "trimEnd", |rt, t, _| trim(rt, t, false, true));
    for (alias, name) in [("trimLeft", "trimStart"), ("trimRight", "trimEnd")] {
        let method = rt.heap[sp.0].props.get(name).unwrap().value.clone();
        rt.set_hidden(sp, alias, method);
    }
    rt.set_native_method(sp, "concat", |rt, this, args| {
        let mut result = string(rt, this)?;
        for item in args {
            let part = as_text(rt, item)?;
            if result.len().saturating_add(part.len()) > MAX_CONCAT {
                return Err(rt.throw_str("RangeError: Invalid string length"));
            }
            result.append_js(&part);
        }
        Ok(JsVal::Str(result))
    });
    rt.set_native_method(sp, "repeat", |rt, this, args| {
        let s = string(rt, this)?;
        let count = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?.trunc();
        if count < 0.0 || count.is_infinite() || s.len().saturating_mul(count as usize) > MAX_CONCAT
        {
            return Err(rt.throw_str("RangeError: Invalid string length"));
        }
        if s.is_empty() || count == 1. {
            return Ok(JsVal::Str(s));
        }
        if let Some(raw) = s.raw_units() {
            return Ok(JsVal::Str(JsString::from_units(
                &raw.repeat(count as usize),
            )));
        }
        Ok(JsVal::Str(s.repeat(count as usize).into()))
    });
    rt.set_native_method(sp, "padStart", |rt, t, a| pad(rt, t, a, true));
    rt.set_native_method(sp, "padEnd", |rt, t, a| pad(rt, t, a, false));
    rt.set_native_method(sp, "isWellFormed", |rt, this, _| {
        Ok(JsVal::Bool(string(rt, this)?.raw_units().is_none()))
    });
    rt.set_native_method(sp, "toWellFormed", |rt, this, _| {
        let s = string(rt, this)?;
        if s.raw_units().is_none() {
            Ok(JsVal::Str(s))
        } else {
            Ok(JsVal::str(&s))
        }
    });
    let proto = rt.alloc_obj(Some(rt.iterator_prototype()),ObjectKind::Ordinary);
    rt.string_iterator_proto = proto;
    rt.set_native_method(proto, "next", next);
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("String Iterator"));
    let iterator = rt.alloc_native_fn("[Symbol.iterator]", |rt, this, _| {
        let text = string(rt, this)?;
        Ok(JsVal::Object(rt.alloc_obj(
            Some(rt.string_iterator_proto),
            ObjectKind::StringIterator { text, cursor: 0 },
        )))
    });
    rt.heap[iterator.0].constructible = false;
    rt.set_hidden(sp, "@@iterator", JsVal::Object(iterator));
    rt.set_native_method(sp, "charAt", char_at_method);
    rt.set_native_method(sp, "at", |rt, t, a| char_at(rt, t, a, true));
    rt.set_native_method(sp, "slice", |rt, t, a| slice(rt, t, a, Slice::Slice));
    rt.set_native_method(sp, "substr", |rt, t, a| slice(rt, t, a, Slice::Substr));
    rt.set_native_method(sp, "substring", |rt, t, a| {
        slice(rt, t, a, Slice::Substring)
    });
    rt.set_native_method(sp, "indexOf", |rt, t, a| search(rt, t, a, Search::Index));
    rt.set_native_method(sp, "lastIndexOf", |rt, t, a| search(rt, t, a, Search::Last));
    rt.set_native_method(sp, "includes", |rt, t, a| {
        search(rt, t, a, Search::Includes)
    });
    rt.set_native_method(sp, "startsWith", |rt, t, a| {
        search(rt, t, a, Search::Starts)
    });
    rt.set_native_method(sp, "endsWith", |rt, t, a| search(rt, t, a, Search::Ends));
    rt.set_native_method(sp, "charCodeAt", char_code_at);
    rt.set_native_method(sp, "codePointAt", |rt, this, args| {
        let text = string(rt, this)?;
        let i = integer(rt, args.first(), 0)? as usize;
        let Some(a) = rt.string_index.unit(&text, i) else {
            return Ok(JsVal::Undefined);
        };
        if (0xd800..=0xdbff).contains(&a)
            && let Some(b @ 0xdc00..=0xdfff) = rt.string_index.unit(&text, i + 1)
        {
            let scalar = 0x10000 + ((a as u32 - 0xd800) << 10) + (b as u32 - 0xdc00);
            return Ok(JsVal::Number(scalar as f64));
        }
        Ok(JsVal::Number(a as f64))
    });
    legacy_method(rt, sp, "anchor", 1, |rt, this, args| {
        create_html(rt, this, args, "a", Some("name"))
    });
    legacy_method(rt, sp, "big", 0, |rt, this, args| {
        create_html(rt, this, args, "big", None)
    });
    legacy_method(rt, sp, "blink", 0, |rt, this, args| {
        create_html(rt, this, args, "blink", None)
    });
    legacy_method(rt, sp, "bold", 0, |rt, this, args| {
        create_html(rt, this, args, "b", None)
    });
    legacy_method(rt, sp, "fixed", 0, |rt, this, args| {
        create_html(rt, this, args, "tt", None)
    });
    legacy_method(rt, sp, "fontcolor", 1, |rt, this, args| {
        create_html(rt, this, args, "font", Some("color"))
    });
    legacy_method(rt, sp, "fontsize", 1, |rt, this, args| {
        create_html(rt, this, args, "font", Some("size"))
    });
    legacy_method(rt, sp, "italics", 0, |rt, this, args| {
        create_html(rt, this, args, "i", None)
    });
    legacy_method(rt, sp, "link", 1, |rt, this, args| {
        create_html(rt, this, args, "a", Some("href"))
    });
    legacy_method(rt, sp, "small", 0, |rt, this, args| {
        create_html(rt, this, args, "small", None)
    });
    legacy_method(rt, sp, "strike", 0, |rt, this, args| {
        create_html(rt, this, args, "strike", None)
    });
    legacy_method(rt, sp, "sub", 0, |rt, this, args| {
        create_html(rt, this, args, "sub", None)
    });
    legacy_method(rt, sp, "sup", 0, |rt, this, args| {
        create_html(rt, this, args, "sup", None)
    });
}

pub(super) fn from_char_code(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let mut units = Vec::with_capacity(args.len());
    for value in args {
        units.push(integer_bits(rt.number_checked(value)?) as u16);
    }
    Ok(JsVal::Str(JsString::from_units(&units)))
}

pub(super) fn install_static(rt: &mut JsRuntime, ctor: ObjId) {
    rt.set_native_method(ctor, "fromCharCode", from_char_code);
    rt.set_native_method(ctor, "fromCodePoint", |rt, _, args| {
        let mut units = Vec::new();
        for v in args {
            let n = rt.number_checked(v)?;
            if n.fract() != 0. || !(0.0..=0x10ffff as f64).contains(&n) {
                return Err(rt.throw_str("RangeError: invalid code point"));
            }
            if n < 65536. {
                units.push(n as u16);
            } else if let Some(ch) = char::from_u32(n as u32) {
                units.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            }
        }
        Ok(JsVal::Str(JsString::from_units(&units)))
    });
}

impl JsRuntime {
    // Both operands have already undergone ToPrimitive. In particular, an
    // RHS getter, valueOf or a nested assignment may have replaced the
    // original binding or copied the old value. Check identity only *after*
    // these effects and let Arc guard snapshots retained by other consumers.
    pub(super) fn add_text(
        &mut self,
        a: JsVal,
        b: JsVal,
        local: Option<(EnvId, &str)>,
    ) -> Result<JsVal, JsVal> {
        if matches!(a, JsVal::Symbol(_)) || matches!(b, JsVal::Symbol(_)) {
            return Err(self.throw_str("TypeError: Cannot convert a Symbol value to a string"));
        }
        let mut left = if let JsVal::Str(s) = a {
            s
        } else {
            JsString::from(self.val_to_string(&a))
        };
        let right = if let JsVal::Str(s) = b {
            s
        } else {
            JsString::from(self.val_to_string(&b))
        };
        if left.len().saturating_add(right.len()) > MAX_CONCAT {
            return Err(self.throw_str("RangeError: Invalid string length"));
        }
        if let Some((mut env, name)) = local {
            loop {
                if self.modules.alias(env, name) {
                    break;
                }
                let scope = &mut self.envs[env.0];
                if let Some(binding) = scope.bindings.get_mut(name) {
                    if !binding.is_const
                        && !binding.uninitialized
                        && !binding.readonly_silent
                        && let JsVal::Str(current) = &mut binding.val
                        && current.same_buffer(&left)
                    {
                        // A global var has two references to the same value.
                        // Reuse its buffer only for a plain writable data slot
                        // still mirroring the binding after RHS side effects.
                        // No JS, getters or setters execute in this section.
                        if env == self.global_env && !binding.lexical {
                            let Some(slot) = self.heap[self.global_obj.0].props.get_mut(name) else {
                                break;
                            };
                            if slot.accessor || !slot.writable
                                || !matches!(&slot.value, JsVal::Str(s) if current.same_buffer(s))
                            {
                                break;
                            }
                            drop(left);
                            slot.value = JsVal::Undefined;
                            current.append_js(&right);
                            slot.value = JsVal::Str(current.clone());
                            return Ok(slot.value.clone());
                        }
                        drop(left);
                        current.append_js(&right);
                        return Ok(JsVal::Str(current.clone()));
                    }
                    break;
                }
                let Some(parent) = scope.parent else { break };
                env = parent;
            }
        }
        left.append_js(&right);
        Ok(JsVal::Str(left))
    }
}

pub(super) fn raw(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let template = args.first().unwrap_or(&JsVal::Undefined);
    let raw = rt.get_prop(template, "raw")?;
    let n = array::length(rt, &raw)?;
    let mut out = String::new();
    let mut units = Vec::new();
    for i in 0..n {
        let seg = rt.get_prop(&raw, &i.to_string())?;
        let substitution = args.get(i + 1).filter(|_| i + 1 < n);
        for item in std::iter::once(&seg).chain(substitution) {
            let text = as_text(rt, item)?;
            if units.len() + out.len() + text.len() > MAX_CONCAT {
                return Err(rt.throw_str("RangeError: Invalid string length"));
            }
            if let Some(raw) = text.raw_units() {
                units.extend(out.encode_utf16());
                out.clear();
                units.extend_from_slice(raw);
            } else {
                out.push_str(&text);
            }
        }
    }
    Ok(JsVal::Str(JsString::finish_literal(units, out)))
}
