//! WebExtensions Manifest V3 loader, isolated `chrome.*`/`browser.*` content
//! script bridge, and userscripts manager (`APP-21`, `APP-22`, `P0-12`).
//! Zero external crates.

pub mod manifest;
pub mod userscripts;

pub use manifest::{
    ContentScriptEntry, ExtensionManifest, ExtensionPermission, MatchHost, MatchPattern,
    MatchScheme, RunAt, glob_match, validate_rel_path,
};
pub use userscripts::{LoadedUserscript, UserscriptManager, UserscriptMeta};

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: ExtensionManifest,
    pub enabled: bool,
    pub storage: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedPayload {
    pub extension_id: String,
    pub js: Vec<String>,
    pub css: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ExtensionManager {
    pub extensions: Vec<LoadedExtension>,
    root_dir: Option<PathBuf>,
}

pub type BackgroundMessageHandler = Box<dyn FnMut(&str, &str) -> Result<String, String> + Send>;

/// Host-side two-way message bus connecting MV3 content scripts and extension
/// background listeners (`chrome.runtime.sendMessage` / `onMessage`).
#[derive(Default)]
pub struct ExtensionBackgroundBus {
    handlers: BTreeMap<String, BackgroundMessageHandler>,
}

impl ExtensionBackgroundBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        ext_id: &str,
        handler: impl FnMut(&str, &str) -> Result<String, String> + Send + 'static,
    ) {
        self.handlers.insert(ext_id.to_owned(), Box::new(handler));
    }

    pub fn unregister(&mut self, ext_id: &str) {
        self.handlers.remove(ext_id);
    }

    pub fn dispatch(&mut self, ext_id: &str, message_json: &str) -> Result<String, String> {
        let Some(handler) = self.handlers.get_mut(ext_id) else {
            return Err(String::from(
                "Could not establish connection. Receiving end does not exist.",
            ));
        };
        handler(ext_id, message_json)
    }
}

