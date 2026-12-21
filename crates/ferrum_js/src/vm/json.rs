//! JSON grammar and the JavaScript callbacks that run after parsing / before
//! serialization. Cursor operations never slice text at an unchecked byte index.
use super::*;
use std::collections::HashSet;
use std::fmt::Write;

const MAX_DEPTH: usize = 256;
const MAX_SIZE: usize = 256 * 1024 * 1024;
const MAX_VALUES: usize = 16_000_000;
// `Record` stores byte offsets in `u32`; `MAX_SIZE` must never exceed `u32::MAX`.
const _: () = assert!(MAX_SIZE <= u32::MAX as usize);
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

/// Bitmask of the four legal RFC 8259 / ECMA-262 JSON whitespace bytes:
/// SP (`0x20`), HT (`0x09`), LF (`0x0A`), CR (`0x0D`). Never matches JS VT (`0x0B`) or FF (`0x0C`).
const JSON_WS_MASK: u64 =
    (1u64 << b' ') | (1u64 << b'\t') | (1u64 << b'\n') | (1u64 << b'\r');

#[inline]
const fn is_json_ws(b: u8) -> bool {
    b <= b' ' && ((JSON_WS_MASK >> b) & 1) != 0
}

/// Portable reference scanner: skips strict JSON whitespace (`0x20`, `0x09`, `0x0A`, `0x0D`)
/// starting at `start`, returning the absolute byte offset in `bytes`.
#[inline]
pub(crate) fn scan_json_ws_scalar(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while let Some(&b) = bytes.get(i) {
        if is_json_ws(b) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Safe dispatcher: skips strict JSON whitespace (`0x20`, `0x09`, `0x0A`, `0x0D`)
/// starting at `start`, returning the absolute byte offset in `bytes`.
///
/// Uses a short scalar lead (up to 16 bytes) so compact JSON and typical 1–16-space
/// pretty indentation avoid SIMD call overhead, then dispatches to
/// `ferrum_platform::js_kernels::try_scan_json_ws_prefix` for longer whitespace runs.
#[inline]
fn scan_json_ws(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let lead_end = start.saturating_add(16).min(bytes.len());
    while i < lead_end {
        if is_json_ws(bytes[i]) {
            i += 1;
        } else {
            return i;
        }
    }
    if i < bytes.len() {
        if let Some(n) = ferrum_platform::js_kernels::try_scan_json_ws_prefix(&bytes[i..]) {
            i += n;
        }
        return scan_json_ws_scalar(bytes, i);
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
pub(crate) mod background;

// Both the synchronous API and the background body reader use the same
// grammar, key escaping and resource limits. A builder may own a VM or emit
// transferable instructions. No callback is executed during parsing.
enum Scalar {
    String(JsString),
    Number(f64),
    Bool(bool),
    Null,
}

impl Scalar {
    fn into_js(self) -> JsVal {
        match self {
            Self::String(s) => JsVal::Str(s),
            Self::Number(n) => JsVal::Number(n),
            Self::Bool(b) => JsVal::Bool(b),
            Self::Null => JsVal::Null,
        }
    }
}

type Parsed<T> = Result<T, &'static str>;

trait Builder {
    type Value;
    type Array;
    fn scalar(&mut self, v: Scalar) -> Parsed<Self::Value>;
    fn array(&mut self) -> Parsed<Self::Array>;
    fn append(&mut self, array: &mut Self::Array, v: Self::Value, span: (u32, u32)) -> Parsed<()>;
    fn finish_array(&mut self, array: Self::Array) -> Parsed<Self::Value>;
    fn object(&mut self) -> Parsed<Self::Value>;
    fn property(
        &mut self,
        obj: &Self::Value,
        key: JsString,
        v: Self::Value,
        span: (u32, u32),
    ) -> Parsed<()>;
}

struct Heap<'a> {
    rt: &'a mut JsRuntime,
    trace: Option<&'a mut Records>,
}

impl Builder for Heap<'_> {
    type Value = JsVal;
    type Array = (Vec<JsVal>, std::collections::HashMap<String, Record>);

    fn scalar(&mut self, v: Scalar) -> Parsed<JsVal> {
        Ok(v.into_js())
    }
    fn array(&mut self) -> Parsed<Self::Array> {
        Ok((Vec::new(), std::collections::HashMap::new()))
    }
    fn append(
        &mut self,
        array: &mut Self::Array,
        v: JsVal,
        (start, end): (u32, u32),
    ) -> Parsed<()> {
        if self.trace.is_some() {
            array.1.insert(
                array.0.len().to_string(),
                Record {
                    original: v.clone(),
                    start,
                    end,
                },
            );
        }
        array.0.push(v);
        Ok(())
    }
    fn finish_array(&mut self, (items, entries): Self::Array) -> Parsed<JsVal> {
        let id = self.rt.alloc_array(items);
        if let Some(map) = self.trace.as_mut()
            && !entries.is_empty()
        {
            map.insert(id, entries);
        }
        Ok(JsVal::Object(id))
    }
    fn object(&mut self) -> Parsed<JsVal> {
        Ok(JsVal::Object(self.rt.alloc_plain_obj()))
    }
    fn property(
        &mut self,
        obj: &JsVal,
        key: JsString,
        v: JsVal,
        (start, end): (u32, u32),
    ) -> Parsed<()> {
        let JsVal::Object(id) = *obj else {
            unreachable!()
        };
        if let Some(map) = self.trace.as_mut() {
            map.entry(id).or_default().insert(
                key.to_string(),
                Record {
                    original: v.clone(),
                    start,
                    end,
                },
            );
        }
        self.rt.set_prop_raw(id, &key, v);
        Ok(())
    }
}

struct Reader<'a> {
    wide: &'a Wide,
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
    #[inline]
    fn ws(&mut self) {
        let bytes = self.src.as_bytes();
        let Some(&first) = bytes.get(self.pos) else {
            return;
        };
        if !is_json_ws(first) {
            return;
        }
        self.pos = scan_json_ws(bytes, self.pos + 1);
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
        if bytes
            .get(i)
            .is_some_and(|b| !matches!(b, b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n'))
        {
            return None;
        }
        self.pos = i;
        let value = acc as f64;
        Some(if negative { -value } else { value })
    }
    fn number(&mut self) -> Parsed<f64> {
        let start = self.pos;
        if let Some(value) = self.fast_integer(start) {
            return Ok(value);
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
        Ok(num)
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
        self.pos = i;
        if bytes.get(i) != Some(&b'\\') {
            return Err("Control character or unterminated string");
        }
        let mut units = Vec::new();
        let mut text = String::with_capacity((i - start).saturating_add(16));
        if i > start {
            self.wide.append(self.src, start, i, &mut units, &mut text);
        }
        loop {
            // Invariant: `self.src.as_bytes().get(self.pos) == Some(&b'\\')`.
            self.pos += 1;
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
            let begin = self.pos;
            let next = scan_json_string(self.src.as_bytes(), begin);
            self.pos = next;
            if next > begin {
                self.wide
                    .append(self.src, begin, next, &mut units, &mut text);
            }
            if self.take(b'"') {
                return Ok(JsString::finish_literal(units, text));
            }
            if self.peek() != Some(b'\\') {
                return Err("Control character or unterminated string");
            }
        }
    }
    fn value<B: Builder>(&mut self, out: &mut B, depth: usize) -> Parsed<B::Value> {
        if depth > MAX_DEPTH || ferrum_platform::stack_is_low() {
            return Err("JSON nesting limit exceeded");
        }
        self.budget = self
            .budget
            .checked_sub(1)
            .ok_or("JSON value limit exceeded")?;
        self.ws();
        match self.peek() {
            Some(b'"') => out.scalar(Scalar::String(self.string()?)),
            Some(b'-' | b'0'..=b'9') => out.scalar(Scalar::Number(self.number()?)),
            Some(b'[') => {
                self.pos += 1;
                let mut array = out.array()?;
                self.ws();
                if !self.take(b']') {
                    loop {
                        self.ws();
                        let start = self.pos as u32;
                        let v = self.value(out, depth + 1)?;
                        out.append(&mut array, v, (start, self.pos as u32))?;
                        self.ws();
                        if self.take(b']') {
                            break;
                        }
                        if !self.take(b',') {
                            return Err("Expected array delimiter");
                        }
                    }
                }
                out.finish_array(array)
            }
            Some(b'{') => {
                self.pos += 1;
                let obj = out.object()?;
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
                        let v = self.value(out, depth + 1)?;
                        out.property(&obj, key, v, (start, self.pos as u32))?;
                        self.ws();
                        if self.take(b'}') {
                            break;
                        }
                        if !self.take(b',') {
                            return Err("Expected object delimiter");
                        }
                    }
                }
                Ok(obj)
            }
            _ => {
                for (keyword, v) in [
                    ("null", Scalar::Null),
                    ("true", Scalar::Bool(true)),
                    ("false", Scalar::Bool(false)),
                ] {
                    if self.src.as_bytes()[self.pos..].starts_with(keyword.as_bytes()) {
                        self.pos += keyword.len();
                        return out.scalar(v);
                    }
                }
                Err("Expected a JSON value")
            }
        }
    }

    fn parse<B: Builder>(&mut self, out: &mut B) -> Result<B::Value, String> {
        let value = self
            .value(out, 0)
            .map_err(|e| format!("SyntaxError: {e} at byte {}", self.pos))?;
        self.ws();
        if self.pos != self.src.len() {
            return Err(format!("SyntaxError: Unexpected data at byte {}", self.pos));
        }
        Ok(value)
    }
}

pub fn json_parse_str(rt: &mut JsRuntime, src: &str) -> ResultVal {
    read(rt, src, &Wide::default(), None)
}

fn read(rt: &mut JsRuntime, src: &str, wide: &Wide, trace: Option<&mut Records>) -> ResultVal {
    read_with_limits(rt, src, wide, trace, MAX_SIZE, MAX_VALUES)
}

fn read_with_limits(
    rt: &mut JsRuntime,
    src: &str,
    wide: &Wide,
    trace: Option<&mut Records>,
    max_size: usize,
    max_values: usize,
) -> ResultVal {
    if src.len() > max_size {
        return Err(rt.throw_str("RangeError: JSON size limit exceeded"));
    }
    let mut input = Reader {
        src,
        pos: 0,
        budget: max_values,
        wide,
    };
    input
        .parse(&mut Heap { rt, trace })
        .map_err(|e| rt.throw_str(e))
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
    if len > MAX_VALUES {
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

const CTRL_ESCAPES: [&str; 32] = [
    "\\u0000", "\\u0001", "\\u0002", "\\u0003", "\\u0004", "\\u0005", "\\u0006", "\\u0007",
    "\\b", "\\t", "\\n", "\\u000b", "\\f", "\\r", "\\u000e", "\\u000f", "\\u0010", "\\u0011",
    "\\u0012", "\\u0013", "\\u0014", "\\u0015", "\\u0016", "\\u0017", "\\u0018", "\\u0019",
    "\\u001a", "\\u001b", "\\u001c", "\\u001d", "\\u001e", "\\u001f",
];

#[inline]
fn escape_json_ascii(out: &mut String, b: u8) {
    let esc = match b {
        b'"' => "\\\"",
        b'\\' => "\\\\",
        0..=31 => CTRL_ESCAPES[b as usize],
        _ => return,
    };
    out.push_str(esc);
}

#[inline]
fn quote(out: &mut String, s: &str) {
    if s.is_empty() {
        out.push_str("\"\"");
        return;
    }
    quote_nonempty(out, s);
}

fn quote_nonempty(out: &mut String, s: &str) {
    let bytes = s.as_bytes();
    out.reserve(bytes.len() + 2);
    out.push('"');
    let mut pos = 0usize;
    while pos < bytes.len() {
        let next = scan_json_string(bytes, pos);
        if next > pos {
            out.push_str(&s[pos..next]);
        }
        if next >= bytes.len() {
            break;
        }
        escape_json_ascii(out, bytes[next]);
        pos = next + 1;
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
        budget: MAX_VALUES,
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
        let hw_backend = js_kernels::active_scanner_backend();
        let remaining = bytes.len().saturating_sub(start);
        let expected_backend =
            js_kernels::select_scanner_backend(remaining, js_kernels::has_simd_scanners());
        let expected = scan_json_string_scalar(bytes, start);
        let dispatched = scan_json_string(bytes, start);
        let (direct, actual_backend) = match js_kernels::try_scan_json_string(bytes, start) {
            Some(pos) => (pos, hw_backend),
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
            assert_eq!(js_kernels::try_scan_json_ws_prefix(&[b' '; 96]), None);
        } else if js_kernels::has_simd_scanners() {
            let expected_hw = if js_kernels::has_avx2() {
                KernelBackend::Avx2
            } else {
                KernelBackend::Neon
            };
            let min_len = js_kernels::scanner_simd_min_len();
            assert_eq!(js_kernels::active_scanner_backend(), expected_hw);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 0), Some(96));
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 96 - min_len), Some(96));
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 96 - (min_len - 1)), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 96), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 97), None);
            assert_eq!(js_kernels::try_scan_json_ws_prefix(&[b' '; 96]), Some(96));
            assert_eq!(js_kernels::try_scan_json_ws_prefix(&[b' '; 96][..min_len - 1]), None);
        } else {
            assert_eq!(js_kernels::active_scanner_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 0), None);
            assert_eq!(js_kernels::try_scan_json_string(&buf96, 17), None);
            assert_eq!(js_kernels::try_scan_json_ws_prefix(&[b' '; 96]), None);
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

    /// Reference pre-A2 character-by-character JSON string quoting.
    fn quote_ref(out: &mut String, s: &str) {
        out.push('"');
        for c in s.chars() {
            quoted_char(out, c);
        }
        out.push('"');
    }

    /// Reference pre-A3 byte-by-byte JSON whitespace skipping.
    fn scan_json_ws_old_ref(bytes: &[u8], mut pos: usize) -> usize {
        while matches!(bytes.get(pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            pos += 1;
        }
        pos
    }

    /// Reference pre-A3 `Reader::string` (re-scanning byte-by-byte after first escape).
    fn reader_string_old_ref(reader: &mut Reader<'_>) -> Result<JsString, &'static str> {
        if reader.peek() != Some(b'"') {
            return Err("Expected a JSON string");
        }
        let start = reader.pos + 1;
        let bytes = reader.src.as_bytes();
        let i = scan_json_string(bytes, start);
        if bytes.get(i) == Some(&b'"') {
            reader.pos = i + 1;
            return Ok(reader.wide.slice(reader.src, start, i));
        }
        let mut units = Vec::new();
        reader.pos = start;
        let mut text = String::new();
        loop {
            let begin = reader.pos;
            while reader
                .peek()
                .is_some_and(|c| c >= 32 && c != b'"' && c != b'\\')
            {
                reader.pos += 1;
            }
            reader
                .wide
                .append(reader.src, begin, reader.pos, &mut units, &mut text);
            if reader.take(b'"') {
                return Ok(JsString::finish_literal(units, text));
            }
            if !reader.take(b'\\') {
                return Err("Control character or unterminated string");
            }
            let b = reader.peek().ok_or("Incomplete escape")?;
            reader.pos += 1;
            match b {
                b'"' | b'\\' | b'/' => text.push(b as char),
                b'n' => text.push('\n'),
                b'r' => text.push('\r'),
                b't' => text.push('\t'),
                b'b' => text.push('\u{8}'),
                b'f' => text.push('\u{c}'),
                b'u' => {
                    let mut scalar = reader.hex()?;
                    if (0xD800..=0xDBFF).contains(&scalar)
                        && reader.src.as_bytes()[reader.pos..].starts_with(b"\\u")
                    {
                        let saved = reader.pos;
                        reader.pos += 2;
                        let low = reader.hex()?;
                        if (0xDC00..=0xDFFF).contains(&low) {
                            scalar = 0x10000 + ((scalar - 0xD800) << 10) + (low - 0xDC00);
                        } else {
                            reader.pos = saved;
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

    fn check_json_ws_scan(bytes: &[u8], start: usize, label: &str, seed: Option<u64>) {
        let mode = build_mode();
        let hw_backend = js_kernels::active_scanner_backend();
        let expected = scan_json_ws_old_ref(bytes, start);
        let scalar = scan_json_ws_scalar(bytes, start);
        let dispatched = scan_json_ws(bytes, start);
        let slice = bytes.get(start..).unwrap_or(&[]);
        let expected_direct_be =
            js_kernels::select_scanner_backend(slice.len(), js_kernels::has_simd_scanners());
        let (direct, actual_be) = match js_kernels::try_scan_json_ws_prefix(slice) {
            Some(n) => (scan_json_ws_scalar(bytes, start + n), hw_backend),
            None => (scan_json_ws_scalar(bytes, start), KernelBackend::Portable),
        };
        assert_eq!(
            actual_be, expected_direct_be,
            "json_ws backend mismatch ({label}) seed={seed:?} mode={mode} start={start} len={}",
            bytes.len()
        );
        assert_eq!(
            scalar, expected,
            "json_ws scalar mismatch ({label}) seed={seed:?} mode={mode} start={start} len={} input={bytes:02x?}",
            bytes.len()
        );
        assert_eq!(
            dispatched, expected,
            "json_ws dispatcher mismatch ({label}) seed={seed:?} mode={mode} backend={actual_be:?} start={start} len={} input={bytes:02x?}",
            bytes.len()
        );
        assert_eq!(
            direct, expected,
            "json_ws direct kernel mismatch ({label}) seed={seed:?} mode={mode} backend={actual_be:?} start={start} len={} input={bytes:02x?}",
            bytes.len()
        );
    }

    #[test]
    fn a2_quote_and_stringify_match_reference_on_all_escapes_utf8_and_surrogates() {
        let check_quote = |s: &str| {
            let mut expected = String::new();
            let mut actual = String::new();
            quote_ref(&mut expected, s);
            quote(&mut actual, s);
            assert_eq!(actual, expected, "quote mismatch for input={s:?}");
        };

        // Empty, clean, slash, U+2028/U+2029, and every single ASCII code point 0x00..=0x7F.
        check_quote("");
        check_quote("/");
        check_quote("a/b/c\u{2028}\u{2029}é€😀");
        for code in 0u8..=127 {
            let ch = code as char;
            check_quote(&ch.to_string());
        }

        // Single special character at every position 0..=64 inside a 96-byte clean buffer.
        for pos in 0..=64usize {
            for special in [
                '\0', '\x01', '\x07', '\x08', '\t', '\n', '\x0b', '\x0c', '\r', '\x0e', '\x1f',
                '"', '\\', '/',
            ] {
                let mut s = String::with_capacity(97);
                for _ in 0..pos {
                    s.push('a');
                }
                s.push(special);
                for _ in (pos + 1)..96 {
                    s.push('b');
                }
                check_quote(&s);
            }
        }

        // UTF-8 multi-byte characters and escapes straddling 15/16/31/32/63/64 boundaries.
        for pad in [0usize, 14, 15, 16, 17, 30, 31, 32, 33, 62, 63, 64, 65] {
            let clean = format!("{}é€😀\u{2028}\u{2029}{}", "a".repeat(pad), "z".repeat(pad));
            check_quote(&clean);
            let with_esc = format!(
                "{}é\"\\/\n\r\t\x08\x0c\x00\x1f€😀{}",
                "a".repeat(pad),
                "z".repeat(pad)
            );
            check_quote(&with_esc);
        }

        // Dense escapes and seeded deterministic random valid UTF-8 strings.
        check_quote(&"\"\\\n\r\t\x08\x0c\x00\x1f/".repeat(25));
        let mut rng = XorShift64::new(0xA2A2_5678_9ABC_DEF1);
        for _ in 0..500 {
            let len = rng.next_usize(160);
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                let r = rng.next_u8();
                match r {
                    0..=160 => s.push((0x20 + (r % 95)) as char),
                    161..=190 => s.push((r & 0x1f) as char),
                    191..=205 => s.push('"'),
                    206..=220 => s.push('\\'),
                    221..=230 => s.push('/'),
                    231..=240 => s.push('é'),
                    241..=248 => s.push('€'),
                    249..=252 => s.push('😀'),
                    253 => s.push('\u{2028}'),
                    _ => s.push('\u{2029}'),
                }
            }
            check_quote(&s);
        }

        // End-to-end JS `JSON.stringify`: keys & values with C0, `"`, `\`, `/`, U+2028/U+2029,
        // UTF-8 at boundaries, valid surrogate pairs, and unpaired lone surrogates.
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/a2-stringify").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let script = r#"
            const pad35 = "a".repeat(35);
            const c0 = Array.from({length: 32}, (_, i) => String.fromCharCode(i)).join("");
            const obj = {
                "": "",
                ["k\"" + pad35 + "\\/\n\u0000\u001f€😀"]: pad35 + "\"\\/\b\f\n\r\t\u2028\u2029" + c0,
                ["loneKey_\uD800_\uDFFF"]: "loneVal_\uD800_\uDFFF_" + pad35 + "_\uD83D\uDE00",
                ["pair_" + pad35]: "\uD83D\uDE00" + pad35 + "\uD83D\uDE00"
            };
            const s = JSON.stringify(obj);
            const round = JSON.parse(s);
            [
                s.includes("\\u0000") && s.includes("\\u001f") && s.includes("\\b\\f\\n\\r\\t"),
                s.includes("\\ud800") && s.includes("\\udfff"),
                JSON.stringify("a/b/" + pad35 + "/c") === "\"a/b/" + pad35 + "/c\"",
                round[""] === "",
                round["loneKey_\uD800_\uDFFF"] === obj["loneKey_\uD800_\uDFFF"],
                round["pair_" + pad35] === obj["pair_" + pad35],
                round["k\"" + pad35 + "\\/\n\u0000\u001f€😀"] === obj["k\"" + pad35 + "\\/\n\u0000\u001f€😀"]
            ].join("|");
        "#;
        let out = rt.eval_script(script).expect("A2 JSON.stringify test");
        assert_eq!(rt.val_to_string(&out), "true|true|true|true|true|true|true");
    }

    #[test]
    fn a3_json_ws_scanner_all_256_bytes_lengths_0_to_96_offsets_and_seeded_random() {
        // 1. All 256 byte values at every position 0..=64 inside a 96-byte buffer.
        let mut buf = [b' '; 96];
        for start in [0usize, 1, 7, 15, 16, 31] {
            // Put non-whitespace bytes strictly before `start` — must be ignored!
            buf[..start].fill(b'X');
            buf[start..].fill(b' ');
            for pos in 0..=64usize {
                for b in 0u8..=255 {
                    let prev = buf[pos];
                    buf[pos] = b;
                    check_json_ws_scan(&buf, start, "ws-all256", None);
                    // Explicitly confirm JS-only VT (0x0B) and FF (0x0C) are NEVER skipped.
                    if pos >= start && (b == 0x0b || b == 0x0c) {
                        assert_eq!(scan_json_ws(&buf, start), pos);
                    }
                    buf[pos] = prev;
                }
            }
        }

        // 2. Lengths 0..=96 x start offsets 0..=31 + start == len + start > len + boundaries.
        for len in 0..=96usize {
            let mut all_ws = vec![b' '; len];
            for (idx, b) in all_ws.iter_mut().enumerate() {
                *b = [b' ', b'\t', b'\n', b'\r'][idx & 3];
            }
            for start in 0..=31usize {
                check_json_ws_scan(&all_ws, start, "ws-all-valid", None);
            }
            check_json_ws_scan(&all_ws, len, "ws-start-eq-len", None);
            check_json_ws_scan(&all_ws, len + 1, "ws-start-gt-len", None);

            // Stop bytes strictly before `start`, valid WS from `start..len`.
            for start in 1..=31usize.min(len) {
                let mut mixed = all_ws.clone();
                mixed[..start].fill(b'{');
                check_json_ws_scan(&mixed, start, "ws-stop-before-start", None);
            }

            // Invalid whitespace stops (VT, FF, NBSP lead, BOM lead, NUL, quote) at boundaries.
            for &stop_b in &[0x00u8, 0x0b, 0x0c, 0xa0, 0xc2, 0xef, b'"', b'{'] {
                for pos in [0usize, 1, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64, 65, len.saturating_sub(1)] {
                    if pos < len {
                        let mut b = all_ws.clone();
                        b[pos] = stop_b;
                        check_json_ws_scan(&b, 0, "ws-boundary-stop", None);
                        if pos >= 1 {
                            check_json_ws_scan(&b, 1, "ws-boundary-stop-s1", None);
                        }
                    }
                }
            }
        }

        // 3. Seeded deterministic random differential (2,000 cases).
        const SEED: u64 = 0xA3A3_1357_2468_ACE1;
        let mut rng = XorShift64::new(SEED);
        for case_idx in 0..2000usize {
            let len = rng.next_usize(161);
            let start = if len == 0 { 0 } else { rng.next_usize(len + 2) };
            let mut b = vec![0u8; len];
            for (idx, slot) in b.iter_mut().enumerate() {
                let r = rng.next_u8();
                *slot = match case_idx % 3 {
                    0 => r,
                    1 => {
                        if r < 240 {
                            [b' ', b'\t', b'\n', b'\r'][(r as usize) & 3]
                        } else {
                            [0x0b, 0x0c, 0x00, 0xa0, b'"', b'{', b'1', 0xef][(r as usize) & 7]
                        }
                    }
                    _ => {
                        if idx < start {
                            b'{'
                        } else if r < 245 {
                            [b' ', b'\t', b'\n', b'\r'][(r as usize) & 3]
                        } else {
                            r
                        }
                    }
                };
            }
            check_json_ws_scan(&b, start, &format!("ws-rand-{case_idx}"), Some(SEED));
        }
    }

    #[test]
    fn a3_json_parse_escaped_strings_ws_errors_surrogates_and_reviver_source() {
        // 1. Direct `Reader::string` differential vs pre-A3 `reader_string_old_ref`
        //    (checking result AND exact final `reader.pos` on both Ok and Err!).
        let wide_empty = Wide::default();
        let mut test_inputs: Vec<String> = vec![
            "\"\"".into(),
            "\"\\n\"".into(),
            "\"abc\\".into(),
            "\"abc\\q\"".into(),
            "\"abc\\u12\"".into(),
            "\"abc\\uZZZZ\"".into(),
            "\"abc\\uD800\\uZZZZ\"".into(),
            "\"abc\\uD800\\u0041\"".into(),
            "\"abc\\uD83D\\uDE00\"".into(),
            "\"abc\x00def\"".into(),
            "\"abc\\ndef\x1fghi\"".into(),
            "\"unterminated".into(),
            "\"unterminated\\nafter".into(),
        ];
        for pad in [0usize, 1, 15, 16, 17, 31, 32, 33, 47, 63, 64, 65, 96] {
            let a = "a".repeat(pad);
            let b = "b".repeat(pad);
            let c = "c".repeat(pad);
            test_inputs.push(format!("\"{a}\\n{b}\\\"{c}\\\\end\""));
            test_inputs.push(format!("\"{a}é€😀\\u0041{b}\\uD83D\\uDE00{c}\\uD800\""));
            test_inputs.push(format!("\"{a}\\t{b}\\b\\f\\r\\/{c}\""));
            test_inputs.push(format!("\"{a}\\"));
            test_inputs.push(format!("\"{a}\\n{b}\x07{c}\""));
        }
        for src in &test_inputs {
            let mut r_old = Reader {
                wide: &wide_empty,
                src,
                pos: 0,
                budget: 10_000,
            };
            let mut r_new = Reader {
                wide: &wide_empty,
                src,
                pos: 0,
                budget: 10_000,
            };
            let out_old = reader_string_old_ref(&mut r_old);
            let out_new = r_new.string();
            assert_eq!(out_new, out_old, "Reader::string result mismatch on {src:?}");
            assert_eq!(r_new.pos, r_old.pos, "Reader::string pos mismatch on {src:?}");
        }

        // 2. End-to-end JS `JSON.parse`: invalid WS (VT, FF, NBSP, BOM, U+2028/U+2029),
        //    truncated `\`, C0, U+FFFD, lone surrogates in `Wide` input, and `context.source`.
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/a3-parse").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let script = r#"
            const pad40 = " ".repeat(40);
            const badWs = ["\x0b", "\x0c", "\u00A0", "\uFEFF", "\u2028", "\u2029"];
            let allBadRejected = true;
            for (const w of badWs) {
                for (const s of [
                    w + "1",
                    pad40 + w + "1",
                    "{\"a\":" + pad40 + w + "1}",
                    "1" + pad40 + w
                ]) {
                    try { JSON.parse(s); allBadRejected = false; } catch (_) {}
                }
            }

            // Truncated backslash and C0 inside escaped string must throw SyntaxError
            let badStringsRejected = true;
            for (const s of [
                '"' + "a".repeat(45) + '\\',
                '"' + "a".repeat(45) + '\\n' + "b".repeat(45) + '\x00"',
                '"' + "a".repeat(45) + '\\uD800\\u00"'
            ]) {
                try { JSON.parse(s); badStringsRejected = false; } catch (_) {}
            }

            // U+FFFD and unpaired lone surrogates (both before and after escape across 32B boundaries)
            const a40 = "a".repeat(40);
            const b40 = "b".repeat(40);
            const rawSurr = '"' + a40 + '\uD800\uFFFD' + '\\n' + b40 + '\uDFFF\\uD83D\\uDE00"';
            const parsedSurr = JSON.parse(rawSurr);
            const surrOk =
                parsedSurr.charCodeAt(40) === 0xD800 &&
                parsedSurr.charCodeAt(41) === 0xFFFD &&
                parsedSurr.charCodeAt(42) === 0x0A &&
                parsedSurr.charCodeAt(83) === 0xDFFF &&
                parsedSurr.codePointAt(84) === 0x1F600;

            // Pretty-printed JSON with >40-byte whitespace runs + reviver context.source
            const pretty =
                pad40 + "{\n" + pad40 +
                '"num":' + pad40 + "1e1,\n" + pad40 +
                '"esc":' + pad40 + '"' + a40 + '\\n' + b40 + '",\n' + pad40 +
                '"plain":' + pad40 + '"' + a40 + '"\n' + pad40 + "}" + pad40;
            const seenSources = {};
            JSON.parse(pretty, (k, v, ctx) => {
                if (k && ctx && "source" in ctx) seenSources[k] = ctx.source;
                return v;
            });
            const reviverOk =
                seenSources.num === "1e1" &&
                seenSources.esc === '"' + a40 + '\\n' + b40 + '"' &&
                seenSources.plain === '"' + a40 + '"';

            [allBadRejected, badStringsRejected, surrOk, reviverOk].join("|");
        "#;
        let out = rt.eval_script(script).expect("A3 JSON.parse test");
        assert_eq!(rt.val_to_string(&out), "true|true|true|true");
    }

    #[test]
    fn json_parse_handles_over_one_million_values_and_preserves_guards() {
        assert_eq!(MAX_SIZE, 256 * 1024 * 1024);
        assert_eq!(MAX_VALUES, 16_000_000);

        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/json-limits").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());

        // Build a >1M-value payload (~1,050,003 JSON values, exceeding the legacy 1M cap).
        const COUNT: usize = 1_050_000;
        let mut payload = String::with_capacity(COUNT * 2 + 64);
        payload.push_str(r#"{"count":1050000,"items":["#);
        for i in 0..COUNT {
            if i > 0 {
                payload.push(',');
            }
            payload.push(char::from(b'0' + (i % 10) as u8));
        }
        payload.push_str("]}");

        let parsed = json_parse_str(&mut rt, &payload)
            .expect("JSON payload with >1M values must parse cleanly");
        rt.set_global("__bigJson", parsed);
        let check = rt
            .eval_script(
                "__bigJson.count === 1050000 && __bigJson.items.length === 1050000 && __bigJson.items[0] === 0 && __bigJson.items[1049999] === 9",
            )
            .expect("big JSON verification");
        assert_eq!(rt.val_to_string(&check), "true");

        // Verify size, value-budget, and nesting-depth guards keep their exact error types/messages.
        let size_err = read_with_limits(&mut rt, "[1,2,3,4,5]", &Wide::default(), None, 4, 100)
            .expect_err("size cap must trigger RangeError");
        assert_eq!(
            rt.val_to_string(&size_err),
            "RangeError: JSON size limit exceeded"
        );

        let value_err = read_with_limits(&mut rt, "[1,2,3,4,5]", &Wide::default(), None, 1024, 3)
            .expect_err("value budget cap must trigger SyntaxError");
        assert!(
            rt.val_to_string(&value_err)
                .starts_with("SyntaxError: JSON value limit exceeded"),
            "unexpected value limit error: {}",
            rt.val_to_string(&value_err)
        );

        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 2), "]".repeat(MAX_DEPTH + 2));
        let depth_err = json_parse_str(&mut rt, &deep)
            .expect_err("nesting past MAX_DEPTH must trigger SyntaxError");
        assert!(
            rt.val_to_string(&depth_err)
                .starts_with("SyntaxError: JSON nesting limit exceeded"),
            "unexpected depth limit error: {}",
            rt.val_to_string(&depth_err)
        );
    }

    #[test]
    #[ignore = "§7.4 A2 JSON.stringify escaping AB/BA microbenchmark; run with --release -- --ignored --nocapture --test-threads=1"]
    fn bench_a2_json_stringify_escaping() {
        use std::hint::black_box;
        use std::time::Instant;

        fn stats(mut xs: Vec<f64>) -> (f64, f64) {
            xs.sort_by(|a, b| a.total_cmp(b));
            let n = xs.len();
            (xs[n / 2], xs[(3 * n) / 4] - xs[n / 4])
        }

        const PAIRS: usize = 11;
        println!(
            "A2 JSON.stringify quote benchmark (mode={}, backend={:?})",
            build_mode(),
            js_kernels::active_scanner_backend()
        );

        let inputs: Vec<(&str, String)> = vec![
            ("empty_0B", String::new()),
            ("clean_16B", "a".repeat(16)),
            ("clean_31B", "a".repeat(31)),
            ("clean_32B", "a".repeat(32)),
            ("clean_33B", "a".repeat(33)),
            ("clean_256B", "a".repeat(256)),
            ("clean_4096B", "a".repeat(4096)),
            ("clean_65536B", "a".repeat(65536)),
            ("rare_4096B", format!("{}\n{}", "a".repeat(2047), "b".repeat(2048))),
            ("dense_256B", "ab\"\\c\n\t\x01".repeat(32)),
            ("utf8_4096B", "hello мир € 😀 ".repeat(220)),
        ];

        for (label, s) in &inputs {
            let mut e_old = String::new();
            let mut e_new = String::new();
            quote_ref(&mut e_old, s);
            quote(&mut e_new, s);
            assert_eq!(e_old, e_new, "A2 bench equivalence check failed for {label}");

            let iters = (300_000usize / (s.len().max(16) / 16)).clamp(100, 100_000);
            let mut out = String::with_capacity(s.len() * 2 + 16);
            for _ in 0..32 {
                out.clear();
                quote_ref(&mut out, black_box(s));
                black_box(out.len());
                out.clear();
                quote(&mut out, black_box(s));
                black_box(out.len());
            }
            let mut t_old = Vec::with_capacity(PAIRS);
            let mut t_new = Vec::with_capacity(PAIRS);
            for p in 0..PAIRS {
                let run_old = |buf: &mut String| {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        buf.clear();
                        quote_ref(buf, black_box(s));
                        acc ^= buf.len();
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = |buf: &mut String| {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        buf.clear();
                        quote(buf, black_box(s));
                        acc ^= buf.len();
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    t_old.push(run_old(&mut out));
                    t_new.push(run_new(&mut out));
                } else {
                    t_new.push(run_new(&mut out));
                    t_old.push(run_old(&mut out));
                }
            }
            let (m_old, i_old) = stats(t_old);
            let (m_new, i_new) = stats(t_new);
            println!(
                "  quote {label:14}: old={m_old:8.1}ns (IQR {i_old:5.1}) | new={m_new:8.1}ns (IQR {i_new:5.1}) | speedup={:.2}x",
                m_old / m_new.max(0.01)
            );
        }

        // JS-visible JSON.stringify timing
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/a2-bench").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let setup = r#"
            var payloadClean = Array.from({length: 200}, (_, i) => ({
                id: i,
                title: "clean_ascii_payload_text_segment_" + "x".repeat(120) + "_" + i,
                tag: "category_" + i
            }));
            var payloadEsc = Array.from({length: 200}, (_, i) => ({
                id: i,
                body: "line1 \"quoted\" \\ path\n" + "y".repeat(100) + "\tend\t" + i
            }));
        "#;
        rt.eval_script(setup).unwrap();
        for (name, expr) in [
            ("stringify_clean", "JSON.stringify(payloadClean).length"),
            ("stringify_escaped", "JSON.stringify(payloadEsc).length"),
        ] {
            let parsed = crate::parser::parse_script(expr).unwrap();
            let v0 = rt.eval_parsed(&parsed, 10_000_000).unwrap();
            let expected = rt.val_to_string(&v0);
            let mut times = Vec::with_capacity(PAIRS);
            for _ in 0..PAIRS {
                let t0 = Instant::now();
                for _ in 0..20 {
                    let v = rt.eval_parsed(&parsed, 10_000_000).unwrap();
                    black_box(v);
                }
                times.push(t0.elapsed().as_micros() as f64 / 20.0);
            }
            let (med, iqr) = stats(times);
            println!("  js {name:18}: median={med:8.1}us (IQR {iqr:5.1}us, out_len={expected})");
        }
    }

    #[test]
    #[ignore = "§7.4 A3 JSON.parse strings & ws AB/BA microbenchmark; run with --release -- --ignored --nocapture --test-threads=1"]
    fn bench_a3_json_parse_strings_and_ws() {
        use std::hint::black_box;
        use std::time::Instant;

        fn stats(mut xs: Vec<f64>) -> (f64, f64) {
            xs.sort_by(|a, b| a.total_cmp(b));
            let n = xs.len();
            (xs[n / 2], xs[(3 * n) / 4] - xs[n / 4])
        }

        const PAIRS: usize = 11;
        println!(
            "A3 JSON.parse strings & ws benchmark (mode={}, backend={:?})",
            build_mode(),
            js_kernels::active_scanner_backend()
        );

        // 1. Reader::ws variants: old byte loop vs scalar bitmask vs lead16+AVX2
        let ws_cases: Vec<(&str, Vec<u8>)> = vec![
            ("compact_0ws", format!("\"{}\"", "a".repeat(64)).into_bytes()),
            ("single_1ws", format!(" \"{}\"", "a".repeat(64)).into_bytes()),
            ("pretty_5ws", format!("\n    \"{}\"", "a".repeat(64)).into_bytes()),
            ("indent_16ws", format!("\n{}\"{}\"", " ".repeat(15), "a".repeat(64)).into_bytes()),
            ("indent_32ws", format!("{}\"{}\"", " ".repeat(32), "a".repeat(64)).into_bytes()),
            ("indent_64ws", format!("{}\"{}\"", " ".repeat(64), "a".repeat(64)).into_bytes()),
            ("indent_4096ws", format!("{}\"{}\"", " ".repeat(4096), "a".repeat(64)).into_bytes()),
        ];
        for (label, bytes) in &ws_cases {
            let expected = scan_json_ws_old_ref(bytes, 0);
            assert_eq!(scan_json_ws_scalar(bytes, 0), expected);
            assert_eq!(scan_json_ws(bytes, 0), expected);
            let iters = (400_000usize / (bytes.len().max(16) / 16)).clamp(200, 200_000);
            let mut t_old = Vec::with_capacity(PAIRS);
            let mut t_scl = Vec::with_capacity(PAIRS);
            let mut t_new = Vec::with_capacity(PAIRS);
            for p in 0..PAIRS {
                let run_old = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        acc ^= scan_json_ws_old_ref(black_box(bytes), 0);
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_scl = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        let b = black_box(bytes);
                        let p = match b.first() {
                            Some(&c) if is_json_ws(c) => scan_json_ws_scalar(b, 1),
                            _ => 0,
                        };
                        acc ^= p;
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        let b = black_box(bytes);
                        let p = match b.first() {
                            Some(&c) if is_json_ws(c) => scan_json_ws(b, 1),
                            _ => 0,
                        };
                        acc ^= p;
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    t_old.push(run_old());
                    t_scl.push(run_scl());
                    t_new.push(run_new());
                } else {
                    t_new.push(run_new());
                    t_scl.push(run_scl());
                    t_old.push(run_old());
                }
            }
            let (m_old, i_old) = stats(t_old);
            let (m_scl, i_scl) = stats(t_scl);
            let (m_new, i_new) = stats(t_new);
            println!(
                "  ws {label:14}: old={m_old:7.1}ns ({i_old:4.1}) | scalar={m_scl:7.1}ns ({i_scl:4.1}) | disp={m_new:7.1}ns ({i_new:4.1}) | speedup={:.2}x",
                m_old / m_new.max(0.01)
            );
        }

        // 2. Reader::string escaped strings: old re-scanning vs new prefix-reusing + scan_json_string
        let wide = Wide::default();
        let str_cases: Vec<(&str, String)> = vec![
            ("esc_short_16B", "\"hello\\nworld1234\"".into()),
            ("esc_mid_256B", format!("\"{}\\n{}\\\"{}\"", "a".repeat(120), "b".repeat(80), "c".repeat(50))),
            ("esc_long_4096B", format!("\"{}\\n{}\\\"{}\"", "a".repeat(2000), "b".repeat(1000), "c".repeat(1090))),
            ("esc_many_4096B", format!("\"{}\"", format!("{}\\n", "x".repeat(60)).repeat(64))),
        ];
        for (label, src) in &str_cases {
            let mut r0 = Reader { wide: &wide, src, pos: 0, budget: 100 };
            let mut r1 = Reader { wide: &wide, src, pos: 0, budget: 100 };
            assert_eq!(reader_string_old_ref(&mut r0), r1.string());
            let iters = (120_000usize / (src.len().max(16) / 16)).clamp(100, 50_000);
            let mut t_old = Vec::with_capacity(PAIRS);
            let mut t_new = Vec::with_capacity(PAIRS);
            for p in 0..PAIRS {
                let run_old = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        let mut r = Reader { wide: &wide, src: black_box(src), pos: 0, budget: 100 };
                        acc ^= reader_string_old_ref(&mut r).unwrap().len();
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        let mut r = Reader { wide: &wide, src: black_box(src), pos: 0, budget: 100 };
                        acc ^= r.string().unwrap().len();
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    t_old.push(run_old());
                    t_new.push(run_new());
                } else {
                    t_new.push(run_new());
                    t_old.push(run_old());
                }
            }
            let (m_old, i_old) = stats(t_old);
            let (m_new, i_new) = stats(t_new);
            println!(
                "  str {label:14}: old={m_old:8.1}ns (IQR {i_old:5.1}) | new={m_new:8.1}ns (IQR {i_new:5.1}) | speedup={:.2}x",
                m_old / m_new.max(0.01)
            );
        }

        // 3. JS-visible JSON.parse (compact, pretty-printed, and escaped strings)
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/a3-bench").unwrap();
        let mut rt = JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let setup = r#"
            var compactJson = JSON.stringify(Array.from({length: 200}, (_, i) => ({
                id: i, name: "item_" + "a".repeat(80) + "_" + i, ok: true
            })));
            var prettyJson = JSON.stringify(Array.from({length: 200}, (_, i) => ({
                id: i, name: "item_" + "a".repeat(80) + "_" + i, ok: true
            })), null, 4);
            var escapedJson = JSON.stringify(Array.from({length: 200}, (_, i) => ({
                id: i, text: "a".repeat(120) + "\n" + "b".repeat(80) + "\"quote\\" + i
            })));
        "#;
        rt.eval_script(setup).unwrap();
        for (name, expr) in [
            ("parse_compact", "JSON.parse(compactJson).length"),
            ("parse_pretty", "JSON.parse(prettyJson).length"),
            ("parse_escaped", "JSON.parse(escapedJson).length"),
        ] {
            let parsed = crate::parser::parse_script(expr).unwrap();
            let v0 = rt.eval_parsed(&parsed, 10_000_000).unwrap();
            let expected = rt.val_to_string(&v0);
            let mut times = Vec::with_capacity(PAIRS);
            for _ in 0..PAIRS {
                let t0 = Instant::now();
                for _ in 0..20 {
                    let v = rt.eval_parsed(&parsed, 10_000_000).unwrap();
                    black_box(v);
                }
                times.push(t0.elapsed().as_micros() as f64 / 20.0);
            }
            let (med, iqr) = stats(times);
            println!("  js {name:18}: median={med:8.1}us (IQR {iqr:5.1}us, items={expected})");
        }
    }
}
