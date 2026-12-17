//! JSON grammar and the JavaScript callbacks that run after parsing / before
//! serialization. Cursor operations never slice text at an unchecked byte index.
use super::*;
use std::collections::HashSet;
use std::fmt::Write;

const MAX_DEPTH: usize = 256;
const MAX_SIZE: usize = 32 * 1024 * 1024;
type ResultVal = Result<JsVal, JsVal>;

// The lossy UTF-8 view has a U+FFFD at every isolated surrogate. Keep a
// sparse map only for those units so JSON text and source spans round-trip
// without slowing down the normal, well-formed path.
#[derive(Default)]
struct Wide(Vec<(usize, u16)>);
impl Wide {
    fn add(&mut self, value: &JsString, mut pos: usize) {
        if let Some(units) = value.raw_units() {
            for ch in char::decode_utf16(units.iter().copied()) {
                match ch {
                    Ok(c) => pos += c.len_utf8(),
                    Err(err) => {
                        self.0.push((pos, err.unpaired_surrogate()));
                        pos += '\u{fffd}'.len_utf8();
                    }
                }
            }
        }
    }
    fn append(
        &self,
        src: &str,
        mut begin: usize,
        end: usize,
        units: &mut Vec<u16>,
        text: &mut String,
    ) {
        if !self.0.is_empty() {
            let idx = self.0.partition_point(|(n, _)| *n < begin);
            for &(at, u) in &self.0[idx..] {
                if at >= end {
                    break;
                }
                text.push_str(&src[begin..at]);
                JsString::push_unit(units, text, u);
                begin = at + 3;
            }
        }
        text.push_str(&src[begin..end]);
    }
    fn slice(&self, src: &str, begin: usize, end: usize) -> JsString {
        if self.0.is_empty() {
            return JsString::from(&src[begin..end]);
        }
        let (mut units, mut text) = (Vec::new(), String::new());
        self.append(src, begin, end, &mut units, &mut text);
        JsString::finish_literal(units, text)
    }
}

/// Portable reference scanner: scans `bytes[start..]` until a JSON string
/// terminator (`"`), escape (`\`), or ASCII control byte (`< 0x20`), returning
/// the absolute byte index in `bytes` (`start..=bytes.len()`, or `start` if
/// `start > bytes.len()`).
#[inline]
pub(crate) fn scan_json_string_scalar(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while let Some(&b) = bytes.get(i) {
        if b == b'"' || b == b'\\' || b < 32 {
            break;
        }
        i += 1;
    }
    i
}

/// Safe dispatcher: scans forward from `start` until `"`, `\`, or `< 0x20`,
/// delegating to `ferrum_platform::js_kernels::try_scan_json_string` when
/// enabled and preconditions hold, otherwise using [`scan_json_string_scalar`].
#[inline]
fn scan_json_string(bytes: &[u8], start: usize) -> usize {
    if let Some(pos) = ferrum_platform::js_kernels::try_scan_json_string(bytes, start) {
        return pos;
    }
    scan_json_string_scalar(bytes, start)
}