impl ExtensionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads unpacked MV3 extensions scoped strictly to one profile directory
    /// (`<profile_dir>/extensions/`) so `chrome.storage.local` never leaks across profiles.
    pub fn load_for_profile(profile_dir: &Path) -> Self {
        Self::load_from_dir(&profile_dir.join("extensions"))
    }

    /// Persists key-value updates synced back from a content script's
    /// `chrome.storage.local.set(...)` calls (strictly gated by `storage` permission).
    pub fn sync_storage_from_js(&mut self, id: &str, json_object: &str) -> Result<usize, String> {
        let map = parse_json_object(json_object)?;
        let Some(ext) = self.extensions.iter_mut().find(|e| e.id == id) else {
            return Err(format!("Unknown extension '{id}'"));
        };
        if !ext.manifest.has_permission(&ExtensionPermission::Storage) {
            return Err(format!("Extension '{id}' lacks 'storage' permission"));
        }
        let mut applied = 0usize;
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                ext.storage.insert(k, s.to_owned());
                applied += 1;
            }
        }
        if applied > 0
            && let Some(root) = &self.root_dir
        {
            save_ext_storage(root, id, &ext.storage);
        }
        Ok(applied)
    }

    /// Loads unpacked Manifest V3 extensions from `<root_dir>/<id>/manifest.json`.
    pub fn load_from_dir(root_dir: &Path) -> Self {
        let mut mgr = Self {
            extensions: Vec::new(),
            root_dir: Some(root_dir.to_path_buf()),
        };
        let Ok(entries) = fs::read_dir(root_dir) else {
            return mgr;
        };
        let disabled: HashSet<String> = fs::read_to_string(root_dir.join("disabled.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        for entry in entries.flatten() {
            let ext_dir = entry.path();
            if !ext_dir.is_dir() {
                continue;
            }
            let Some(id) = ext_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_safe_extension_id(id) {
                continue;
            }
            let manifest_path = ext_dir.join("manifest.json");
            let Ok(raw) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            if let Ok(manifest) = ExtensionManifest::parse(&raw) {
                let enabled = !disabled.contains(id);
                let storage = load_ext_storage(root_dir, id);
                mgr.extensions.push(LoadedExtension {
                    id: id.to_owned(),
                    dir: ext_dir,
                    manifest,
                    enabled,
                    storage,
                });
            }
        }
        mgr.extensions.sort_by(|a, b| a.id.cmp(&b.id));
        mgr
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(ext) = self.extensions.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        ext.enabled = enabled;
        if let Some(root) = &self.root_dir {
            let _ = fs::create_dir_all(root);
            let lines: Vec<&str> = self
                .extensions
                .iter()
                .filter(|e| !e.enabled)
                .map(|e| e.id.as_str())
                .collect();
            let tmp = root.join("disabled.txt.tmp");
            let path = root.join("disabled.txt");
            if fs::write(&tmp, lines.join("\n")).is_ok() {
                let _ = fs::rename(&tmp, &path);
            }
        }
        true
    }

    pub fn storage_set(&mut self, id: &str, key: &str, value: &str) -> bool {
        let Some(ext) = self.extensions.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        if !ext.manifest.has_permission(&ExtensionPermission::Storage) {
            return false;
        }
        ext.storage.insert(key.to_owned(), value.to_owned());
        if let Some(root) = &self.root_dir {
            save_ext_storage(root, id, &ext.storage);
        }
        true
    }

    pub fn storage_get(&self, id: &str, key: &str) -> Option<&str> {
        self.extensions
            .iter()
            .find(|e| e.id == id && e.manifest.has_permission(&ExtensionPermission::Storage))
            .and_then(|e| e.storage.get(key).map(String::as_str))
    }

    /// Collects matching MV3 content-script JS/CSS payloads for `(url, run_at, is_subframe)`.
    pub fn collect_scripts_for_url(
        &self,
        url: &str,
        run_at: RunAt,
        is_subframe: bool,
    ) -> Vec<InjectedPayload> {
        let mut out = Vec::new();
        for ext in &self.extensions {
            if !ext.enabled {
                continue;
            }
            let mut js_parts = Vec::new();
            let mut css_parts = Vec::new();
            for cs in &ext.manifest.content_scripts {
                if cs.run_at != run_at {
                    continue;
                }
                if is_subframe && !cs.all_frames {
                    continue;
                }
                if cs.exclude_matches.iter().any(|p| p.matches_url(url)) {
                    continue;
                }
                if !cs.matches.iter().any(|p| p.matches_url(url)) {
                    continue;
                }
                for rel in &cs.css {
                    if let Ok(text) = read_ext_resource(&ext.dir, rel) {
                        css_parts.push(text);
                    }
                }
                for rel in &cs.js {
                    if let Ok(text) = read_ext_resource(&ext.dir, rel) {
                        js_parts.push(wrap_content_script(ext, &text));
                    }
                }
            }
            if !js_parts.is_empty() || !css_parts.is_empty() {
                out.push(InjectedPayload {
                    extension_id: ext.id.clone(),
                    js: js_parts,
                    css: css_parts,
                });
            }
        }
        out
    }
}

pub fn is_safe_extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !id.contains("..")
}

fn read_ext_resource(ext_dir: &Path, rel: &str) -> Result<String, String> {
    validate_rel_path(rel)?;
    let full = ext_dir.join(rel);
    fs::read_to_string(&full).map_err(|e| format!("Failed to read extension file '{rel}': {e}"))
}

