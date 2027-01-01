//! Pure-Rust JavaScript Debugger, Breakpoints, Call Stack/Scope Inspector,
//! and Source Map v3 VLQ decoder for `ferrum_js` (`APP-11` / `P0-05`).
//!
//! Designed for zero overhead when disabled: `JsRuntime::exec_stmt` checks the
//! single boolean `self.debugger.enabled` before calling into this module.

use crate::ast::{
    ArrayElem, BindingPattern, JsExpr, JsStmt, PropDef, PropKey, ScriptOrigin, NO_POS,
};
use crate::value::{EnvId, JsFunction, JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use std::collections::BTreeMap;
use std::sync::Arc;

const MAX_LOADED_SOURCES: usize = 64;
const MAX_SOURCE_BYTES: usize = 512 * 1024;
const MAX_STACK_FRAMES: usize = 32;
const MAX_SCOPES_PER_FRAME: usize = 8;
const MAX_BINDINGS_PER_SCOPE: usize = 48;
const MAX_VALUE_CHARS: usize = 120;

// ---------------------------------------------------------------------------
// Base64 VLQ & Source Map v3
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes a Base64-VLQ segment string into signed 64-bit delta integers.
pub fn decode_vlq(input: &str) -> Result<Vec<i64>, String> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let Some(&ch) = bytes.get(i) else {
                return Err(String::from("Truncated Base64-VLQ sequence"));
            };
            i += 1;
            let digit = b64_val(ch)
                .ok_or_else(|| format!("Invalid Base64-VLQ character '{}'", ch as char))?;
            let continuation = (digit & 32) != 0;
            let chunk = (digit & 31) as u64;
            if shift >= 60 {
                return Err(String::from("Base64-VLQ value overflow"));
            }
            result |= chunk << shift;
            shift += 5;
            if !continuation {
                break;
            }
        }
        let negative = (result & 1) != 0;
        let mag = (result >> 1) as i64;
        let signed = if negative { -mag } else { mag };
        out.push(signed);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMapSegment {
    /// 0-based generated column.
    pub gen_col: u32,
    /// Index into `SourceMap::sources`.
    pub source_idx: u32,
    /// 0-based original line.
    pub orig_line: u32,
    /// 0-based original column.
    pub orig_col: u32,
    /// Optional index into `SourceMap::names`.
    pub name_idx: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedPosition {
    pub source: String,
    /// 1-based original line number.
    pub line: u32,
    /// 1-based original column number.
    pub column: u32,
    pub name: Option<String>,
    pub source_content: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SourceMap {
    pub version: u32,
    pub file: Option<String>,
    pub source_root: String,
    pub sources: Vec<String>,
    pub sources_content: Vec<Option<String>>,
    pub names: Vec<String>,
    segments: Vec<Vec<SourceMapSegment>>,
}

impl SourceMap {
    /// Parses a Source Map v3 JSON payload without external crates.
    pub fn parse(json: &str) -> Result<Self, String> {
        let root = JsonParser::parse(json)?;
        let JsonVal::Object(obj) = root else {
            return Err(String::from("Source map root must be a JSON object"));
        };
        let version = obj
            .get("version")
            .and_then(JsonVal::as_u32)
            .ok_or_else(|| String::from("Source map missing numeric 'version'"))?;
        if version != 3 {
            return Err(format!("Unsupported source map version {version} (expected 3)"));
        }
        let file = obj.get("file").and_then(JsonVal::as_str).map(str::to_owned);
        let source_root = obj
            .get("sourceRoot")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let sources = match obj.get("sources") {
            Some(JsonVal::Array(arr)) => arr
                .iter()
                .map(|v| v.as_str().unwrap_or("").to_owned())
                .collect::<Vec<_>>(),
            _ => return Err(String::from("Source map missing 'sources' array")),
        };
        let sources_content = match obj.get("sourcesContent") {
            Some(JsonVal::Array(arr)) => arr
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let names = match obj.get("names") {
            Some(JsonVal::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let mappings = obj
            .get("mappings")
            .and_then(JsonVal::as_str)
            .ok_or_else(|| String::from("Source map missing 'mappings' string"))?;

        let mut src_idx: i64 = 0;
        let mut orig_line: i64 = 0;
        let mut orig_col: i64 = 0;
        let mut name_idx: i64 = 0;
        let mut lines: Vec<Vec<SourceMapSegment>> = Vec::new();

        for line_str in mappings.split(';') {
            let mut gen_col: i64 = 0;
            let mut segs = Vec::new();
            if !line_str.is_empty() {
                for seg_str in line_str.split(',') {
                    if seg_str.is_empty() {
                        continue;
                    }
                    let fields = decode_vlq(seg_str)?;
                    match fields.len() {
                        1 => {
                            gen_col += fields[0];
                        }
                        4 | 5 => {
                            gen_col += fields[0];
                            src_idx += fields[1];
                            orig_line += fields[2];
                            orig_col += fields[3];
                            let n_opt = if fields.len() == 5 {
                                name_idx += fields[4];
                                if name_idx < 0 || (name_idx as usize) >= names.len() {
                                    return Err(String::from("Source map name index out of bounds"));
                                }
                                Some(name_idx as u32)
                            } else {
                                None
                            };
                            if gen_col < 0
                                || src_idx < 0
                                || orig_line < 0
                                || orig_col < 0
                                || (src_idx as usize) >= sources.len()
                            {
                                return Err(String::from("Source map segment index out of bounds"));
                            }
                            segs.push(SourceMapSegment {
                                gen_col: gen_col as u32,
                                source_idx: src_idx as u32,
                                orig_line: orig_line as u32,
                                orig_col: orig_col as u32,
                                name_idx: n_opt,
                            });
                        }
                        n => {
                            return Err(format!("Invalid source map segment field count {n}"));
                        }
                    }
                }
            }
            segs.sort_by_key(|s| s.gen_col);
            lines.push(segs);
        }

        Ok(Self {
            version,
            file,
            source_root,
            sources,
            sources_content,
            names,
            segments: lines,
        })
    }

    /// Maps a 1-based generated `(line, column)` to its original position.
    pub fn original_position_for(&self, gen_line: u32, gen_col: u32) -> Option<MappedPosition> {
        let line_idx = gen_line.checked_sub(1)? as usize;
        let col0 = gen_col.saturating_sub(1);
        let segs = self.segments.get(line_idx)?;
        if segs.is_empty() {
            return None;
        }
        let pos = segs.partition_point(|s| s.gen_col <= col0);
        let seg = segs.get(pos.checked_sub(1)?)?;
        let raw_src = self.sources.get(seg.source_idx as usize)?;
        let source = if self.source_root.is_empty() || raw_src.starts_with('/') || raw_src.contains("://") {
            raw_src.clone()
        } else {
            format!("{}{}", self.source_root, raw_src)
        };
        let name = seg.name_idx.and_then(|i| self.names.get(i as usize).cloned());
        let source_content = self
            .sources_content
            .get(seg.source_idx as usize)
            .cloned()
            .flatten();
        Some(MappedPosition {
            source,
            line: seg.orig_line + 1,
            column: seg.orig_col + 1,
            name,
            source_content,
        })
    }

    /// Maps an original source name and 1-based line number to the first generated `(line, column)`.
    pub fn generated_position_for(&self, source: &str, orig_line: u32) -> Option<(u32, u32)> {
        let target_line = orig_line.checked_sub(1)?;
        let src_idx = self.sources.iter().position(|s| {
            s == source || s.ends_with(source) || source.ends_with(s.as_str())
        })? as u32;
        for (gen_line_0, segs) in self.segments.iter().enumerate() {
            for seg in segs {
                if seg.source_idx == src_idx && seg.orig_line == target_line {
                    return Some((gen_line_0 as u32 + 1, seg.gen_col + 1));
                }
            }
        }
        None
    }

    pub fn line_count(&self) -> usize {
        self.segments.len()
    }
}

/// Extracts `//# sourceMappingURL=...` (or legacy `//@`) from script text.
pub fn extract_source_mapping_url(source: &str) -> Option<String> {
    for line in source.lines().rev().take(16) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("//# sourceMappingURL=")
            .or_else(|| trimmed.strip_prefix("//@ sourceMappingURL="))
        {
            let url = rest.trim();
            if !url.is_empty() {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// Decodes an inline `data:application/json...` source map URL if present.
pub fn decode_inline_source_map(url: &str) -> Option<SourceMap> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let lower = meta.to_ascii_lowercase();
    if !lower.contains("application/json") {
        return None;
    }
    let json = if lower.ends_with(";base64") {
        let bytes = ferrum_net::base64::decode(payload.trim()).ok()?;
        String::from_utf8(bytes).ok()?
    } else {
        percent_decode(payload)
    };
    SourceMap::parse(&json).ok()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// Keep alphabet referenced for symmetry / sanity in unit tests.
pub(crate) fn _b64_digit(idx: usize) -> u8 {
    B64_ALPHABET[idx & 63]
}

// Minimal pure-Rust JSON parser used exclusively for Source Map v3 payloads.
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Array(Vec<JsonVal>),
    Object(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Num(n) if n.is_finite() && *n >= 0.0 => Some(*n as u32),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<JsonVal, String> {
        let mut p = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        let v = p.parse_value(0)?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(String::from("Trailing characters after JSON value"));
        }
        Ok(v)
    }

    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonVal, String> {
        if depth > 64 {
            return Err(String::from("JSON nesting too deep"));
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err(String::from("Unexpected EOF in JSON"));
        };
        match b {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(JsonVal::Str),
            b't' => self.expect(b"true").map(|_| JsonVal::Bool(true)),
            b'f' => self.expect(b"false").map(|_| JsonVal::Bool(false)),
            b'n' => self.expect(b"null").map(|_| JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonVal::Num),
            _ => Err(format!("Unexpected JSON byte 0x{b:02X}")),
        }
    }

    fn expect(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!(
                "Expected JSON literal '{}'",
                String::from_utf8_lossy(lit)
            ))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonVal::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(String::from("Expected ':' in JSON object"));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Object(map));
                }
                _ => return Err(String::from("Expected ',' or '}' in JSON object")),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut arr = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonVal::Array(arr));
        }
        loop {
            let val = self.parse_value(depth)?;
            arr.push(val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Array(arr));
                }
                _ => return Err(String::from("Expected ',' or ']' in JSON array")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(String::from("Expected '\"' in JSON string"));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| String::from("Unterminated JSON escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let u1 = self.read_hex4()?;
                            if (0xD800..=0xDBFF).contains(&u1)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                            {
                                self.pos += 2;
                                let u2 = self.read_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&u2) {
                                    let cp = 0x10000
                                        + (((u1 as u32 - 0xD800) << 10)
                                            | (u2 as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                    continue;
                                }
                            }
                            out.push(char::from_u32(u1 as u32).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(String::from("Invalid JSON escape")),
                    }
                }
                c if c < 0x80 => out.push(c as char),
                _ => {
                    let start = self.pos - 1;
                    let mut end = start + 1;
                    while end < self.bytes.len() && (self.bytes[end] & 0xC0) == 0x80 {
                        end += 1;
                    }
                    let s = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| String::from("Invalid UTF-8 in JSON string"))?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
        Err(String::from("Unterminated JSON string"))
    }

    fn read_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err(String::from("Truncated \\u escape in JSON"));
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| String::from("Invalid \\u escape"))?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| String::from("Invalid hex in \\u escape"))
    }

    fn parse_number(&mut self) -> Result<f64, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| String::from("Invalid JSON number"))?;
        s.parse::<f64>()
            .map_err(|_| format!("Invalid JSON number '{s}'"))
    }
}