// Capture offsets only if a reviver is present. The same primitive at a
// different key need not have the same spelling (1e1, 10.00, 10).
struct Record {
    original: JsVal,
    start: u32,
    end: u32,
}
type Records = std::collections::HashMap<ObjId, std::collections::HashMap<String, Record>>;
struct Reader<'a> {
    wide: &'a Wide,
    trace: Option<&'a mut Records>,
    src: &'a str,
    pos: usize,
    budget: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }
    fn take(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }
    fn digits(&mut self) -> Result<(), &'static str> {
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if start == self.pos {
            Err("Expected a digit")
        } else {
            Ok(())
        }
    }
    fn fast_integer(&mut self, start: usize) -> Option<f64> {
        let bytes = self.src.as_bytes();
        let mut i = start;
        let negative = bytes.get(i) == Some(&b'-');
        if negative {
            i += 1;
        }
        let first = *bytes.get(i)?;
        let mut acc = 0u64;
        if first == b'0' {
            i += 1;
            if bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
        } else if first.is_ascii_digit() {
            while let Some(&b) = bytes.get(i) {
                if !b.is_ascii_digit() {
                    break;
                }
                acc = acc.checked_mul(10)?.checked_add((b - b'0') as u64)?;
                i += 1;
            }
        } else {
            return None;
        }
        // Only commit the fast path when the token ends exactly here; a
        // fractional/exponent suffix or any other character falls back to the
        // general scanner so error messages and rounding stay identical.
        if bytes.get(i).is_some_and(|b| {
            !matches!(b, b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n')
        }) {
            return None;
        }
        self.pos = i;
        let value = acc as f64;
        Some(if negative { -value } else { value })
    }
    fn number(&mut self) -> Result<JsVal, &'static str> {
        let start = self.pos;
        if let Some(value) = self.fast_integer(start) {
            return Ok(JsVal::Number(value));
        }
        self.pos = start;
        self.take(b'-');
        if !self.take(b'0') {
            self.digits()?;
        }
        if self.take(b'.') {
            self.digits()?;
        }
        if self.take(b'E') || self.take(b'e') {
            if !self.take(b'+') {
                self.take(b'-');
            }
            self.digits()?;
        }
        let num = self.src[start..self.pos]
            .parse()
            .map_err(|_| "Invalid number")?;
        Ok(JsVal::Number(num))
    }
    fn hex(&mut self) -> Result<u32, &'static str> {
        let mut value = 0;
        for _ in 0..4 {
            let byte = self.peek().ok_or("Truncated Unicode escape")?;
            let digit = (byte as char)
                .to_digit(16)
                .ok_or("Invalid Unicode escape")?;
            value = value * 16 + digit;
            self.pos += 1;
        }
        Ok(value)
    }
    fn string(&mut self) -> Result<JsString, &'static str> {
        if self.peek() != Some(b'"') {
            return Err("Expected a JSON string");
        }
        // Unescaped string fast path: copy straight from the source slice so
        // short keys/values never allocate a temporary String.
        let start = self.pos + 1;
        let bytes = self.src.as_bytes();
        let i = scan_json_string(bytes, start);
        if bytes.get(i) == Some(&b'"') {
            self.pos = i + 1;
            return Ok(self.wide.slice(self.src, start, i));
        }
        let mut units = Vec::new();
        self.pos = start;
        let mut text = String::new();
        loop {
            let begin = self.pos;
            while self
                .peek()
                .is_some_and(|c| c >= 32 && c != b'"' && c != b'\\')
            {
                self.pos += 1;
            }
            self.wide
                .append(self.src, begin, self.pos, &mut units, &mut text);
            if self.take(b'"') {
                return Ok(JsString::finish_literal(units, text));
            }
            if !self.take(b'\\') {
                return Err("Control character or unterminated string");
            }
            let b = self.peek().ok_or("Incomplete escape")?;
            self.pos += 1;
            match b {
                b'"' | b'\\' | b'/' => text.push(b as char),
                b'n' => text.push('\n'),
                b'r' => text.push('\r'),
                b't' => text.push('\t'),
                b'b' => text.push('\u{8}'),
                b'f' => text.push('\u{c}'),
                b'u' => {
                    let mut scalar = self.hex()?;
                    if (0xD800..=0xDBFF).contains(&scalar)
                        && self.src.as_bytes()[self.pos..].starts_with(b"\\u")
                    {
                        let saved = self.pos;
                        self.pos += 2;
                        let low = self.hex()?;
                        if (0xDC00..=0xDFFF).contains(&low) {
                            scalar = 0x10000 + ((scalar - 0xD800) << 10) + (low - 0xDC00);
                        } else {
                            self.pos = saved;
                        }
                    }
                    if let Some(c) = char::from_u32(scalar) {
                        text.push(c)
                    } else {
                        JsString::push_unit(&mut units, &mut text, scalar as u16)
                    }
                }
                _ => return Err("Invalid escape character"),
            }
        }
    }
    fn value(&mut self, rt: &mut JsRuntime, depth: usize) -> Result<JsVal, &'static str> {
        if depth > MAX_DEPTH || ferrum_platform::stack_is_low() {
            return Err("JSON nesting limit exceeded");
        }
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or("JSON value limit exceeded")?;
        self.ws();
        match self.peek() {
            Some(b'"') => Ok(JsVal::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                let mut entries = std::collections::HashMap::new();
                self.ws();
                if !self.take(b']') {
                    loop {
                        self.ws();
                        let start = self.pos as u32;
                        let v = self.value(rt, depth + 1)?;
                        if self.trace.is_some() {
                            entries.insert(
                                items.len().to_string(),
                                Record {
                                    original: v.clone(),
                                    start,
                                    end: self.pos as u32,
                                },
                            );
                        }
                        items.push(v);
                        self.ws();
                        if self.take(b']') {
                            break;
                        }
                        if !self.take(b',') {
                            return Err("Expected array delimiter");
                        }
                    }
                }
                let id = rt.alloc_array(items);
                if let Some(map) = self.trace.as_mut()
                    && !entries.is_empty()
                {
                    map.insert(id, entries);
                }
                Ok(JsVal::Object(id))
            }
            Some(b'{') => {
                self.pos += 1;
                let obj = rt.alloc_plain_obj();
                self.ws();
                if !self.take(b'}') {
                    loop {
                        self.ws();
                        let key = symbols::encode_name(self.string()?);
                        self.ws();
                        if !self.take(b':') {
                            return Err("Expected ':'");
                        }
                        self.ws();
                        let start = self.pos as u32;
                        let v = self.value(rt, depth + 1)?;
                        if let Some(map) = self.trace.as_mut() {
                            map.entry(obj).or_default().insert(
                                key.to_string(),
                                Record {
                                    original: v.clone(),
                                    start,
                                    end: self.pos as u32,
                                },
                            );
                        }
                        rt.set_prop_raw(obj, &key, v);
                        self.ws();
                        if self.take(b'}') {
                            break;
                        }
                        if !self.take(b',') {
                            return Err("Expected object delimiter");
                        }
                    }
                }
                Ok(JsVal::Object(obj))
            }
            _ => {
                for (keyword, v) in [
                    ("null", JsVal::Null),
                    ("true", JsVal::Bool(true)),
                    ("false", JsVal::Bool(false)),
                ] {
                    if self.src.as_bytes()[self.pos..].starts_with(keyword.as_bytes()) {
                        self.pos += keyword.len();
                        return Ok(v);
                    }
                }
                Err("Expected a JSON value")
            }
        }
    }
}