fn wrap_content_script(ext: &LoadedExtension, code: &str) -> String {
    let mut store_init = String::new();
    let has_storage = ext.manifest.has_permission(&ExtensionPermission::Storage);
    if has_storage {
        store_init.push_str("const __store = Object.create(null);\n");
        for (k, v) in &ext.storage {
            store_init.push_str(&format!("__store[{}] = {};\n", js_str(k), js_str(v)));
        }
    }
    let storage_api = if has_storage {
        r#"storage: { local: {
  get: (keys) => {
    const out = {};
    if (keys == null) { for (const k of Object.keys(__store)) out[k] = __store[k]; }
    else if (typeof keys === 'string') { if (Object.prototype.hasOwnProperty.call(__store, keys)) out[keys] = __store[keys]; }
    else if (Array.isArray(keys)) { for (const k of keys) if (Object.prototype.hasOwnProperty.call(__store, k)) out[k] = __store[k]; }
    return Promise.resolve(out);
  },
  set: (obj) => { if (obj && typeof obj === 'object') { for (const k of Object.keys(obj)) __store[k] = String(obj[k]); } return Promise.resolve(); },
  remove: (keys) => { const list = Array.isArray(keys) ? keys : [keys]; for (const k of list) delete __store[String(k)]; return Promise.resolve(); },
  clear: () => { for (const k of Object.keys(__store)) delete __store[k]; return Promise.resolve(); }
} }"#
    } else {
        "storage: undefined"
    };
    let has_tabs = ext.manifest.has_permission(&ExtensionPermission::Tabs)
        || ext.manifest.has_permission(&ExtensionPermission::ActiveTab);
    let tabs_api = if has_tabs {
        r#"tabs: {
  query: (_q) => Promise.resolve([{ id: 1, active: true, url: String(location.href || ''), title: String(document.title || '') }]),
  create: (opts) => {
    const u = opts && typeof opts.url === 'string' ? opts.url.trim() : '';
    if (!/^https?:\/\//i.test(u)) return Promise.reject(new Error('Refused non-http(s) tab URL'));
    if (!globalThis.__ferrumExtHasTabHost) return Promise.reject(new Error('NotSupportedError: tabs.create host handler unavailable'));
    __extTabQueue.push({ kind: 'create', url: u });
    return Promise.resolve({ url: u });
  },
  update: (_id, opts) => {
    const u = opts && typeof opts.url === 'string' ? opts.url.trim() : '';
    if (!u || !/^https?:\/\//i.test(u)) return Promise.reject(new Error('Refused non-http(s) tab URL'));
    if (!globalThis.__ferrumExtHasTabHost) return Promise.reject(new Error('NotSupportedError: tabs.update host handler unavailable'));
    __extTabQueue.push({ kind: 'update', url: u });
    return Promise.resolve({ url: u });
  }
}"#
    } else {
        "tabs: undefined"
    };
    format!(
        "(function() {{\n'use strict';\n\
const __extTabQueue = Array.isArray(globalThis.__ferrumExtTabQueue) ? globalThis.__ferrumExtTabQueue : (globalThis.__ferrumExtTabQueue = []);\n\
const __msgListeners = [];\n\
{store_init}\
const __extId = {id};\n\
const chrome = {{ runtime: {{\n\
  id: __extId,\n\
  getManifest: () => ({{ manifest_version: 3, name: {name}, version: {ver} }}),\n\
  onMessage: {{\n\
    addListener: (fn) => {{ if (typeof fn === 'function' && __msgListeners.indexOf(fn) === -1) __msgListeners.push(fn); }},\n\
    removeListener: (fn) => {{ const i = __msgListeners.indexOf(fn); if (i >= 0) __msgListeners.splice(i, 1); }},\n\
    hasListener: (fn) => __msgListeners.indexOf(fn) >= 0\n\
  }},\n\
  sendMessage: (msg) => {{\n\
    if (__msgListeners.length === 0) return Promise.reject(new Error('Could not establish connection. Receiving end does not exist.'));\n\
    return new Promise((resolve) => {{\n\
      let responded = false;\n\
      const sendResponse = (val) => {{ if (!responded) {{ responded = true; resolve(val); }} }};\n\
      for (const fn of __msgListeners.slice()) {{\n\
        const keepOpen = fn(msg, {{ id: __extId }}, sendResponse);\n\
        if (responded) return;\n\
        if (keepOpen === true) return;\n\
      }}\n\
      if (!responded) resolve(undefined);\n\
    }});\n\
  }}\n\
}}, {storage_api}, {tabs_api} }};\n\
const browser = chrome;\n\
{code}\n}})();",
        id = js_str(&ext.id),
        name = js_str(&ext.manifest.name),
        ver = js_str(&ext.manifest.version),
    )
}