// ---------------------------------------------------------------------------
// Debugger Types & State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    pub id: u64,
    pub url: String,
    /// 1-based line number.
    pub line: u32,
    pub enabled: bool,
    pub condition: Option<String>,
    pub hit_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PauseReason {
    Breakpoint(u64),
    Step,
    PauseRequest,
    DebuggerStatement,
}

impl PauseReason {
    pub fn label(&self) -> String {
        match self {
            Self::Breakpoint(id) => format!("Breakpoint #{id}"),
            Self::Step => String::from("Step"),
            Self::PauseRequest => String::from("Paused"),
            Self::DebuggerStatement => String::from("debugger"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StepMode {
    #[default]
    None,
    Over {
        depth: usize,
        url: String,
        line: u32,
    },
    Into {
        depth: usize,
        url: String,
        line: u32,
    },
    Out {
        target_depth: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugAction {
    Continue,
    StepOver,
    StepInto,
    StepOut,
    Abort,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeEntry {
    pub name: String,
    pub value: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeSnapshot {
    pub kind: String,
    pub entries: Vec<ScopeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFrameSnapshot {
    pub function_name: String,
    pub url: String,
    pub line: u32,
    pub column: u32,
    pub mapped_url: Option<String>,
    pub mapped_line: Option<u32>,
    pub mapped_column: Option<u32>,
    pub scopes: Vec<ScopeSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauseSnapshot {
    pub reason: PauseReason,
    pub url: String,
    pub line: u32,
    pub column: u32,
    pub frames: Vec<CallFrameSnapshot>,
    pub source_snippet: Vec<(u32, String)>,
}

#[derive(Debug, Clone)]
pub struct LoadedSource {
    pub url: String,
    pub text: String,
    pub source_map_url: Option<String>,
    pub source_map: Option<SourceMap>,
}

type PauseHandler = Box<dyn FnMut(&PauseSnapshot) -> DebugAction>;

pub struct DebuggerState {
    pub enabled: bool,
    pub track_sources: bool,
    next_bp_id: u64,
    pub breakpoints: Vec<Breakpoint>,
    pub pause_on_next: bool,
    pub step_mode: StepMode,
    last_stop: Option<(String, u32)>,
    pub sources: Vec<LoadedSource>,
    pub paused: Option<PauseSnapshot>,
    pause_handler: Option<PauseHandler>,
    in_condition: bool,
}

impl Default for DebuggerState {
    fn default() -> Self {
        Self {
            enabled: false,
            track_sources: false,
            next_bp_id: 1,
            breakpoints: Vec::new(),
            pause_on_next: false,
            step_mode: StepMode::None,
            last_stop: None,
            sources: Vec::new(),
            paused: None,
            pause_handler: None,
            in_condition: false,
        }
    }
}

impl DebuggerState {
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled {
            self.track_sources = true;
        } else {
            self.step_mode = StepMode::None;
            self.pause_on_next = false;
            self.last_stop = None;
        }
    }

    pub fn set_pause_handler(&mut self, handler: impl FnMut(&PauseSnapshot) -> DebugAction + 'static) {
        self.pause_handler = Some(Box::new(handler));
    }

    pub fn clear_pause_handler(&mut self) {
        self.pause_handler = None;
    }

    pub fn record_source(&mut self, url: &str, text: &str) {
        let key = if url.is_empty() { "<inline>" } else { url };
        if text.len() > MAX_SOURCE_BYTES {
            return;
        }
        let map_url = extract_source_mapping_url(text);
        let parsed_map = map_url.as_deref().and_then(decode_inline_source_map);
        if let Some(existing) = self.sources.iter_mut().find(|s| s.url == key) {
            existing.text = text.to_owned();
            if map_url.is_some() {
                existing.source_map_url = map_url;
                if parsed_map.is_some() {
                    existing.source_map = parsed_map;
                }
            }
            return;
        }
        if self.sources.len() >= MAX_LOADED_SOURCES {
            self.sources.remove(0);
        }
        self.sources.push(LoadedSource {
            url: key.to_owned(),
            text: text.to_owned(),
            source_map_url: map_url,
            source_map: parsed_map,
        });
    }

    pub fn register_source_map(&mut self, script_url: &str, map_json: &str) -> Result<(), String> {
        let map = SourceMap::parse(map_json)?;
        if let Some(src) = self.sources.iter_mut().find(|s| s.url == script_url) {
            src.source_map = Some(map);
        } else {
            if self.sources.len() >= MAX_LOADED_SOURCES {
                self.sources.remove(0);
            }
            self.sources.push(LoadedSource {
                url: script_url.to_owned(),
                text: String::new(),
                source_map_url: None,
                source_map: Some(map),
            });
        }
        Ok(())
    }

    pub fn set_breakpoint(&mut self, url: &str, line: u32) -> u64 {
        self.set_breakpoint_with_condition(url, line, None)
    }

    pub fn set_breakpoint_with_condition(
        &mut self,
        url: &str,
        line: u32,
        condition: Option<String>,
    ) -> u64 {
        let key = if url.is_empty() { "<inline>" } else { url };
        let line = line.max(1);
        if let Some(existing) = self
            .breakpoints
            .iter_mut()
            .find(|bp| bp.url == key && bp.line == line)
        {
            existing.enabled = true;
            existing.condition = condition;
            return existing.id;
        }
        let id = self.next_bp_id;
        self.next_bp_id += 1;
        self.breakpoints.push(Breakpoint {
            id,
            url: key.to_owned(),
            line,
            enabled: true,
            condition,
            hit_count: 0,
        });
        self.enabled = true;
        id
    }

    /// Toggles a breakpoint at `(url, line)`; returns `true` if now present and enabled.
    pub fn toggle_breakpoint(&mut self, url: &str, line: u32) -> bool {
        let key = if url.is_empty() { "<inline>" } else { url };
        let line = line.max(1);
        if let Some(pos) = self
            .breakpoints
            .iter()
            .position(|bp| bp.url == key && bp.line == line)
        {
            self.breakpoints.remove(pos);
            false
        } else {
            self.set_breakpoint(key, line);
            true
        }
    }

    pub fn remove_breakpoint(&mut self, id: u64) -> bool {
        if let Some(pos) = self.breakpoints.iter().position(|bp| bp.id == id) {
            self.breakpoints.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    pub fn request_pause(&mut self) {
        self.enabled = true;
        self.pause_on_next = true;
    }

    pub fn step_over(&mut self, depth: usize, url: String, line: u32) {
        self.enabled = true;
        self.step_mode = StepMode::Over { depth, url, line };
    }

    pub fn step_into(&mut self, depth: usize, url: String, line: u32) {
        self.enabled = true;
        self.step_mode = StepMode::Into { depth, url, line };
    }

    pub fn step_out(&mut self, target_depth: usize) {
        self.enabled = true;
        self.step_mode = StepMode::Out { target_depth };
    }

    pub fn resume(&mut self) {
        self.step_mode = StepMode::None;
        self.pause_on_next = false;
        self.paused = None;
        self.last_stop = None;
    }

    pub fn take_paused_snapshot(&mut self) -> Option<PauseSnapshot> {
        self.paused.take()
    }

    pub fn mapped_location(&self, url: &str, line: u32, col: u32) -> Option<MappedPosition> {
        self.sources
            .iter()
            .find(|s| s.url == url)
            .and_then(|s| s.source_map.as_ref())
            .and_then(|sm| sm.original_position_for(line, col))
    }

    pub fn source_lines(&self, url: &str, center_line: u32, radius: u32) -> Vec<(u32, String)> {
        let Some(src) = self.sources.iter().find(|s| s.url == url) else {
            return Vec::new();
        };
        let lo = center_line.saturating_sub(radius).max(1);
        let hi = center_line.saturating_add(radius);
        src.text
            .lines()
            .enumerate()
            .filter_map(|(i, text)| {
                let ln = i as u32 + 1;
                (ln >= lo && ln <= hi).then(|| (ln, truncate_chars(text, 200)))
            })
            .collect()
    }

    pub fn apply_ui_command(&mut self, cmd: u8) {
        match cmd {
            0 => self.request_pause(),
            1 => self.resume(),
            2 => {
                if let Some(p) = self.paused.clone() {
                    self.step_over(p.frames.len(), p.url, p.line);
                    self.paused = None;
                }
            }
            3 => {
                if let Some(p) = self.paused.clone() {
                    self.step_into(p.frames.len(), p.url, p.line);
                    self.paused = None;
                }
            }
            4 => {
                if let Some(p) = self.paused.clone() {
                    self.step_out(p.frames.len().saturating_sub(1));
                    self.paused = None;
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// VM Execution Hook & Stack/Scope Inspection
// ---------------------------------------------------------------------------

pub(crate) fn on_stmt(rt: &mut JsRuntime, stmt: &JsStmt, env: EnvId) -> Result<(), JsVal> {
    if rt.debugger.in_condition {
        return Ok(());
    }
    if let Some(pos) = stmt_pos(stmt) {
        rt.set_frame_pos(pos);
    }
    let Some((url, line, col)) = current_location(rt) else {
        return Ok(());
    };
    let depth = rt.active_calls.len();

    // Avoid firing repeatedly on the exact same line within a compound statement.
    if rt.debugger.last_stop.as_ref().is_some_and(|(u, l)| u == &url && *l == line) {
        return Ok(());
    }

    let mut reason: Option<PauseReason> = None;

    if rt.debugger.pause_on_next {
        rt.debugger.pause_on_next = false;
        reason = Some(PauseReason::PauseRequest);
    }

    if reason.is_none() {
        let matched = match &rt.debugger.step_mode {
            StepMode::None => false,
            StepMode::Into { url: prev_u, line: prev_l, .. } => &url != prev_u || line != *prev_l,
            StepMode::Over { depth: target_d, url: prev_u, line: prev_l } => {
                depth < *target_d || (depth == *target_d && (&url != prev_u || line != *prev_l))
            }
            StepMode::Out { target_depth } => depth <= *target_depth,
        };
        if matched {
            reason = Some(PauseReason::Step);
        }
    }

    if reason.is_none() {
        let bp_match = rt
            .debugger
            .breakpoints
            .iter()
            .position(|bp| bp.enabled && bp.line == line && url_matches(&bp.url, &url));
        if let Some(idx) = bp_match {
            let cond = rt.debugger.breakpoints[idx].condition.clone();
            let bp_id = rt.debugger.breakpoints[idx].id;
            let fires = match cond {
                None => true,
                Some(ref expr) => eval_condition(rt, expr, env),
            };
            if fires {
                rt.debugger.breakpoints[idx].hit_count =
                    rt.debugger.breakpoints[idx].hit_count.saturating_add(1);
                reason = Some(PauseReason::Breakpoint(bp_id));
            }
        }
    }

    let Some(pause_reason) = reason else {
        return Ok(());
    };

    rt.debugger.last_stop = Some((url.clone(), line));
    rt.debugger.step_mode = StepMode::None;

    let frames = capture_call_stack(rt, env);
    let snippet = rt.debugger.source_lines(&url, line, 4);
    let snapshot = PauseSnapshot {
        reason: pause_reason,
        url: url.clone(),
        line,
        column: col,
        frames,
        source_snippet: snippet,
    };

    let handler_opt = rt.debugger.pause_handler.take();
    let action = if let Some(mut handler) = handler_opt {
        let act = handler(&snapshot);
        rt.debugger.pause_handler = Some(handler);
        act
    } else {
        rt.debugger.paused = Some(snapshot);
        DebugAction::Continue
    };

    match action {
        DebugAction::Continue => Ok(()),
        DebugAction::StepOver => {
            rt.debugger.step_over(depth, url, line);
            Ok(())
        }
        DebugAction::StepInto => {
            rt.debugger.step_into(depth, url, line);
            Ok(())
        }
        DebugAction::StepOut => {
            rt.debugger.step_out(depth.saturating_sub(1));
            Ok(())
        }
        DebugAction::Abort => Err(rt.throw_str("DebuggerAbort: Execution aborted by debugger")),
    }
}

fn eval_condition(rt: &mut JsRuntime, expr: &str, env: EnvId) -> bool {
    let prev = rt.debugger.in_condition;
    rt.debugger.in_condition = true;
    let ok = rt.eval_debug_condition(expr, env);
    rt.debugger.in_condition = prev;
    ok
}

fn url_matches(bp_url: &str, frame_url: &str) -> bool {
    bp_url == frame_url
        || (bp_url != "<inline>"
            && (frame_url.ends_with(bp_url) || bp_url.ends_with(frame_url)))
}

fn frame_origin<'a>(rt: &'a JsRuntime, frame: &'a crate::vm::CallFrame) -> Option<Arc<ScriptOrigin>> {
    if let Some(orig) = &frame.origin {
        return Some(Arc::clone(orig));
    }
    let fn_id = frame.fn_obj?;
    let obj = rt.heap.get(fn_id.0)?;
    if let ObjectKind::Function(JsFunction::User { ast, .. }) = &obj.kind {
        return ast.source.as_ref().map(|s| Arc::clone(&s.origin));
    }
    None
}

fn current_location(rt: &JsRuntime) -> Option<(String, u32, u32)> {
    for frame in rt.active_calls.iter().rev() {
        if let Some(orig) = frame_origin(rt, frame) {
            let url = orig.resolved_url().unwrap_or("<inline>").to_owned();
            let (line, col) = orig.line_col(frame.pos);
            return Some((url, line, col));
        }
    }
    None
}

fn capture_call_stack(rt: &JsRuntime, current_env: EnvId) -> Vec<CallFrameSnapshot> {
    let mut frames = Vec::new();
    let total = rt.active_calls.len();
    for (idx, frame) in rt.active_calls.iter().rev().take(MAX_STACK_FRAMES).enumerate() {
        let orig_opt = frame_origin(rt, frame);
        let (url, line, col) = match orig_opt {
            Some(orig) => {
                let u = orig.resolved_url().unwrap_or("<inline>").to_owned();
                let (l, c) = orig.line_col(frame.pos);
                (u, l, c)
            }
            None => (String::from("<native>"), 1, 1),
        };
        let fn_name = frame
            .fn_obj
            .and_then(|id| rt.heap.get(id.0))
            .map(|o| match &o.kind {
                ObjectKind::Function(JsFunction::User { ast, .. }) => {
                    ast.name.as_deref().unwrap_or("<anonymous>").to_owned()
                }
                ObjectKind::Function(JsFunction::Native { name, .. }) => (*name).to_owned(),
                _ => frame.label.unwrap_or("<frame>").to_owned(),
            })
            .unwrap_or_else(|| frame.label.unwrap_or("<script>").to_owned());

        let mapped = rt.debugger.mapped_location(&url, line, col);
        let scopes = if idx == 0 {
            capture_scopes(rt, current_env)
        } else if let Some(id) = frame.fn_obj
            && let Some(obj) = rt.heap.get(id.0)
            && let ObjectKind::Function(JsFunction::User { closure, .. }) = &obj.kind
        {
            capture_scopes(rt, *closure)
        } else {
            Vec::new()
        };

        frames.push(CallFrameSnapshot {
            function_name: fn_name,
            url,
            line,
            column: col,
            mapped_url: mapped.as_ref().map(|m| m.source.clone()),
            mapped_line: mapped.as_ref().map(|m| m.line),
            mapped_column: mapped.as_ref().map(|m| m.column),
            scopes,
        });
    }
    let _ = total;
    frames
}

fn capture_scopes(rt: &JsRuntime, start_env: EnvId) -> Vec<ScopeSnapshot> {
    let mut out = Vec::new();
    let mut cur = Some(start_env);
    let mut seen_fn_scope = false;
    while let Some(env_id) = cur {
        if out.len() >= MAX_SCOPES_PER_FRAME {
            break;
        }
        let Some(env) = rt.envs.get(env_id.0) else {
            break;
        };
        let is_global = env_id == rt.global_env;
        let kind_label = if is_global {
            "Global"
        } else if env.with_object {
            "With"
        } else if env.is_function_scope && !seen_fn_scope {
            seen_fn_scope = true;
            "Local"
        } else if env.is_function_scope {
            "Closure"
        } else {
            "Block"
        };

        let mut entries = Vec::new();
        for (name, binding) in env.bindings.iter() {
            if entries.len() >= MAX_BINDINGS_PER_SCOPE {
                break;
            }
            if is_global && matches!(&binding.val, JsVal::Object(id) if is_builtin_object(rt, *id)) {
                continue;
            }
            let val_str = if binding.uninitialized {
                String::from("<uninitialized>")
            } else {
                format_debug_val(rt, &binding.val, 0)
            };
            let var_kind = if binding.is_const {
                "const"
            } else if binding.lexical {
                "let"
            } else {
                "var"
            };
            entries.push(ScopeEntry {
                name: name.to_string(),
                value: val_str,
                kind: var_kind,
            });
        }
        if !entries.is_empty() || !is_global {
            out.push(ScopeSnapshot {
                kind: String::from(kind_label),
                entries,
            });
        }
        if is_global {
            break;
        }
        cur = env.parent;
    }
    out
}

fn is_builtin_object(rt: &JsRuntime, id: ObjId) -> bool {
    let Some(obj) = rt.heap.get(id.0) else {
        return false;
    };
    matches!(obj.kind, ObjectKind::Function(JsFunction::Native { .. }))
}

fn format_debug_val(rt: &JsRuntime, val: &JsVal, depth: usize) -> String {
    if depth > 2 {
        return String::from("[...]");
    }
    let raw = match val {
        JsVal::Undefined => String::from("undefined"),
        JsVal::Null => String::from("null"),
        JsVal::Bool(b) => b.to_string(),
        JsVal::Number(n) => {
            if n.is_nan() {
                String::from("NaN")
            } else if n.is_infinite() {
                if n.is_sign_negative() {
                    String::from("-Infinity")
                } else {
                    String::from("Infinity")
                }
            } else {
                format!("{n}")
            }
        }
        JsVal::BigInt(n) => format!("{n}n"),
        JsVal::Str(s) => {
            if depth > 0 {
                format!("\"{s}\"")
            } else {
                s.to_string()
            }
        }
        JsVal::Symbol(s) => format!("Symbol({s})"),
        JsVal::Object(id) => match rt.heap.get(id.0).map(|o| &o.kind) {
            Some(ObjectKind::Array(items)) => {
                let parts: Vec<String> = items
                    .iter()
                    .take(6)
                    .map(|v| format_debug_val(rt, &v, depth + 1))
                    .collect();
                let suffix = if items.len() > 6 { ", ..." } else { "" };
                format!("[{}{suffix}]", parts.join(", "))
            }
            Some(ObjectKind::Function(JsFunction::User { ast, .. })) => {
                format!("fn {}()", ast.name.as_deref().unwrap_or("anonymous"))
            }
            Some(ObjectKind::Function(JsFunction::Native { name, .. })) => {
                format!("fn {name}() [native]")
            }
            Some(ObjectKind::Ordinary) => {
                let obj = &rt.heap[id.0];
                let parts: Vec<String> = obj
                    .props
                    .iter()
                    .take(4)
                    .map(|(k, slot)| format!("{k}: {}", format_debug_val(rt, &slot.value, depth + 1)))
                    .collect();
                let suffix = if obj.props.len() > 4 { ", ..." } else { "" };
                format!("{{{}{suffix}}}", parts.join(", "))
            }
            Some(ObjectKind::Error(_)) => String::from("[Error]"),
            Some(ObjectKind::Promise(_)) => String::from("[Promise]"),
            Some(ObjectKind::DomNode(_)) => String::from("[Node]"),
            Some(_) => String::from("[Object]"),
            None => String::from("[freed]"),
        },
    };
    truncate_chars(&raw, MAX_VALUE_CHARS)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Extracts the first concrete source byte offset from a `JsStmt` without
/// enlarging `JsStmt` (which is statically capped at 40 bytes).
fn stmt_pos(stmt: &JsStmt) -> Option<u32> {
    match stmt {
        JsStmt::Empty | JsStmt::Strict | JsStmt::Break(_) | JsStmt::Continue(_) => None,
        JsStmt::Expr(e) | JsStmt::Throw(e) => expr_pos(e),
        JsStmt::Return(Some(e)) => expr_pos(e),
        JsStmt::Return(None) => None,
        JsStmt::VarDecl { decls, .. } => {
            for (pat, init) in decls {
                if let Some(e) = init
                    && let Some(p) = expr_pos(e)
                {
                    return Some(p);
                }
                if let Some(p) = pattern_pos(pat) {
                    return Some(p);
                }
            }
            None
        }
        JsStmt::FuncDecl(ast) => ast.source.as_ref().map(|s| s.start),
        JsStmt::ClassDecl(c) => expr_pos(&c.expr),
        JsStmt::If(s) => expr_pos(&s.cond),
        JsStmt::While(s) => expr_pos(&s.cond),
        JsStmt::DoWhile(s) => expr_pos(&s.cond),
        JsStmt::For(s) => s
            .init
            .as_ref()
            .and_then(stmt_pos)
            .or_else(|| s.cond.as_ref().and_then(expr_pos))
            .or_else(|| s.step.as_ref().and_then(expr_pos)),
        JsStmt::ForInOf(s) => expr_pos(&s.iterable),
        JsStmt::Switch(s) => expr_pos(&s.discriminant),
        JsStmt::With(w) => expr_pos(&w.0),
        JsStmt::Labeled(_, inner) => stmt_pos(inner),
        JsStmt::Block(_) | JsStmt::Try(_) => None,
    }
}

fn pattern_pos(pat: &BindingPattern) -> Option<u32> {
    match pat {
        BindingPattern::Ident(_) => None,
        BindingPattern::Target(e) => expr_pos(e),
        BindingPattern::Array(elems, rest) => {
            for item in elems.iter().flatten() {
                if let Some(p) = pattern_pos(&item.0).or_else(|| item.1.as_ref().and_then(expr_pos)) {
                    return Some(p);
                }
            }
            rest.as_deref().and_then(pattern_pos)
        }
        BindingPattern::Object(props, rest) => {
            for (k, pat, def) in props {
                if let PropKey::Computed(e) = k
                    && let Some(p) = expr_pos(e)
                {
                    return Some(p);
                }
                if let Some(p) = pattern_pos(pat).or_else(|| def.as_ref().and_then(expr_pos)) {
                    return Some(p);
                }
            }
            rest.as_deref().and_then(pattern_pos)
        }
    }
}

fn expr_pos(expr: &JsExpr) -> Option<u32> {
    let valid = |p: u32| (p != NO_POS).then_some(p);
    match expr {
        JsExpr::Ident(id) => valid(id.pos),
        JsExpr::Member(m) => valid(m.pos).or_else(|| expr_pos(&m.object)),
        JsExpr::Index { object, index, pos, .. } => {
            valid(*pos).or_else(|| expr_pos(object)).or_else(|| expr_pos(index))
        }
        JsExpr::Call(c) => valid(c.pos).or_else(|| expr_pos(&c.callee)),
        JsExpr::New(n) => valid(n.pos).or_else(|| expr_pos(&n.callee)),
        JsExpr::TaggedTemplate(t) => valid(t.pos).or_else(|| expr_pos(&t.tag)),
        JsExpr::Assign { pos, target, value, .. } => {
            valid(*pos).or_else(|| expr_pos(target)).or_else(|| expr_pos(value))
        }
        JsExpr::Binary(_, a, b) => expr_pos(a).or_else(|| expr_pos(b)),
        JsExpr::Unary(_, e)
        | JsExpr::Delete(e)
        | JsExpr::OptionalChain(e)
        | JsExpr::Await(e)
        | JsExpr::Yield(e, _) => expr_pos(e),
        JsExpr::Update { target, .. } => expr_pos(target),
        JsExpr::Ternary(c, a, b) => expr_pos(c).or_else(|| expr_pos(a)).or_else(|| expr_pos(b)),
        JsExpr::DestructureAssign { pattern, value } => {
            pattern_pos(pattern).or_else(|| expr_pos(value))
        }
        JsExpr::Sequence(list) => list.iter().find_map(expr_pos),
        JsExpr::Template(t) => t.exprs.iter().find_map(expr_pos),
        JsExpr::Array(items) => items.iter().find_map(|el| match el {
            ArrayElem::Single(e) | ArrayElem::Spread(e) => expr_pos(e),
            ArrayElem::Hole => None,
        }),
        JsExpr::Object(props) => props.iter().find_map(|p| match p {
            PropDef::Prototype(e) | PropDef::Spread(e) => expr_pos(e),
            PropDef::KeyVal { key, val, .. } => {
                if let PropKey::Computed(e) = key {
                    expr_pos(e).or_else(|| expr_pos(val))
                } else {
                    expr_pos(val)
                }
            }
        }),
        JsExpr::Function(ast) => ast.source.as_ref().map(|s| s.start),
        JsExpr::PrivateIn(pair) => expr_pos(&pair.1),
        JsExpr::Undefined
        | JsExpr::Null
        | JsExpr::Bool(_)
        | JsExpr::Number(_)
        | JsExpr::BigInt(_)
        | JsExpr::Str(_)
        | JsExpr::Regex(_)
        | JsExpr::This
        | JsExpr::NewTarget
        | JsExpr::Super
        | JsExpr::Class(_) => None,
    }
}