pub fn json_parse_str(rt: &mut JsRuntime, src: &str) -> ResultVal {
    read(rt, src, &Wide::default(), None)
}

fn read(rt: &mut JsRuntime, src: &str, wide: &Wide, trace: Option<&mut Records>) -> ResultVal {
    if src.len() > MAX_SIZE {
        return Err(rt.throw_str("RangeError: JSON size limit exceeded"));
    }
    let mut input = Reader {
        src,
        pos: 0,
        budget: 1_000_000,
        trace,
        wide,
    };
    let value = input
        .value(rt, 0)
        .map_err(|e| rt.throw_str(format!("SyntaxError: {e} at byte {}", input.pos)))?;
    input.ws();
    if input.pos != src.len() {
        return Err(rt.throw_str(format!(
            "SyntaxError: Unexpected data at byte {}",
            input.pos
        )));
    }
    Ok(value)
}

fn callback(rt: &JsRuntime, v: Option<&JsVal>) -> Option<ObjId> {
    if let Some(&JsVal::Object(id)) = v
        && rt.is_callable(id)
    {
        Some(id)
    } else {
        None
    }
}

fn array_length(rt: &mut JsRuntime, value: &JsVal) -> Result<usize, JsVal> {
    let len = array::to_length(rt, value)?;
    if len > 2_000_000 {
        return Err(rt.throw_str("RangeError: JSON array length limit"));
    }
    Ok(len)
}