pub fn format_extensions_page(data_dir: &Path, dark_mode: bool) -> (String, String) {
    let exts = ExtensionManager::load_from_dir(&data_dir.join("extensions"));
    let scripts = UserscriptManager::load_from_dir(&data_dir.join("userscripts"));
    let bg = if dark_mode { "#101114" } else { "#f3f4f6" };
    let fg = if dark_mode { "#f5f6f8" } else { "#111827" };
    let muted = if dark_mode { "#aeb3bd" } else { "#4b5563" };
    let card = if dark_mode { "#1d1f24" } else { "#ffffff" };
    let border = if dark_mode { "#343946" } else { "#d1d5db" };

    let mut body = String::new();
    body.push_str(&format!("<h2>Расширения Manifest V3 ({})</h2>", exts.extensions.len()));
    if exts.extensions.is_empty() {
        body.push_str(&format!(
            r#"<p class="muted">Каталог <code>{}</code> пуст. Поместите распакованные MV3-расширения в подпапки с <code>manifest.json</code>.</p>"#,
            crate::pages::escape_html(&data_dir.join("extensions").display().to_string())
        ));
    } else {
        for e in &exts.extensions {
            let state = if e.enabled { "включено" } else { "выключено" };
            let perms: Vec<&str> = e.manifest.permissions.iter().map(ExtensionPermission::as_str).collect();
            body.push_str(&format!(
                r#"<div class="card"><strong>{}</strong> <span class="muted">v{} · {}</span><p class="muted">{}</p><p class="muted">Права: {}</p></div>"#,
                crate::pages::escape_html(&e.manifest.name),
                crate::pages::escape_html(&e.manifest.version),
                state,
                crate::pages::escape_html(&e.manifest.description),
                crate::pages::escape_html(&perms.join(", ")),
            ));
        }
    }

    body.push_str(&format!("<h2>Пользовательские скрипты ({})</h2>", scripts.scripts.len()));
    if scripts.scripts.is_empty() {
        body.push_str(&format!(
            r#"<p class="muted">Каталог <code>{}</code> пуст. Добавьте файлы <code>*.user.js</code> с блоком <code>==UserScript==</code>.</p>"#,
            crate::pages::escape_html(&data_dir.join("userscripts").display().to_string())
        ));
    } else {
        for s in &scripts.scripts {
            let state = if s.enabled { "включён" } else { "выключен" };
            body.push_str(&format!(
                r#"<div class="card"><strong>{}</strong> <span class="muted">v{} · {} · @run-at {}</span><p class="muted">{}</p></div>"#,
                crate::pages::escape_html(&s.meta.name),
                crate::pages::escape_html(&s.meta.version),
                state,
                s.meta.run_at.as_str(),
                crate::pages::escape_html(&s.meta.description),
            ));
        }
    }

    let html = format!(
        r#"<!doctype html><html lang="ru"><meta charset="utf-8"><title>Расширения — Ferrum</title>
<style>body{{margin:5% auto;max-width:740px;padding:24px;background:{bg};color:{fg};font:14px/1.55 system-ui,sans-serif;}}
.card{{background:{card};border:1px solid {border};border-radius:10px;padding:12px 16px;margin:10px 0;}}
.muted{{color:{muted};}}code{{background:rgba(128,128,128,.15);padding:1px 5px;border-radius:4px;}}</style>
<h1>Расширения и пользовательские скрипты</h1>{body}<p><a href="about:home">На главную</a></p></html>"#
    );
    (String::from("Расширения — Ferrum"), html)
}

fn load_ext_storage(root: &Path, id: &str) -> BTreeMap<String, String> {
    let path = root.join("storage").join(format!("{id}.tsv"));
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('\t') {
            map.insert(unescape_tsv(k), unescape_tsv(v));
        }
    }
    map
}

fn save_ext_storage(root: &Path, id: &str, data: &BTreeMap<String, String>) {
    let dir = root.join("storage");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("{id}.tsv"));
    let tmp = dir.join(format!("{id}.tsv.tmp"));
    let mut out = String::new();
    for (k, v) in data {
        out.push_str(&escape_tsv(k));
        out.push('\t');
        out.push_str(&escape_tsv(v));
        out.push('\n');
    }
    if fs::write(&tmp, out).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

fn escape_tsv(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust JSON object parser shared by manifest.rs and updater.rs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Array(Vec<JsonVal>),
    Object(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }
}

pub(crate) fn parse_json_object(input: &str) -> Result<BTreeMap<String, JsonVal>, String> {
    let mut p = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let val = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(String::from("Trailing characters after JSON object"));
    }
    match val {
        JsonVal::Object(map) => Ok(map),
        _ => Err(String::from("Expected JSON object at root")),
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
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