struct Reviver<'a> {
    records: Records,
    src: &'a str,
    wide: &'a Wide,
    func: ObjId,
}
impl Reviver<'_> {
    fn step(
        &self,
        rt: &mut JsRuntime,
        holder: ObjId,
        key: &str,
        entry: Option<&Record>,
        depth: usize,
    ) -> ResultVal {
        if depth > MAX_DEPTH || ferrum_platform::stack_is_low() {
            return Err(rt.throw_str("RangeError: JSON reviver nesting limit"));
        }
        rt.check_budget()?;
        let value = rt.get_prop(&JsVal::Object(holder), key)?;
        let context = rt.alloc_plain_obj();
        let original = entry.filter(|r| objects::same_value(&r.original, &value));
        if let JsVal::Object(id) = value {
            let records = original.and_then(|_| self.records.get(&id));
            let visit = |rt: &mut JsRuntime, k: &str| -> Result<(), JsVal> {
                let item = records.and_then(|m| m.get(k));
                let next = self.step(rt, id, k, item, depth + 1)?;
                if matches!(next, JsVal::Undefined) {
                    rt.checked_delete(id, k)?;
                } else {
                    rt.checked_define(id, k, &descriptor::Descriptor::data(next, true))?;
                }
                Ok(())
            };
            if rt.array_brand(&value)? {
                for i in 0..array_length(rt, &value)? {
                    visit(rt, &i.to_string())?;
                }
            } else {
                for k in rt.checked_keys(&value, true, false)? {
                    visit(rt, &k)?;
                }
            }
        } else if let Some(r) = original {
            let source = self.wide.slice(self.src, r.start as usize, r.end as usize);
            rt.set_prop_raw(context, "source", JsVal::Str(source));
        }
        rt.call_function(
            self.func,
            JsVal::Object(holder),
            &[symbols::key(key), value, JsVal::Object(context)],
        )
    }
}

fn text(rt: &mut JsRuntime, args: &[JsVal]) -> Result<JsString, JsVal> {
    let src = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
    if src.len() > MAX_SIZE {
        return Err(rt.throw_str("RangeError: JSON size limit exceeded"));
    }
    Ok(src)
}
pub(super) fn parse(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let src = text(rt, args)?;
    let mut wide = Wide::default();
    wide.add(&src, 0);
    let Some(func) = callback(rt, args.get(1)) else {
        return read(rt, &src, &wide, None);
    };
    let mut records = Records::new();
    let value = read(rt, &src, &wide, Some(&mut records))?;
    let holder = rt.alloc_plain_obj();
    let whitespace = [' ', '\n', '\r', '\t'];
    let root = Record {
        original: value.clone(),
        start: (src.len() - src.trim_start_matches(whitespace).len()) as u32,
        end: src.trim_end_matches(whitespace).len() as u32,
    };
    rt.set_prop_raw(holder, "", value);
    Reviver {
        func,
        records,
        src: &src,
        wide: &wide,
    }
    .step(rt, holder, "", Some(&root), 0)
}

pub(super) fn raw(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let src = text(rt, args)?;
    if src.is_empty()
        || src.starts_with(['{', '['])
        || src.trim_matches([' ', '\n', '\r', '\t']) != &*src
    {
        return Err(rt.throw_str(
            "SyntaxError: raw JSON requires a single primitive without surrounding whitespace",
        ));
    }
    // Validate with the same grammar as JSON.parse. A private brand, not an
    // object's properties or prototype, grants verbatim serialization.
    json_parse_str(rt, &src)?;
    let id = rt.alloc_obj(None, ObjectKind::RawJson(src.clone()));
    rt.heap[id.0].put(
        "rawJSON",
        PropSlot {
            writable: false,
            configurable: false,
            ..PropSlot::data(JsVal::Str(src))
        },
    );
    rt.heap[id.0].extensible = false;
    Ok(JsVal::Object(id))
}
pub(super) fn is_raw(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    Ok(JsVal::Bool(
        matches!(args.first(),Some(JsVal::Object(o)) if matches!(rt.heap[o.0].kind,ObjectKind::RawJson(_))),
    ))
}

fn quote_value(out: &mut String, s: &JsString) {
    if let Some(units) = s.raw_units() {
        out.push('"');
        for item in char::decode_utf16(units.iter().copied()) {
            match item {
                Ok(c) => quoted_char(out, c),
                Err(e) => {
                    let _ = write!(out, "\\u{:04x}", e.unpaired_surrogate());
                }
            }
        }
        out.push('"');
    } else {
        quote(out, s)
    }
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        quoted_char(out, c)
    }
    out.push('"');
}
fn quoted_char(out: &mut String, c: char) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{8}' => out.push_str("\\b"),
        '\u{c}' => out.push_str("\\f"),
        c if c < ' ' => {
            let _ = write!(out, "\\u{:04x}", c as u32);
        }
        _ => out.push(c),
    }
}

struct Writer {
    ancestors: HashSet<ObjId>,
    gap: JsString,
    wide: Wide,
    names: Option<Vec<String>>,
    replacer: Option<ObjId>,
    budget: usize,
    out: String,
}
impl Writer {
    fn indent(&mut self, level: usize) {
        if self.gap.is_empty() {
            return;
        }
        self.out.push('\n');
        for _ in 0..level {
            self.wide.add(&self.gap, self.out.len());
            self.out.push_str(&self.gap);
        }
    }
    fn transform(&self, rt: &mut JsRuntime, holder: ObjId, key: &str) -> ResultVal {
        let mut v = rt.get_prop(&JsVal::Object(holder), key)?;
        if matches!(v, JsVal::Object(_) | JsVal::BigInt(_)) {
            let method = rt.get_prop(&v, "toJSON")?;
            if let Some(f) = callback(rt, Some(&method)) {
                v = rt.call_function(f, v, &[symbols::key(key)])?;
            }
        }
        if let Some(f) = self.replacer {
            v = rt.call_function(f, JsVal::Object(holder), &[symbols::key(key), v])?;
        }
        if let JsVal::Object(o) = v {
            if rt.is_callable(o) {
                return Ok(JsVal::Undefined);
            }
            match &rt.heap[o.0].kind {
                ObjectKind::Boxed(JsVal::Str(_)) => return rt.checked_text(&v).map(JsVal::Str),
                ObjectKind::Boxed(JsVal::Number(_)) => {
                    return rt.number_checked(&v).map(JsVal::Number);
                }
                ObjectKind::Boxed(x @ (JsVal::Bool(_) | JsVal::BigInt(_))) => return Ok(x.clone()),
                _ => {}
            }
        }
        Ok(v)
    }
    fn write(&mut self, rt: &mut JsRuntime, v: JsVal, depth: usize) -> Result<(), JsVal> {
        if self.budget == 0
            || self.out.len() > MAX_SIZE
            || depth > MAX_DEPTH
            || ferrum_platform::stack_is_low()
        {
            return Err(rt.throw_str("RangeError: JSON serialization limit"));
        }
        self.budget -= 1;
        match v {
            JsVal::Str(s) => quote_value(&mut self.out, &s),
            JsVal::Bool(v) => self.out.push_str(if v { "true" } else { "false" }),
            JsVal::BigInt(_) => {
                return Err(rt.throw_str("TypeError: Cannot serialize a BigInt as JSON"));
            }
            JsVal::Number(n) if n.is_finite() => self.out.push_str(&rt.val_to_string(&v)),
            JsVal::Object(id) => {
                if let ObjectKind::RawJson(text) = &rt.heap[id.0].kind {
                    self.wide.add(text, self.out.len());
                    self.out.push_str(text);
                    return Ok(());
                }
                if !self.ancestors.insert(id) {
                    return Err(rt.throw_str("TypeError: Converting circular structure to JSON"));
                }
                if rt.array_brand(&v)? {
                    let length = array_length(rt, &v)?;
                    self.out.push('[');
                    for i in 0..length {
                        if i > 0 {
                            self.out.push(',')
                        }
                        self.indent(depth + 1);
                        let elem = self.transform(rt, id, &i.to_string())?;
                        self.write(rt, elem, depth + 1)?;
                    }
                    if length > 0 {
                        self.indent(depth)
                    }
                    self.out.push(']');
                } else {
                    let keys = match &self.names {
                        Some(names) => names.clone(),
                        None => rt.checked_keys(&v, true, false)?,
                    };
                    let mut any = false;
                    self.out.push('{');
                    for k in keys {
                        rt.check_budget()?;
                        let p = self.transform(rt, id, &k)?;
                        if matches!(p, JsVal::Undefined | JsVal::Symbol(_)) {
                            continue;
                        }
                        if any {
                            self.out.push(',')
                        }
                        self.indent(depth + 1);
                        any = true;
                        if let JsVal::Str(name) = symbols::key(&k) {
                            quote_value(&mut self.out, &name);
                        }
                        self.out.push(':');
                        if !self.gap.is_empty() {
                            self.out.push(' ');
                        }
                        self.write(rt, p, depth + 1)?;
                    }
                    if any {
                        self.indent(depth)
                    }
                    self.out.push('}');
                }
                self.ancestors.remove(&id);
            }
            _ => self.out.push_str("null"),
        }
        Ok(())
    }
}
fn options(rt: &mut JsRuntime, args: &[JsVal]) -> Result<(Option<Vec<String>>, JsString), JsVal> {
    // Processing the replacer is observable and precedes conversion of space.
    let mut names = None;
    if let Some(replacer @ JsVal::Object(o)) = args.get(1)
        && !rt.is_callable(*o)
        && rt.array_brand(replacer)?
    {
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        for i in 0..array_length(rt, replacer)? {
            rt.check_budget()?;
            let v = rt.get_prop(replacer, &i.to_string())?;
            if matches!(v, JsVal::Str(_) | JsVal::Number(_))
                || matches!(v,JsVal::Object(o) if matches!(rt.heap[o.0].kind,ObjectKind::Boxed(JsVal::Str(_)|JsVal::Number(_))))
            {
                let key = symbols::encode_name(rt.checked_text(&v)?);
                if seen.insert(key.clone()) {
                    list.push(key.to_string());
                }
            }
        }
        names = Some(list);
    }
    let mut space = args.get(2).cloned().unwrap_or(JsVal::Undefined);
    if let JsVal::Object(o) = space {
        match rt.heap[o.0].kind {
            ObjectKind::Boxed(JsVal::Number(_)) => {
                space = JsVal::Number(rt.number_checked(&space)?)
            }
            ObjectKind::Boxed(JsVal::Str(_)) => space = JsVal::Str(rt.checked_text(&space)?),
            _ => {}
        }
    }
    let gap = match space {
        JsVal::Number(n) => JsString::from(" ".repeat((n as usize).min(10))),
        JsVal::Str(s) => JsString::from_units(&s.units().take(10).collect::<Vec<_>>()),
        _ => JsString::from(""),
    };
    Ok((names, gap))
}
pub(crate) fn stringify(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> ResultVal {
    let holder = rt.alloc_plain_obj();
    rt.set_prop_raw(
        holder,
        "",
        args.first().cloned().unwrap_or(JsVal::Undefined),
    );
    let (names, gap) = options(rt, args)?;
    let mut w = Writer {
        wide: Wide::default(),
        ancestors: HashSet::new(),
        gap,
        names,
        replacer: callback(rt, args.get(1)),
        budget: 1_000_000,
        out: String::new(),
    };
    let value = w.transform(rt, holder, "")?;
    if matches!(value, JsVal::Undefined | JsVal::Symbol(_)) {
        return Ok(JsVal::Undefined);
    }
    w.write(rt, value, 0)?;
    if w.out.len() > MAX_SIZE {
        return Err(rt.throw_str("RangeError: JSON size limit exceeded"));
    }
    if w.wide.0.is_empty() {
        Ok(JsVal::str(w.out))
    } else {
        Ok(JsVal::Str(w.wide.slice(&w.out, 0, w.out.len())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_platform::js_kernels::{self, KernelBackend};

    struct XorShift64(u64);

    impl XorShift64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn next_u8(&mut self) -> u8 {
            (self.next_u64() >> 56) as u8
        }
        fn next_usize(&mut self, bound: usize) -> usize {
            (self.next_u64() as usize) % bound
        }
    }

    fn build_mode() -> &'static str {
        if cfg!(feature = "portable-kernels") {
            "portable-kernels"
        } else {
            "default"
        }
    }

    fn check_json_scan(bytes: &[u8], start: usize, label: &str, seed: Option<u64>) {
        let mode = build_mode();
        let remaining = bytes.len().saturating_sub(start);
        let expected_backend = js_kernels::select_scanner_backend(remaining, js_kernels::has_avx2());
        let expected = scan_json_string_scalar(bytes, start);
        let dispatched = scan_json_string(bytes, start);
        let (direct, actual_backend) = match js_kernels::try_scan_json_string(bytes, start) {
            Some(pos) => (pos, KernelBackend::Avx2),
            None => (scan_json_string_scalar(bytes, start), KernelBackend::Portable),
        };
        assert_eq!(
            actual_backend, expected_backend,
            "json backend mismatch ({label}) seed={seed:?} mode={mode} start={start} len={}",
            bytes.len()
        );
        assert_eq!(
            dispatched, expected,
            "json dispatcher mismatch ({label}) seed={seed:?} mode={mode} backend={actual_backend:?} start={start} len={} input={bytes:02x?}",
            bytes.len()
        );
        assert_eq!(
            direct, expected,
            "json direct kernel mismatch ({label}) seed={seed:?} mode={mode} backend={actual_backend:?} start={start} len={} input={bytes:02x?}",
            bytes.len()
        );
    }

    #[test]
    fn json_scanner_dispatch_and_portable_mode_observability() {
        let buf96 = [b'a'; 96];

        // Negative AVX2 branch check without forging CPU capability.
        for len in [0usize, 1, 15, 16, 31, 32, 33, 63, 64, 96] {
            assert_eq!(
                js_kernels::select_scanner_backend(len, false),
                KernelBackend::Portable
            );
        }

        if cfg!(feature = "portable-kernels") {
            assert_eq!(js_kernels::active_scanner_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 0), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 17), None);
        } else if js_kernels::has_avx2() {
            assert_eq!(js_kernels::active_scanner_backend(), KernelBackend::Avx2);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 0), Some(96));
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 64), Some(96));
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 65), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 96), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 97), None);
        } else {
            assert_eq!(js_kernels::active_scanner_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 0), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 17), None);
        }
    }

    #[test]
    fn json_scanner_all_256_bytes_every_position_0_to_64_in_96_byte_buffer() {
        let mut buf = [b'a'; 96];
        for start in [0usize, 1, 7, 15, 16, 31] {
            // Plant hostile stop bytes strictly before `start` — must always be ignored!
            for i in 0..start {
                buf[i] = match i % 4 {
                    0 => b'"',
                    1 => b'\\',
                    2 => 0x00,
                    _ => 0x1f,
                };
            }
            buf[start..].fill(b'a');
            for pos in 0..=64usize {
                for b in 0u8..=255 {
                    let prev = buf[pos];
                    buf[pos] = b;
                    check_json_scan(&buf, start, "all256", None);
                    buf[pos] = prev;
                }
            }
        }
    }

    #[test]
    fn json_scanner_lengths_0_to_96_starts_0_to_31_boundaries_and_utf8() {
        // 1. Lengths 0..=96 x start offsets 0..=31 plus start == len and start > len.
        for len in 0..=96usize {
            let mut buf = vec![b'z'; len];
            // No stop bytes
            for start in 0..=31usize {
                check_json_scan(&buf, start, "no-stop", None);
            }
            check_json_scan(&buf, len, "start-eq-len", None);
            check_json_scan(&buf, len + 1, "start-gt-len", None);

            // Stop bytes strictly before `start`, no stop at or after `start`
            for start in 1..=31usize.min(len) {
                buf[..start].fill(b'"');
                buf[start..].fill(b'z');
                check_json_scan(&buf, start, "stop-before-start-quote", None);
                buf[..start].fill(0x00);
                check_json_scan(&buf, start, "stop-before-start-ctrl", None);
            }

            // All stop bytes (controls 0x00..=0x1F, quote, backslash)
            for stop in [0x00u8, 0x09, 0x0a, 0x0d, 0x1f, b'"', b'\\'] {
                buf.fill(stop);
                for start in [0usize, 1, 15, 16, 31, len] {
                    if start <= len {
                        check_json_scan(&buf, start, "all-stop", None);
                    }
                }
            }

            // All non-ASCII bytes 0x80..=0xFF must NOT be treated as control chars (< 0x20).
            for (idx, b) in buf.iter_mut().enumerate() {
                *b = 0x80u8.wrapping_add((idx as u8) & 0x7f);
            }
            for start in [0usize, 1, 15, 16, 31] {
                if start <= len {
                    let res = scan_json_string(&buf, start);
                    assert_eq!(res, len, "non-ASCII misclassified as stop len={len} start={start}");
                    check_json_scan(&buf, start, "non-ascii", None);
                }
            }
        }

        // 2. Boundaries 15/16, 31/32, 63/64 (relative to both 0 and start), multiple stops,
        //    and tail-only stops after the last full 32-byte block.
        let rel_positions = [0usize, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65];
        for start in [0usize, 1, 15, 16, 31] {
            for rem in [0usize, 1, 15, 16, 31, 32, 33, 47, 63, 64, 65, 95, 96] {
                let len = start + rem;
                let mut buf = vec![b'k'; len];
                if start > 0 {
                    buf[..start].fill(b'\\');
                }
                for &rel in &rel_positions {
                    if rel >= rem {
                        continue;
                    }
                    for stop in [0x00u8, 0x1f, b'"', b'\\'] {
                        buf[start..].fill(b'k');
                        buf[start + rel] = stop;
                        if start + rel + 1 < len {
                            buf[start + rel + 1] = b'"';
                        }
                        if rem > 0 {
                            buf[len - 1] = 0x01;
                        }
                        check_json_scan(&buf, start, "boundary-multi-stop", None);
                    }
                }
                // Tail-only stop after the last full 32-byte block
                let tail_off = rem & !31;
                if tail_off < rem {
                    for tail_pos in tail_off..rem {
                        buf[start..].fill(b'k');
                        buf[start + tail_pos] = b'"';
                        check_json_scan(&buf, start, "tail-only-stop", None);
                    }
                }
            }
        }

        // 3. Valid multi-byte UTF-8 sequences crossing 16/32/64-byte boundaries.
        for pad in [0usize, 14, 15, 16, 30, 31, 32, 62, 63, 64] {
            let s = format!("\"{}é€😀\u{2028}\u{2029}{}\"", "a".repeat(pad), "b".repeat(40));
            let bytes = s.as_bytes();
            check_json_scan(bytes, 1, "utf8-boundary", None);
            assert_eq!(scan_json_string(bytes, 1), bytes.len() - 1);
        }
    }

    #[test]
    fn json_scanner_seeded_random_differential() {
        const SEED: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut rng = XorShift64::new(SEED);

        for case_idx in 0..2500usize {
            let len = rng.next_usize(161);
            let start = if len == 0 { 0 } else { rng.next_usize(len + 2) };
            let mut buf = vec![0u8; len];
            match case_idx % 3 {
                0 => {
                    for b in &mut buf {
                        *b = rng.next_u8();
                    }
                }
                1 => {
                    // Sparse stops over ASCII + high bytes so scans cross multiple 32B blocks
                    for b in &mut buf {
                        let r = rng.next_u8();
                        *b = if r < 240 {
                            0x20 + (r % 95)
                        } else if r < 248 {
                            0x80 | r
                        } else {
                            match r & 3 {
                                0 => b'"',
                                1 => b'\\',
                                2 => rng.next_u8() & 0x1f,
                                _ => 0x1f,
                            }
                        };
                        if r < 240 && (*b == b'"' || *b == b'\\') {
                            *b = b'x';
                        }
                    }
                }
                _ => {
                    // Hostile prefix before `start`, sparse tail after `start`
                    for (idx, b) in buf.iter_mut().enumerate() {
                        if idx < start {
                            *b = if idx % 2 == 0 { b'"' } else { (idx as u8) & 0x1f };
                        } else {
                            let r = rng.next_u8();
                            *b = if r < 246 {
                                if r & 1 == 0 { b'a' + (r % 26) } else { 0x80 | r }
                            } else {
                                [b'"', b'\\', 0x00, 0x1f][(r as usize) & 3]
                            };
                        }
                    }
                }
            }
            let label = format!("json-rand-{case_idx}");
            check_json_scan(&buf, start, &label, Some(SEED));
        }
    }

    #[test]
    fn json_parse_valid_utf8_strings_across_simd_boundaries() {
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/json-test").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());

        for pad in [0usize, 15, 16, 31, 32, 33, 63, 64, 65, 95, 96] {
            let plain = format!("{}é€😀{}", "a".repeat(pad), "z".repeat(pad));
            let json_plain = format!("\"{plain}\"");
            let parsed = json_parse_str(&mut rt, &json_plain)
                .expect("valid plain UTF-8 JSON string must parse");
            assert_eq!(rt.val_to_string(&parsed), plain);

            let escaped_input = format!(
                "\"{}\\n\\\"\\\\\\u0041{}\"",
                "b".repeat(pad),
                "c".repeat(pad)
            );
            let expected_escaped = format!("{}\n\"\\A{}", "b".repeat(pad), "c".repeat(pad));
            let parsed_esc = json_parse_str(&mut rt, &escaped_input)
                .expect("valid escaped UTF-8 JSON string must parse");
            assert_eq!(rt.val_to_string(&parsed_esc), expected_escaped);

            // Control character inside string must be rejected at any position.
            let bad = format!("\"{}\x01{}\"", "d".repeat(pad), "e".repeat(pad));
            assert!(
                json_parse_str(&mut rt, &bad).is_err(),
                "unescaped control byte must fail JSON.parse at pad={pad}"
            );
        }
    }
}
