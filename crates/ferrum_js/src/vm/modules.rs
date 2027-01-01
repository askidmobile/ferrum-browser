//! Per-document module map and evaluation jobs. Module environments are not
//! globals. Imported identifiers and namespace properties reference the
//! exporting environment so updates are visible through re-exports.
use super::*;
use crate::{
    parser::modules::{self as parser, Module, ModuleType, Phase},
    requests::{Transfer, TransferKind, TransferState, next_net_request_id},
};
use ferrum_net::{Credentials, HttpRequest, HttpResponse, ReferrerPolicy};
use std::{
    collections::{BTreeSet, HashSet},
    sync::{Arc, mpsc},
};

mod attributes;
#[cfg(feature = "conformance")]
mod conformance;
mod phases;
mod webassembly;

const MAX_MODULES: usize = 512;
const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RUNNING: usize = 10;

#[derive(Clone)]
struct Options {
    kind: ModuleType,
    credentials: Credentials,
    nonce: Option<String>,
    integrity: String,
    parser_inserted: bool,
    referrer: Option<ReferrerPolicy>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            kind: ModuleType::JavaScript,
            credentials: Credentials::SameOrigin,
            nonce: None,
            integrity: String::new(),
            parser_inserted: false,
            referrer: None,
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
enum Binding {
    Local(EnvId, String),
    Namespace(ObjId),
    Deferred(usize),
}
struct Record {
    program: Module,
    dependencies: Vec<usize>,
    namespace: ObjId,
    env: EnvId,
    linked: bool,
    evaluation: Option<ObjId>,
    source: Option<ObjId>,
    deferred: Option<ObjId>,
    code: Option<coroutine::ModuleCode>,
    has_await: bool,
    executing: bool,
}
struct Entry {
    realm: crate::realms::RealmId,
    base: Url,
    options: Options,
    record: Option<Record>,
    error: Option<JsVal>,
    transfer_id: u64,
    queued_at: Instant,
    fetch_failed: bool,
}
#[derive(Clone, Copy)]
enum Target {
    Script(NodeId),
    Promise(ObjId, Phase),
}
type SpecifierMap = Vec<(String, Option<Url>)>;

#[derive(Default)]
struct ImportMap {
    imports: SpecifierMap,
    scopes: Vec<(String, SpecifierMap)>,
}

fn cmp_import_map_keys_desc(a: &str, b: &str) -> std::cmp::Ordering {
    b.encode_utf16()
        .count()
        .cmp(&a.encode_utf16().count())
        .then_with(|| b.encode_utf16().cmp(a.encode_utf16()))
}

fn is_special_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

/// WHATWG HTML §8.1.6.4 "resolve a URL-like module specifier".
fn resolve_url_like_specifier(specifier: &str, base_url: &Url) -> Option<Url> {
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        return base_url.join(specifier).ok();
    }
    Url::parse(specifier).ok()
}

/// WHATWG HTML §8.1.6.4 "normalize a specifier key".
fn normalize_specifier_key(specifier_key: &str, base_url: &Url) -> Option<String> {
    if specifier_key.is_empty() {
        return None;
    }
    if let Some(url) = resolve_url_like_specifier(specifier_key, base_url) {
        return Some(url.to_string());
    }
    Some(specifier_key.to_owned())
}

fn json_prop_key(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.starts_with("\0u")
        && let JsVal::Str(s) = symbols::key(raw)
    {
        std::borrow::Cow::Owned(s.as_ref().to_owned())
    } else {
        std::borrow::Cow::Borrowed(symbols::ordinary(raw))
    }
}

fn merge_specifier_map(existing: &mut SpecifierMap, incoming: SpecifierMap) {
    if existing.is_empty() {
        *existing = incoming;
        return;
    }
    let known: HashSet<String> = existing.iter().map(|(k, _)| k.clone()).collect();
    let mut changed = false;
    for (key, url) in incoming {
        if !known.contains(&key) {
            existing.push((key, url));
            changed = true;
        }
    }
    if changed {
        existing.sort_by(|(a, _), (b, _)| cmp_import_map_keys_desc(a, b));
    }
}

/// WHATWG HTML §8.1.6.4 "resolve an imports match".
fn resolve_imports_match(
    normalized_specifier: &str,
    as_url: Option<&Url>,
    specifier_map: &SpecifierMap,
) -> Result<Option<Url>, String> {
    let allow_prefix = as_url.is_none_or(|u| is_special_scheme(&u.scheme));
    for (specifier_key, resolution_result) in specifier_map {
        if specifier_key == normalized_specifier {
            return match resolution_result {
                Some(url) => Ok(Some(url.clone())),
                None => Err(format!(
                    "Resolution of specifier {specifier_key:?} was blocked by a null entry"
                )),
            };
        }
        if specifier_key.ends_with('/')
            && normalized_specifier.starts_with(specifier_key.as_str())
            && allow_prefix
        {
            let Some(resolution_url) = resolution_result else {
                return Err(format!(
                    "Resolution of specifier {specifier_key:?} was blocked by a null entry"
                ));
            };
            let after_prefix = &normalized_specifier[specifier_key.len()..];
            let resolved = resolution_url.join(after_prefix).map_err(|_| {
                format!(
                    "Resolution of specifier {normalized_specifier:?} failed relative to import map address"
                )
            })?;
            if !resolved.to_string().starts_with(&resolution_url.to_string()) {
                return Err(format!(
                    "Module specifier {normalized_specifier:?} backtracks above its import map prefix {specifier_key:?}"
                ));
            }
            return Ok(Some(resolved));
        }
    }
    Ok(None)
}

impl ImportMap {
    fn merge(&mut self, incoming: ImportMap) {
        merge_specifier_map(&mut self.imports, incoming.imports);
        let mut scopes_added = false;
        for (scope_prefix, scope_imports) in incoming.scopes {
            if let Some((_, existing_scope)) =
                self.scopes.iter_mut().find(|(p, _)| p == &scope_prefix)
            {
                merge_specifier_map(existing_scope, scope_imports);
            } else {
                self.scopes.push((scope_prefix, scope_imports));
                scopes_added = true;
            }
        }
        if scopes_added {
            self.scopes
                .sort_by(|(a, _), (b, _)| cmp_import_map_keys_desc(a, b));
        }
    }
}

type Finished = (
    usize,
    Transfer,
    Result<HttpResponse, String>,
    Option<Result<Module, String>>,
);

/// Embedder-provided parser pool for background module pre-parse jobs.
pub(crate) type ModuleParsePool =
    Arc<dyn Fn(Box<dyn FnOnce() + Send + 'static>) + Send + Sync>;

// A parsed module crosses the pre-parse thread into the document thread.
const _: () = {
    fn assert_send<T: Send + 'static>() {}
    let _ = assert_send::<Module>;
};

/// Parses a fetched JavaScript module source for background pre-parse. The
/// raw parser message is formatted on the document thread, exactly like a
/// local parse; BOM handling mirrors `parse_module_at`.
fn pre_parse_module_source(
    body: &[u8],
    source_url: &str,
    max_ast_bytes: usize,
) -> Result<Module, String> {
    let text = String::from_utf8_lossy(body);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    parser::parse_with_url_budget(text, Some(source_url), max_ast_bytes)
}

/// Delivers a fetched module to the document thread. Large JavaScript
/// sources are pre-parsed on the embedder's parser pool (when installed) so
/// parsing never blocks the document thread; every other kind, MIME and
/// error path is handed over exactly as before.
#[allow(clippy::too_many_arguments)]
fn send_module_fetch(
    tx: &mpsc::Sender<Finished>,
    background: Option<&ModuleParsePool>,
    id: usize,
    info: Transfer,
    response: Result<HttpResponse, String>,
    kind: ModuleType,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    max_ast_bytes: usize,
) {
    let Ok(r) = response else {
        let _ = tx.send((id, info, response, None));
        if let Some(wake) = waker {
            wake();
        }
        return;
    };
    let mime = r.content_type().unwrap_or("");
    // Skip pre-parse for sources the document thread would reject anyway
    // (`MAX_SOURCE_BYTES`, checked there against the aggregate budget):
    // parsing them would only occupy the shared parser pool.
    let js_preparse = background.is_some()
        && (200..300).contains(&r.status)
        && kind == ModuleType::JavaScript
        && r.body.len() < MAX_SOURCE_BYTES
        && r.body.len() >= 4096
        && javascript_mime(mime)
        && !mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/wasm");
    if !js_preparse {
        let _ = tx.send((id, info, Ok(r), None));
        if let Some(wake) = waker {
            wake();
        }
        return;
    }
    let pool = background.expect("checked above");
    let url = r.final_url.clone();
    let tx = tx.clone();
    let job = move || {
        let url = url.to_string();
        let parsed = pre_parse_module_source(&r.body, &url, max_ast_bytes);
        let _ = tx.send((id, info, Ok(r), Some(parsed)));
        if let Some(wake) = waker {
            wake();
        }
    };
    pool(Box::new(job));
}
pub(super) struct ModuleMap {
    by_url: HashMap<(crate::realms::RealmId, String, ModuleType), usize>,
    #[cfg(feature = "conformance")]
    fixtures: Option<Rc<HashMap<String, Vec<u8>>>>,
    entries: Vec<Entry>,
    free_slots: Vec<usize>,
    in_flight: HashSet<usize>,
    aliases: HashMap<EnvId, HashMap<String, Binding>>,
    namespaces: HashMap<ObjId, HashMap<String, Binding>>,
    import_maps: HashMap<crate::realms::RealmId, ImportMap>,
    deferred: HashMap<NodeId, usize>,
    jobs: VecDeque<(Target, usize)>,
    queue: VecDeque<usize>,
    active: usize,
    bytes: usize,
    activity_gen: u64,
    tx: mpsc::Sender<Finished>,
    rx: mpsc::Receiver<Finished>,
    owner: Arc<()>,
}
impl Default for ModuleMap {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            by_url: HashMap::new(),
            #[cfg(feature = "conformance")]
            fixtures: None,
            entries: Vec::new(),
            free_slots: Vec::new(),
            in_flight: HashSet::new(),
            aliases: HashMap::new(),
            namespaces: HashMap::new(),
            import_maps: HashMap::new(),
            deferred: HashMap::new(),
            jobs: VecDeque::new(),
            queue: VecDeque::new(),
            active: 0,
            bytes: 0,
            activity_gen: 0,
            tx,
            rx,
            owner: Arc::new(()),
        }
    }
}

pub use ferrum_net::javascript_mime;

impl ModuleMap {
    fn trace_entry(e: &Entry, obj: &mut impl FnMut(ObjId), env: &mut impl FnMut(EnvId)) {
        if let Some(JsVal::Object(reason)) = e.error {
            obj(reason);
        }
        if let Some(r) = &e.record {
            obj(r.namespace);
            if let Some(o) = r.source {
                obj(o)
            }
            if let Some(o) = r.deferred {
                obj(o)
            }
            env(r.env);
            if let Some(p) = r.evaluation {
                obj(p);
            }
        }
    }
    pub(super) fn pinned_nodes(&self, out: &mut std::collections::HashSet<NodeId>) {
        out.extend(self.deferred.keys().copied());
        for (target, _) in &self.jobs {
            if let Target::Script(node) = target {
                out.insert(*node);
            }
        }
    }

    pub(super) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.deferred.retain(|node, _| !freed.contains(node));
        self.jobs.retain(|(target, _)| match target {
            Target::Script(node) => !freed.contains(node),
            Target::Promise(..) => true,
        });
    }

    pub(super) fn trace(&self, mut obj: impl FnMut(ObjId), mut env: impl FnMut(EnvId)) {
        for e in &self.entries {
            if e.realm == 0 {
                Self::trace_entry(e, &mut obj, &mut env);
            }
        }
        for (target, _) in &self.jobs {
            if let Target::Promise(p, _) = target {
                obj(*p);
            }
        }
    }
    pub(super) fn trace_realm(
        &self,
        realm: crate::realms::RealmId,
        mut obj: impl FnMut(ObjId),
        mut env: impl FnMut(EnvId),
    ) {
        if realm == 0 {
            return;
        }
        for e in &self.entries {
            if e.realm == realm {
                Self::trace_entry(e, &mut obj, &mut env);
            }
        }
    }
    pub(super) fn discard_realm(&mut self, realm: crate::realms::RealmId) {
        if realm == 0 {
            return;
        }
        let entries = &self.entries;
        self.deferred.retain(|_, id| entries[*id].realm != realm);
        self.jobs.retain(|(_, id)| entries[*id].realm != realm);
        self.queue.retain(|id| entries[*id].realm != realm);
        self.by_url.retain(|(r, _, _), _| *r != realm);
        self.import_maps.remove(&realm);
    }
    pub(super) fn sweep_realms(&mut self, realm_marked: &[bool]) {
        let mut reclaimed = false;
        for (id, e) in self.entries.iter_mut().enumerate() {
            if e.realm == 0 || realm_marked.get(e.realm as usize).copied().unwrap_or(false) {
                continue;
            }
            if self.in_flight.contains(&id) {
                continue;
            }
            if let Some(r) = e.record.take() {
                self.aliases.remove(&r.env);
                self.namespaces.remove(&r.namespace);
                reclaimed = true;
            }
            if e.error.take().is_some() {
                reclaimed = true;
            }
            e.fetch_failed = false;
            if !self.free_slots.contains(&id) {
                self.free_slots.push(id);
            }
        }
        if reclaimed {
            self.by_url
                .retain(|(r, _, _), _| *r == 0 || realm_marked.get(*r as usize).copied().unwrap_or(false));
            self.import_maps
                .retain(|r, _| *r == 0 || realm_marked.get(*r as usize).copied().unwrap_or(false));
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.active > 0
            || !self.queue.is_empty()
            || !self.jobs.is_empty()
            || !self.deferred.is_empty()
    }
    fn resolve(
        &self,
        realm: crate::realms::RealmId,
        base: &Url,
        spec: &str,
    ) -> Result<Url, String> {
        let base_url_str = base.to_string();
        let as_url = resolve_url_like_specifier(spec, base);
        let normalized_specifier = as_url
            .as_ref()
            .map(Url::to_string)
            .unwrap_or_else(|| spec.to_owned());

        if let Some(import_map) = self.import_maps.get(&realm) {
            for (scope_prefix, scope_imports) in &import_map.scopes {
                if (scope_prefix == &base_url_str
                    || (scope_prefix.ends_with('/')
                        && base_url_str.starts_with(scope_prefix.as_str())))
                    && let Some(resolved) = resolve_imports_match(
                        &normalized_specifier,
                        as_url.as_ref(),
                        scope_imports,
                    )?
                {
                    return Ok(resolved);
                }
            }

            if let Some(resolved) = resolve_imports_match(
                &normalized_specifier,
                as_url.as_ref(),
                &import_map.imports,
            )? {
                return Ok(resolved);
            }
        }

        if let Some(url) = as_url {
            return Ok(url);
        }

        Err(format!("Unresolved bare module specifier {spec:?}"))
    }
    fn allocate(
        &mut self,
        realm: crate::realms::RealmId,
        url: Url,
        options: Options,
        inline: bool,
    ) -> Result<usize, String> {
        if options.kind == ModuleType::Unsupported {
            return Err("Unsupported import attributes".into());
        }
        let key = (realm, url.to_string(), options.kind);
        if !inline && let Some(id) = self.by_url.get(&key) {
            if !options.integrity.is_empty()
                && options.integrity != self.entries[*id].options.integrity
            {
                return Err("Module identity has different integrity metadata".into());
            }
            return Ok(*id);
        }
        let live_entries = self.entries.len().saturating_sub(self.free_slots.len());
        if live_entries >= MAX_MODULES {
            return Err("Module count limit exceeded".into());
        }
        let transfer_id = if inline { 0 } else { next_net_request_id() };
        let queued_at = Instant::now();
        let entry = Entry {
            realm,
            base: url,
            options,
            record: None,
            error: None,
            transfer_id,
            queued_at,
            fetch_failed: false,
        };
        let id = if let Some(slot) = self.free_slots.pop() {
            self.entries[slot] = entry;
            slot
        } else {
            let id = self.entries.len();
            self.entries.push(entry);
            id
        };
        if !inline {
            self.by_url.insert(key, id);
            self.queue.push_back(id);
            self.activity_gen = self.activity_gen.wrapping_add(1);
        }
        Ok(id)
    }
    fn record(&self, id: usize) -> &Record {
        self.entries[id].record.as_ref().unwrap()
    }

    fn exported_names(&self, root: usize) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let r = self.record(id);
            for e in &r.program.exports {
                if root == id || e.name != "default" {
                    out.insert(e.name.clone());
                }
            }
            for &dep in &r.program.stars {
                stack.push(r.dependencies[dep]);
            }
        }
        out
    }
    fn resolve_export(
        &self,
        id: usize,
        name: &str,
        seen: &mut HashSet<(usize, String)>,
    ) -> Option<Binding> {
        if ferrum_platform::stack_is_low()
            || seen.len() >= MAX_MODULES
            || !seen.insert((id, name.into()))
        {
            return None;
        }
        let r = self.record(id);
        let binding = |idx: usize, name: Option<&str>, seen: &mut HashSet<_>| {
            let dep = r.dependencies[idx];
            if let Some(key) = name {
                self.resolve_export(dep, key, seen)
            } else {
                self.namespace_binding(dep, r.program.requests[idx].2)
            }
        };
        if let Some(e) = r.program.exports.iter().find(|e| e.name == name) {
            if let Some(from) = e.from {
                return binding(from, e.local.as_deref(), seen);
            }
            let local = e.local.as_deref()?;
            if let Some(i) = r.program.imports.iter().find(|i| i.local == local) {
                return binding(i.from, i.name.as_deref(), seen);
            }
            return Some(Binding::Local(r.env, local.into()));
        }
        if name == "default" {
            return None;
        }
        let mut found = None;
        for &idx in &r.program.stars {
            if let Some(b) = binding(idx, Some(name), seen) {
                if found.as_ref().is_some_and(|prev| prev != &b) {
                    return None;
                }
                found = Some(b);
            }
        }
        found
    }
    #[inline]
    pub(super) fn alias(&self, env: EnvId, name: &str) -> bool {
        !self.aliases.is_empty() && self.aliases.get(&env).is_some_and(|m| m.contains_key(name))
    }
}

impl JsRuntime {
    fn binding_value(&mut self, b: Binding) -> Result<JsVal, JsVal> {
        match b {
            Binding::Namespace(id) => Ok(JsVal::Object(id)),
            Binding::Deferred(id) => Ok(JsVal::Object(self.deferred_namespace(id))),
            Binding::Local(env, name) => self.envs[env.0]
                .bindings
                .get(&name)
                .filter(|v| !v.uninitialized)
                .map(|v| v.val.clone())
                .ok_or_else(|| {
                    self.throw_str(format!(
                        "ReferenceError: Cannot access '{name}' before initialization"
                    ))
                }),
        }
    }
    pub(super) fn import_value(&mut self, env: EnvId, name: &str) -> Option<Result<JsVal, JsVal>> {
        let b = self.modules.aliases.get(&env)?.get(name)?.clone();
        Some(self.binding_value(b))
    }
    pub(super) fn namespace_value(&mut self, id: ObjId, key: &str) -> Option<Result<JsVal, JsVal>> {
        if let Err(e) = self.trigger_deferred(id, Some(key)) {
            return Some(Err(e));
        }
        let id = if let ObjectKind::ModuleNamespace { deferred: Some(i) } = self.heap[id.0].kind {
            if key == "then" {
                return None;
            }
            self.modules.record(i).namespace
        } else {
            id
        };
        let b = self.modules.namespaces.get(&id)?.get(key)?.clone();
        Some(self.binding_value(b))
    }
    fn is_json_object(&self, val: &JsVal) -> Option<ObjId> {
        let JsVal::Object(id) = *val else {
            return None;
        };
        matches!(self.heap[id.0].kind, ObjectKind::Ordinary).then_some(id)
    }

    fn normalize_specifier_map(&self, map_id: ObjId, base_url: &Url) -> SpecifierMap {
        let mut normalized: HashMap<String, Option<Url>> = HashMap::new();
        for (raw_key, slot) in &self.heap[map_id.0].props {
            let key = json_prop_key(raw_key.as_ref());
            let Some(normalized_key) = normalize_specifier_key(&key, base_url) else {
                continue;
            };
            let resolved = match &slot.value {
                JsVal::Str(path) => match resolve_url_like_specifier(path.as_ref(), base_url) {
                    Some(url) if !normalized_key.ends_with('/') || url.to_string().ends_with('/') => {
                        Some(url)
                    }
                    _ => None,
                },
                _ => None,
            };
            normalized.insert(normalized_key, resolved);
        }
        let mut sorted: SpecifierMap = normalized.into_iter().collect();
        sorted.sort_by(|(a, _), (b, _)| cmp_import_map_keys_desc(a, b));
        sorted
    }

    fn normalize_scopes(
        &self,
        scopes_id: ObjId,
        base_url: &Url,
    ) -> Result<Vec<(String, SpecifierMap)>, ()> {
        let mut normalized: HashMap<String, SpecifierMap> = HashMap::new();
        for (raw_prefix, slot) in &self.heap[scopes_id.0].props {
            let Some(potential_map) = self.is_json_object(&slot.value) else {
                return Err(());
            };
            let prefix_key = json_prop_key(raw_prefix.as_ref());
            let Ok(prefix_url) = base_url.join(&prefix_key) else {
                continue;
            };
            let specifier_map = self.normalize_specifier_map(potential_map, base_url);
            normalized.insert(prefix_url.to_string(), specifier_map);
        }
        let mut sorted: Vec<(String, SpecifierMap)> = normalized.into_iter().collect();
        sorted.sort_by(|(a, _), (b, _)| cmp_import_map_keys_desc(a, b));
        Ok(sorted)
    }

    pub fn register_import_map(&mut self, source: &str) {
        let Ok(parsed) = json_parse_str(self, source) else {
            return;
        };
        let Some(root_id) = self.is_json_object(&parsed) else {
            return;
        };
        let base_url = self.document_base_url.clone();
        let imports_val = self.heap[root_id.0]
            .props
            .get("imports")
            .map(|s| s.value.clone());
        let scopes_val = self.heap[root_id.0]
            .props
            .get("scopes")
            .map(|s| s.value.clone());

        let imports = if let Some(val) = imports_val {
            let Some(map_id) = self.is_json_object(&val) else {
                return;
            };
            self.normalize_specifier_map(map_id, &base_url)
        } else {
            Vec::new()
        };

        let scopes = if let Some(val) = scopes_val {
            let Some(scopes_id) = self.is_json_object(&val) else {
                return;
            };
            let Ok(normalized_scopes) = self.normalize_scopes(scopes_id, &base_url) else {
                return;
            };
            normalized_scopes
        } else {
            Vec::new()
        };

        let realm = self.realms.current;
        self.modules
            .import_maps
            .entry(realm)
            .or_default()
            .merge(ImportMap { imports, scopes });
    }
    fn parse_module(&mut self, id: usize, text: &str) -> Result<(), JsVal> {
        self.parse_module_at(id, text, (1, 1))
    }

    /// `parse_module` with an optional background-parsed program. Byte
    /// accounting and BOM handling stay identical to the local path, and a
    /// raw parser message is formatted here exactly like a local parse.
    fn parse_module_pre(
        &mut self,
        id: usize,
        text: &str,
        pre_parsed: Option<Result<Module, String>>,
    ) -> Result<(), JsVal> {
        self.module_bytes(text.len())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (program, data) = match pre_parsed {
            Some(Ok(program)) => (program, None),
            Some(Err(msg)) => {
                return Err(self.throw_str(crate::parser::format_compile_error(&msg).into_owned()));
            }
            None => self.read_module_source(id, text)?,
        };
        if let Some(origin) = &program.origin {
            origin.set_ast_budget(self.current_ast_budget());
            self.bind_profile_source(origin, 1, 1);
        }
        self.create_record(id, program, data, None)
    }

    fn parse_module_at(&mut self, id: usize, text: &str, position: (u32, u32)) -> Result<(), JsVal> {
        self.module_bytes(text.len())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (program, data) = self.read_module_source(id, text)?;
        if let Some(origin) = &program.origin {
            origin.set_ast_budget(self.current_ast_budget());
            self.bind_profile_source(origin, position.0, position.1);
        }
        self.create_record(id, program, data, None)
    }

    fn module_bytes(&mut self, len: usize) -> Result<(), JsVal> {
        self.modules.bytes = self.modules.bytes.saturating_add(len);
        if self.modules.bytes > MAX_SOURCE_BYTES {
            return Err(self.throw_str("RangeError: module source size limit exceeded"));
        }
        Ok(())
    }

    fn create_record(
        &mut self,
        id: usize,
        mut program: Module,
        data: Option<JsVal>,
        source: Option<ObjId>,
    ) -> Result<(), JsVal> {
        if program.requests.len() > MAX_MODULES {
            return Err(self.throw_str("RangeError: too many module requests"));
        }
        let base = self.modules.entries[id].base.clone();
        let env = self.alloc_env(Some(self.global_env), true);
        self.envs[env.0].strict = true;
        self.retain_scope(env);
        let namespace = self.alloc_obj(None, ObjectKind::ModuleNamespace { deferred: None });
        let import = self.import_function(JsVal::Number(id as f64), &base);
        self.define_var(env, "import", import, VarKind::Const);
        self.hoist_declarations(&program.body, env)?;
        if let Some(value) = data {
            self.define_var(env, "*default*", value, VarKind::Const);
        }
        let code = coroutine::ModuleCode::prepare(
            self,
            std::mem::take(&mut program.body),
            program.origin.take(),
        )?;
        self.modules.entries[id].record = Some(Record {
            program,
            dependencies: Vec::new(),
            executing: false,
            has_await: code.async_module(),
            code: Some(code),
            source,
            deferred: None,
            namespace,
            env,
            linked: false,
            evaluation: None,
        });
        Ok(())
    }
    fn link_module(&mut self, id: usize) -> Result<(), String> {
        let r = self.modules.record(id);
        if r.linked {
            return Ok(());
        }
        let mut aliases = HashMap::new();
        for i in &r.program.imports {
            let dep = r.dependencies[i.from];
            let b = if let Some(name) = &i.name {
                self.modules
                    .resolve_export(dep, name, &mut HashSet::new())
                    .ok_or_else(|| format!("Module does not provide export '{name}'"))?
            } else {
                self.modules
                    .namespace_binding(dep, r.program.requests[i.from].2)
                    .ok_or_else(|| "No module source object".to_owned())?
            };
            aliases.insert(i.local.clone(), b);
        }
        if let Some(source) = r.source {
            self.check_wasm_imports(id, source)?;
        }
        let mut values = HashMap::new();
        for name in self.modules.exported_names(id) {
            if let Some(b) = self.modules.resolve_export(id, &name, &mut HashSet::new()) {
                values.insert(symbols::escape(&name).into_owned(), b);
            } else if r.program.exports.iter().any(|e| e.name == name) {
                return Err(format!("Unresolved re-export '{name}'"));
            }
        }
        let ns = r.namespace;
        let env = r.env;
        let mut names: Vec<_> = values.keys().collect();
        names.sort_unstable_by(|a, b| {
            symbols::ordinary(a)
                .encode_utf16()
                .cmp(symbols::ordinary(b).encode_utf16())
        });
        for name in names {
            let mut slot = PropSlot::data(JsVal::Undefined);
            slot.configurable = false;
            self.heap[ns.0].put(name, slot);
        }
        let mut tag = PropSlot::data(JsVal::str("Module"));
        tag.enumerable = false;
        tag.writable = false;
        tag.configurable = false;
        self.heap[ns.0].put("@@toStringTag", tag);
        self.heap[ns.0].extensible = false;
        self.modules.aliases.insert(env, aliases);
        self.modules.namespaces.insert(ns, values);
        self.modules.entries[id].record.as_mut().unwrap().linked = true;
        Ok(())
    }

    // The initial request has already passed the worker-specific
    // destination, MIME and CSP checks. Dependencies use this realm's
    // ordinary module loader. Do not fetch the entry a second time.
    pub(crate) fn worker_module(&mut self, source:&str, credentials:Credentials) -> Result<usize,JsVal> {
        let realm = self.realms.current;
        let url = self.document_base_url.clone();
        let options = Options { credentials, ..Default::default() };
        let root = self.modules.allocate(realm, url.clone(), options, true).map_err(|e| self.throw_str(e))?;
        self.modules.by_url.insert((realm, url.to_string(), ModuleType::JavaScript), root);
        self.parse_module(root, source)?;
        self.pump_modules();
        Ok(root)
    }

    pub(crate) fn poll_worker_module(&mut self, root:usize) -> Result<bool,JsVal> {
        Ok(self.evaluate_module(root)?.is_some())
    }

    fn link_graph(&mut self, root: usize) -> Result<Option<Vec<usize>>, JsVal> {
        let Some(order) = self.loaded_graph(root)? else {
            return Ok(None);
        };
        for &id in &order {
            if let Err(e) = self.link_module(id) {
                let error = self.throw_str(format!("SyntaxError: {e}"));
                self.modules.entries[id].error = Some(error.clone());
                return Err(error);
            }
        }
        Ok(Some(order))
    }
    fn evaluate_module(&mut self, root: usize) -> Result<Option<ObjId>, JsVal> {
        self.module_phase(root, Phase::Evaluation)
    }
    fn import_function(&mut self, base: JsVal, url: &Url) -> JsVal {
        let target = self.alloc_native_fn("import", dynamic_import);
        let f = self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::bound(target, base.clone(), Vec::new())),
        );
        let meta = self.alloc_obj(None, ObjectKind::Ordinary);
        self.set_prop_raw(meta, "url", JsVal::str(url.to_string()));
        let resolve_target = self.alloc_native_fn("resolve", import_meta_resolve);
        self.heap[resolve_target.0].constructible = false;
        let resolve = self.alloc_obj(
            Some(self.function_proto),
            ObjectKind::Function(JsFunction::bound(resolve_target, base.clone(), Vec::new())),
        );
        self.heap[resolve.0].native_length = 1;
        let mut len_slot = PropSlot::data(JsVal::Number(1.0));
        len_slot.writable = false;
        len_slot.enumerable = false;
        len_slot.configurable = true;
        self.heap[resolve.0].put("length", len_slot);
        let mut name_slot = PropSlot::data(JsVal::str("resolve"));
        name_slot.writable = false;
        name_slot.enumerable = false;
        name_slot.configurable = true;
        self.heap[resolve.0].put("name", name_slot);
        self.set_prop_raw(meta, "resolve", JsVal::Object(resolve));
        self.set_prop_raw(f, "meta", JsVal::Object(meta));
        for (name, handler) in [
            ("source", dynamic_source as NativeFn),
            ("defer", dynamic_defer),
        ] {
            let handler = self.alloc_native_fn(name, handler);
            let wrapper = self.alloc_obj(
                Some(self.function_proto),
                ObjectKind::Function(JsFunction::bound(handler, base.clone(), Vec::new())),
            );
            self.set_prop_raw(f, name, JsVal::Object(wrapper));
        }
        JsVal::Object(f)
    }
    pub(super) fn classic_import(&mut self) -> JsVal {
        let base = self
            .current_script
            .and_then(|id| self.doc.get_attribute(id, "src"))
            .and_then(|src| self.document_base_url.join(&src).ok())
            .unwrap_or_else(|| self.document_base_url.clone());
        self.import_function(JsVal::str(base.to_string()), &base)
    }
    fn module_error(&mut self, reason: String) {
        self.push_console_entry(ConsoleEntry {
            level: LogLevel::Error,
            text: format!("Module error: {reason}"),
        });
    }
    fn module_graph_fetch_failed(&self, root: usize) -> bool {
        let mut seen = HashSet::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            if !seen.insert(i) {
                continue;
            }
            let entry = &self.modules.entries[i];
            if entry.fetch_failed {
                return true;
            }
            if let Some(r) = &entry.record {
                for (&child, req) in r.dependencies.iter().zip(&r.program.requests) {
                    if req.2 != Phase::Source || self.modules.entries[child].fetch_failed {
                        stack.push(child);
                    }
                }
            }
        }
        false
    }
    fn finish_module(&mut self, target: Target, id: usize) -> bool {
        let realm = self.modules.entries[id].realm;
        if realm != 0 && (!self.realms.is_active(realm) || !self.realms.scripts_allowed(realm)) {
            return true;
        }
        let mod_label = perf::shorten_url_tail(&self.modules.entries[id].base.to_string());
        let finished = self.with_perf_stage(
            PerfStage::JsEval,
            move |_| format!("module: {mod_label}"),
            |rt| {
                rt.with_realm(realm, |rt| {
                    if let Target::Script(nid) = target {
                        let graph_ready = match rt.loaded_graph(id) {
                            Ok(Some(_)) => true,
                            Ok(None) => false,
                            Err(_) => true,
                        };
                        if !graph_ready {
                            return false;
                        }
                        let already_evaluating = rt.modules.entries[id]
                            .record
                            .as_ref()
                            .is_some_and(|r| r.evaluation.is_some());
                        if !already_evaluating && !rt.script_can_execute_in_current_doc(nid) {
                            return true;
                        }
                    }
                    let result = match target {
                        Target::Promise(_, phase) => rt.module_phase(id, phase),
                        Target::Script(_) => {
                            let saved = rt.push_current_script(None);
                            let res = rt.evaluate_module(id);
                            rt.pop_current_script(saved);
                            res
                        }
                    };
                    if matches!(&result, Ok(None)) {
                        return false;
                    }
                    if crate::interrupt::requested() {
                        // Retain interrupted dynamic import jobs in `modules.jobs` so a
                        // following `stop_modules()` rejects their promises (or a resumed
                        // uncancelled turn settles them) instead of stranding them pending.
                        return !matches!(target, Target::Promise(_, _));
                    }
                    match target {
                        Target::Promise(p, _) => match result {
                            Ok(Some(ns)) => rt.settle_promise(p, JsVal::Object(ns), false),
                            Err(reason) => rt.settle_promise(p, reason, true),
                            _ => {}
                        },
                        Target::Script(nid) => {
                            let external = rt
                                .doc
                                .as_element(nid)
                                .and_then(crate::web_apis::script_source_attr)
                                .is_some();
                            let fetch_failed = rt.module_graph_fetch_failed(id);
                            let event_name = match result {
                                Err(e) if fetch_failed => {
                                    let message = rt.format_console_val(&e, 0);
                                    rt.module_error(message);
                                    Some("error")
                                }
                                Err(e) => {
                                    rt.report_exception(e);
                                    external.then_some("load")
                                }
                                Ok(_) => external.then_some("load"),
                            };
                            if let Some(name) = event_name {
                                crate::dispatch_dom_event(
                                    rt,
                                    Some(nid),
                                    crate::DomEventInit {
                                        event_type: name.into(),
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                    }
                    rt.drain_microtasks_reclaiming();
                    if rt.allocs_since_gc >= 65_536 {
                        rt.maybe_collect_garbage();
                    }
                    true
                })
            },
        );
        finished
    }
    pub fn module_is_deferred(&self, nid: NodeId) -> bool {
        self.modules.deferred.contains_key(&nid)
    }
    pub fn execute_deferred_module(&mut self, nid: NodeId) -> bool {
        let Some(&id) = self.modules.deferred.get(&nid) else {
            return true;
        };
        let finished = self.finish_module(Target::Script(nid), id);
        if finished {
            self.modules.deferred.remove(&nid);
        }
        finished
    }
    pub fn queue_module(
        &mut self,
        nid: NodeId,
        source: Option<Url>,
        code: &str,
        defer: bool,
    ) -> bool {
        self.queue_module_inner(nid, source, code, defer, true)
    }
    pub(crate) fn queue_module_inner(
        &mut self,
        nid: NodeId,
        source: Option<Url>,
        code: &str,
        defer: bool,
        parser_inserted: bool,
    ) -> bool {
        self.record_script_prepared(nid);
        let realm = self.realms.current;
        let options = Options {
            kind: ModuleType::JavaScript,
            credentials: if self
                .doc
                .get_attribute(nid, "crossorigin")
                .is_some_and(|v| v.eq_ignore_ascii_case("use-credentials"))
            {
                Credentials::Include
            } else {
                Credentials::SameOrigin
            },
            nonce: self.doc.get_attribute(nid, "nonce"),
            integrity: self.doc.get_attribute(nid, "integrity").unwrap_or_default(),
            parser_inserted,
            referrer: self
                .doc
                .get_attribute(nid, "referrerpolicy")
                .as_deref()
                .and_then(ReferrerPolicy::parse),
        };
        let inline = source.is_none();
        let base = source.unwrap_or_else(|| self.document_base_url.clone());
        if self.csp.as_ref().is_some_and(|p| {
            if inline {
                !p.allows_script_source(options.nonce.as_deref(), code)
            } else {
                !p.allows_script(
                    &self.base_url,
                    &base,
                    options.nonce.as_deref(),
                    &options.integrity,
                    options.parser_inserted,
                )
            }
        }) {
            self.module_error("Blocked by CSP script-src".into());
            return false;
        }
        let id = match self.modules.allocate(realm, base, options, inline) {
            Ok(id) => id,
            Err(e) => {
                self.module_error(e);
                return false;
            }
        };
        if inline {
            let position = self.doc.script_positions.get(&nid).copied().unwrap_or((1, 1));
            if let Err(e) = self.parse_module_at(id, code, position) {
                self.modules.entries[id].error = Some(e);
            }
        }
        if defer {
            self.modules.deferred.insert(nid, id);
        } else {
            self.modules.jobs.push_back((Target::Script(nid), id));
        }
        self.pump_modules();
        true
    }
    pub fn modules_pending(&self) -> bool {
        self.modules.busy()
    }
    pub(crate) fn modules_active_count(&self) -> usize {
        self.modules.in_flight.len() + self.modules.queue.len()
    }
    pub(crate) fn modules_activity_gen(&self) -> u64 {
        self.modules.activity_gen
    }
    pub(crate) fn collect_active_module_transfers(&self, out: &mut Vec<Transfer>) {
        for &id in &self.modules.in_flight {
            let e = &self.modules.entries[id];
            let req = HttpRequest::subresource_get(e.base.clone(), &self.base_url);
            let mut t = Transfer::with_id_and_kind(
                e.transfer_id,
                &req,
                TransferKind::Module,
                TransferState::Pending,
                e.queued_at,
            );
            t.duration_ms = e.queued_at.elapsed().as_millis() as u64;
            out.push(t);
        }
        for &id in &self.modules.queue {
            let e = &self.modules.entries[id];
            let req = HttpRequest::subresource_get(e.base.clone(), &self.base_url);
            let mut t = Transfer::with_id_and_kind(
                e.transfer_id,
                &req,
                TransferKind::Module,
                TransferState::Queued,
                e.queued_at,
            );
            t.duration_ms = e.queued_at.elapsed().as_millis() as u64;
            out.push(t);
        }
    }
    /// Cancels all pending/in-flight ES module fetches and deferred evaluations
    /// (e.g. when the user stops page loading). Already-evaluated modules remain valid.
    pub fn stop_modules(&mut self) {
        let mut aborted: Vec<usize> = self
            .modules
            .in_flight
            .iter()
            .copied()
            .chain(self.modules.queue.iter().copied())
            .collect();
        aborted.sort_unstable();
        aborted.dedup();
        for id in aborted {
            if let Some(e) = self.modules.entries.get(id)
                && e.transfer_id != 0
            {
                let req = HttpRequest::subresource_get(e.base.clone(), &self.base_url);
                let t = Transfer::with_id_and_kind(
                    e.transfer_id,
                    &req,
                    TransferKind::Module,
                    TransferState::Pending,
                    e.queued_at,
                )
                .cancel(e.queued_at);
                self.transfers.push(t);
            }
        }
        self.modules.activity_gen = self.modules.activity_gen.wrapping_add(1);
        self.modules.owner = Arc::new(());
        let (tx, rx) = mpsc::channel();
        self.modules.tx = tx;
        self.modules.rx = rx;
        self.modules.active = 0;
        self.modules.in_flight.clear();
        self.modules.queue.clear();
        self.modules.deferred.clear();
        // Reject outstanding dynamic `import()` promises so surviving page
        // `.catch()` / `.finally()` handlers and awaiting callers can recover.
        let jobs = std::mem::take(&mut self.modules.jobs);
        for (target, id) in jobs {
            if let Target::Promise(p, _) = target {
                let realm = self.modules.entries[id].realm;
                if self.realms.meta(realm).is_some() {
                    self.with_realm(realm, |rt| {
                        let reason = rt.throw_str("AbortError: Module loading stopped");
                        rt.settle_promise(p, reason, true);
                    });
                }
            }
        }
        // Reset dependency lists on parsed-but-unlinked records so a later
        // dynamic import cleanly re-expands and re-fetches cancelled children.
        for entry in &mut self.modules.entries {
            if let Some(r) = &mut entry.record
                && !r.linked
                && r.evaluation.is_none()
            {
                r.dependencies.clear();
            }
        }
        let entries = &self.modules.entries;
        self.modules
            .by_url
            .retain(|_, id| entries[*id].record.is_some() || entries[*id].error.is_some());
        // Reclaim canceled unfinished slots so retrying stopped imports does
        // not double-charge against `MAX_MODULES`, while preserving live IDs.
        self.modules.free_slots.clear();
        for (id, entry) in self.modules.entries.iter().enumerate() {
            if entry.record.is_none() && entry.error.is_none() {
                self.modules.free_slots.push(id);
            }
        }
    }
    fn pump_modules(&mut self) {
        while self.modules.active < MAX_RUNNING {
            let Some(id) = self.modules.queue.pop_front() else {
                break;
            };
            let realm = self.modules.entries[id].realm;
            if realm != 0 && !self.realms.is_active(realm) {
                continue;
            }
            #[cfg(feature = "conformance")]
            if self.modules.fixtures.is_some() {
                self.load_conformance_fixture(id);
                continue;
            }
            self.modules.active += 1;
            self.modules.in_flight.insert(id);
            self.modules.activity_gen = self.modules.activity_gen.wrapping_add(1);
            let entry = &self.modules.entries[id];
            let url = entry.base.clone();
            let opts = entry.options.clone();
            let kind = opts.kind;
            let transfer_id = entry.transfer_id;
            let started = entry.queued_at;
            let origin = self.base_url.clone();
            let policy = self.realms.csp_for(realm, &self.csp).cloned();
            let http = self.http_client.clone();
            let tx = self.modules.tx.clone();
            let waker = self.requests.net_waker.clone();
            let background = self.module_preparse_pool.clone();
            let max_ast_bytes = self.current_ast_budget();
            let alive = Arc::downgrade(&self.modules.owner);
            let transfer = Transfer::with_id_and_kind(
                transfer_id,
                &HttpRequest::subresource_get(url.clone(), &origin),
                TransferKind::Module,
                TransferState::Pending,
                started,
            );
            ferrum_net::dispatch_http(
                move || {
                    if alive.upgrade().is_none() {
                        return Err("Page closed".into());
                    }
                    let mut req = HttpRequest::subresource_get(url, &origin);
                    req.integrity = opts.integrity;
                    req.referrer_policy = opts.referrer;
                    req.resource = Some(ferrum_net::ResourcePolicy {
                        kind: ferrum_net::ResourceKind::Script,
                        csp: policy,
                        nonce: opts.nonce,
                        parser_inserted: opts.parser_inserted,
                        cors: Some(opts.credentials),
                    });
                    http.send(req)
                },
                move |response| {
                    let info = transfer.finish(&response, started);
                    send_module_fetch(
                        &tx,
                        background.as_ref(),
                        id,
                        info,
                        response,
                        kind,
                        waker,
                        max_ast_bytes,
                    );
                },
            );
        }
    }
    pub(super) fn tick_modules(&mut self) -> bool {
        let mut changed = false;
        while let Ok((id, info, result, pre_parsed)) = self.modules.rx.try_recv() {
            changed = true;
            self.modules.in_flight.remove(&id);
            self.modules.active -= 1;
            self.modules.activity_gen = self.modules.activity_gen.wrapping_add(1);
            let realm = self.modules.entries[id].realm;
            self.transfers.push(info);
            if realm != 0 && !self.realms.is_active(realm) {
                continue;
            }
            self.with_realm(realm, |rt| {
                if let Ok(response) = &result {
                    let initial = rt.modules.entries[id].base.to_string();
                    rt.record_resource(&initial, response, "script");
                }
                let evaluated = result
                    .map_err(|e| {
                        rt.modules.entries[id].fetch_failed = true;
                        rt.throw_str(format!("TypeError: {e}"))
                    })
                    .and_then(|r| {
                        if !(200..300).contains(&r.status) {
                            rt.modules.entries[id].fetch_failed = true;
                            return Err(rt.throw_str(format!(
                                "TypeError: HTTP {} while loading a module",
                                r.status
                            )));
                        }
                        let mime = r.content_type().unwrap_or("").to_owned();
                        rt.modules.entries[id].base = r.final_url;
                        rt.accept_module(id, &mime, &r.body, pre_parsed)
                    });
                if let Err(msg) = evaluated {
                    rt.modules.entries[id].error = Some(msg);
                }
            });
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (self.scroll_deadline.is_some()
                    && (crate::interrupt::yield_requested()
                        || self.scroll_deadline.is_some_and(|d| self.now_ms() >= d)))
            {
                break;
            }
        }
        self.pump_modules();
        // Imports made by an evaluating module are scheduled for a later turn.
        let mut jobs_done = false;
        for _ in 0..self.modules.jobs.len() {
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || (jobs_done
                    && self.scroll_deadline.is_some()
                    && (crate::interrupt::yield_requested()
                        || self.scroll_deadline.is_some_and(|d| self.now_ms() >= d)))
            {
                break;
            }
            let Some((target, id)) = self.modules.jobs.pop_front() else {
                break;
            };
            if self.finish_module(target, id) {
                jobs_done = true;
                changed = true;
                if let Target::Script(nid) = target
                    && self.modules.entries[id].realm != 0
                {
                    crate::realms::on_child_external_script_done(self, nid);
                }
            } else {
                self.modules.jobs.push_back((target, id));
                if crate::interrupt::requested() {
                    break;
                }
            }
        }
        if !crate::interrupt::requested() {
            changed |= crate::realms::tick_deferred_modules(self);
        }
        changed
    }
}

fn import_meta_resolve(rt: &mut JsRuntime, base: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = args.first().unwrap_or(&JsVal::Undefined);
    let spec = strings::as_text(rt, value)?;
    let (realm, url) = match base {
        JsVal::Number(i) if i >= 0.0 && (i as usize) < rt.modules.entries.len() => {
            let record = &rt.modules.entries[i as usize];
            (record.realm, record.base.clone())
        }
        JsVal::Str(s) => (
            rt.realms.current,
            Url::parse(&s).map_err(|e| rt.throw_str(format!("TypeError: {e}")))?,
        ),
        _ => (rt.realms.current, rt.document_base_url.clone()),
    };
    let resolved = rt
        .modules
        .resolve(realm, &url, &spec)
        .map_err(|e| rt.throw_str(format!("TypeError: {e}")))?;
    Ok(JsVal::str(resolved.to_string()))
}

fn dynamic_import(rt: &mut JsRuntime, base: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    import_phase(rt, base, args, Phase::Evaluation)
}
fn dynamic_source(rt: &mut JsRuntime, base: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    import_phase(rt, base, args, Phase::Source)
}
fn dynamic_defer(rt: &mut JsRuntime, base: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    import_phase(rt, base, args, Phase::Defer)
}
fn import_phase(
    rt: &mut JsRuntime,
    base: JsVal,
    args: &[JsVal],
    phase: Phase,
) -> Result<JsVal, JsVal> {
    let realm = rt.realms.current;
    let promise = rt.create_promise(PromiseState::Pending);
    let result = (|| {
        if rt.modules.jobs.len() >= MAX_MODULES {
            return Err(rt.throw_str("RangeError: too many pending imports"));
        }
        let value = args
            .first()
            .ok_or_else(|| rt.throw_str("TypeError: expected a module specifier"))?;
        let spec = strings::as_text(rt, value)?;
        let kind = rt.import_options(args.get(1))?;
        let (url, mut opts) = match base {
            JsVal::Number(i) if (i as usize) < rt.modules.entries.len() => {
                let record = &rt.modules.entries[i as usize];
                (record.base.clone(), record.options.clone())
            }
            JsVal::Str(s) => (
                Url::parse(&s).map_err(|e| rt.throw_str(format!("TypeError: {e}")))?,
                Options::default(),
            ),
            _ => (rt.document_base_url.clone(), Options::default()),
        };
        let u = rt
            .modules
            .resolve(realm, &url, &spec)
            .map_err(|e| rt.throw_str(format!("TypeError: {e}")))?;
        opts.kind = kind;
        opts.integrity.clear();
        opts.parser_inserted = false;
        rt.modules
            .allocate(realm, u, opts, false)
            .map_err(|e| rt.throw_str(format!("TypeError: {e}")))
    })();
    match result {
        Ok(id) => {
            rt.modules
                .jobs
                .push_back((Target::Promise(promise, phase), id));
            rt.pump_modules();
        }
        Err(e) => rt.settle_promise(promise, e, true),
    }
    Ok(JsVal::Object(promise))
}

#[cfg(test)]
mod import_map_tests {
    use super::*;

    fn runtime(base: &str) -> JsRuntime {
        JsRuntime::new(
            ferrum_html::parse_html("<!doctype html><body></body>"),
            Url::parse(base).unwrap(),
            ferrum_net::HttpClient::new(),
        )
    }

    fn resolve_str(rt: &JsRuntime, referrer: &str, spec: &str) -> Result<String, String> {
        let base = Url::parse(referrer).unwrap();
        rt.modules.resolve(0, &base, spec).map(|u| u.to_string())
    }

    #[test]
    fn import_map_wpt_fyi_lit_scopes_and_prefixes() {
        let mut rt = runtime("https://wpt.fyi/results/");
        rt.register_import_map(
            r#"{
                "imports": {
                    "lit": "/node_modules/lit/index.js"
                },
                "scopes": {
                    "/node_modules/lit/": {
                        "@lit/reactive-element": "/node_modules/@lit/reactive-element/reactive-element.js",
                        "lit-element/": "/node_modules/lit-element/",
                        "lit-html": "/node_modules/lit-html/lit-html.js",
                        "lit-html/": "/node_modules/lit-html/"
                    }
                }
            }"#,
        );

        assert_eq!(
            resolve_str(&rt, "https://wpt.fyi/views/wpt-app.js", "lit").unwrap(),
            "https://wpt.fyi/node_modules/lit/index.js"
        );
        assert!(
            resolve_str(
                &rt,
                "https://wpt.fyi/views/wpt-app.js",
                "@lit/reactive-element"
            )
            .is_err()
        );

        let lit = "https://wpt.fyi/node_modules/lit/index.js";
        assert_eq!(
            resolve_str(&rt, lit, "@lit/reactive-element").unwrap(),
            "https://wpt.fyi/node_modules/@lit/reactive-element/reactive-element.js"
        );
        assert_eq!(
            resolve_str(&rt, lit, "lit-html").unwrap(),
            "https://wpt.fyi/node_modules/lit-html/lit-html.js"
        );
        assert_eq!(
            resolve_str(&rt, lit, "lit-html/directive.js").unwrap(),
            "https://wpt.fyi/node_modules/lit-html/directive.js"
        );
        assert_eq!(
            resolve_str(&rt, lit, "lit-element/lit-element.js").unwrap(),
            "https://wpt.fyi/node_modules/lit-element/lit-element.js"
        );
        // Fallback from matching scope to top-level "imports".
        assert_eq!(
            resolve_str(&rt, lit, "lit").unwrap(),
            "https://wpt.fyi/node_modules/lit/index.js"
        );
        // Backtracking above prefix must be rejected.
        assert!(resolve_str(&rt, lit, "lit-html/../secret.js").is_err());
    }

    #[test]
    fn import_map_overlapping_scopes_nested_prefixes_and_relative_keys() {
        let mut rt = runtime("https://example.com/app/index.html");
        rt.register_import_map(
            r#"{
                "imports": {
                    "pkg": "/top/pkg.js",
                    "pkg/": "/top/pkg/",
                    "pkg/sub/": "/top/sub/",
                    "pkg/sub/exact.js": "/top/exact.js",
                    "shared": "/top/shared.js"
                },
                "scopes": {
                    "/app/": {
                        "pkg": "/app-scope/pkg.js",
                        "outer": "/app-scope/outer.js"
                    },
                    "./nested/": {
                        "pkg": "/nested-scope/pkg.js",
                        "pkg/": "/nested-scope/pkg/",
                        "pkg/sub/": "/nested-scope/sub/"
                    },
                    "nested/exact.js": {
                        "pkg": "/exact-scope/pkg.js"
                    }
                }
            }"#,
        );

        let exact = "https://example.com/app/nested/exact.js";
        let sibling = "https://example.com/app/nested/exact.js.map";
        let app_mod = "https://example.com/app/main.js";
        let root_mod = "https://example.com/other.js";

        // Exact scope URL matches exact referrer, NOT sibling with shared prefix.
        assert_eq!(
            resolve_str(&rt, exact, "pkg").unwrap(),
            "https://example.com/exact-scope/pkg.js"
        );
        assert_eq!(
            resolve_str(&rt, sibling, "pkg").unwrap(),
            "https://example.com/nested-scope/pkg.js"
        );
        // Unmatched key in inner scope falls through to next matching outer scope, then imports.
        assert_eq!(
            resolve_str(&rt, exact, "outer").unwrap(),
            "https://example.com/app-scope/outer.js"
        );
        assert_eq!(
            resolve_str(&rt, exact, "shared").unwrap(),
            "https://example.com/top/shared.js"
        );
        assert_eq!(
            resolve_str(&rt, app_mod, "pkg").unwrap(),
            "https://example.com/app-scope/pkg.js"
        );

        // Longest prefix wins inside nested scope and top-level imports.
        assert_eq!(
            resolve_str(&rt, sibling, "pkg/sub/a.js").unwrap(),
            "https://example.com/nested-scope/sub/a.js"
        );
        assert_eq!(
            resolve_str(&rt, sibling, "pkg/other.js").unwrap(),
            "https://example.com/nested-scope/pkg/other.js"
        );
        assert_eq!(
            resolve_str(&rt, root_mod, "pkg/sub/exact.js").unwrap(),
            "https://example.com/top/exact.js"
        );
        assert_eq!(
            resolve_str(&rt, root_mod, "pkg/sub/file.js").unwrap(),
            "https://example.com/top/sub/file.js"
        );
        assert_eq!(
            resolve_str(&rt, root_mod, "pkg/file.js").unwrap(),
            "https://example.com/top/pkg/file.js"
        );
    }

    #[test]
    fn import_map_invalid_entries_ignored_and_null_blocks_resolution() {
        let mut rt = runtime("https://example.com/dir/page.html");
        rt.register_import_map(
            r#"{
                "imports": {
                    "": "/ignored.js",
                    "good": "/good.js",
                    "bad-slash/": "/no-trailing-slash",
                    "bad-query/": "/dir/?q=1",
                    "bad-bare": "bare-address",
                    "bad-type": 123,
                    "blocked-top": null,
                    "fallback": "/top-fallback.js",
                    "prefix/": "/top-prefix/",
                    "/direct.js": null
                },
                "scopes": {
                    "http://[invalid": {
                        "x": "/x.js"
                    },
                    "/scoped/": {
                        "fallback": null,
                        "prefix/": null,
                        "ok": "/scoped-ok.js"
                    }
                }
            }"#,
        );

        let root = "https://example.com/app.js";
        let scoped = "https://example.com/scoped/mod.js";

        // Valid entries still resolve despite invalid sibling entries/scopes.
        assert_eq!(
            resolve_str(&rt, root, "good").unwrap(),
            "https://example.com/good.js"
        );
        assert_eq!(
            resolve_str(&rt, scoped, "ok").unwrap(),
            "https://example.com/scoped-ok.js"
        );
        assert_eq!(
            resolve_str(&rt, root, "fallback").unwrap(),
            "https://example.com/top-fallback.js"
        );
        assert_eq!(
            resolve_str(&rt, root, "prefix/a.js").unwrap(),
            "https://example.com/top-prefix/a.js"
        );

        // Invalid entries do not resolve.
        assert!(resolve_str(&rt, root, "bad-slash/x.js").is_err());
        assert!(resolve_str(&rt, root, "bad-query/x.js").is_err());
        assert!(resolve_str(&rt, root, "bad-bare").is_err());
        assert!(resolve_str(&rt, root, "bad-type").is_err());
        assert!(resolve_str(&rt, root, "blocked-top").is_err());

        // Null entries block fallback to outer scopes, top-level imports, and URL-like fallbacks.
        assert!(resolve_str(&rt, scoped, "fallback").is_err());
        assert!(resolve_str(&rt, scoped, "prefix/a.js").is_err());
        assert!(resolve_str(&rt, root, "/direct.js").is_err());
        assert!(resolve_str(&rt, scoped, "../direct.js").is_err());

        // Malformed whole maps are rejected atomically without disturbing existing mappings.
        rt.register_import_map("not json");
        rt.register_import_map("[]");
        rt.register_import_map(r#"{"imports":"bad","scopes":{"/s/":{"k":"/k.js"}}}"#);
        rt.register_import_map(r#"{"imports":{"never":"/never.js"},"scopes":{"/s/":"bad"}}"#);
        assert!(resolve_str(&rt, root, "never").is_err());
        assert_eq!(
            resolve_str(&rt, root, "good").unwrap(),
            "https://example.com/good.js"
        );
    }

    #[test]
    fn import_map_multiple_maps_merge_and_remap_url_like_specifiers() {
        let mut rt = runtime("https://example.com/base/page.html");
        rt.eval_script(
            "Object.prototype.imports = { polluted: '/evil.js' };\
             Object.prototype.scopes = { '/': { polluted: '/evil.js' } };",
        )
        .unwrap();

        rt.register_import_map(
            r#"{
                "imports": {
                    "first": "/v1.js",
                    "blocked": null,
                    "/legacy/mod.js": "/modern/mod.js"
                },
                "scopes": {
                    "/lib/": {
                        "dep": "/lib-v1.js"
                    }
                }
            }"#,
        );
        rt.register_import_map(
            r#"{
                "imports": {
                    "first": "/v2.js",
                    "blocked": "/unblock.js",
                    "second": "/second.js"
                },
                "scopes": {
                    "/lib/": {
                        "dep": "/lib-v2.js",
                        "extra": "/lib-extra.js"
                    },
                    "/lib/sub/": {
                        "dep": "/lib-sub.js"
                    }
                }
            }"#,
        );

        let root = "https://example.com/base/app.js";
        let lib = "https://example.com/lib/a.js";
        let lib_sub = "https://example.com/lib/sub/a.js";

        assert!(resolve_str(&rt, root, "polluted").is_err());
        assert_eq!(
            resolve_str(&rt, root, "first").unwrap(),
            "https://example.com/v1.js"
        );
        assert!(resolve_str(&rt, root, "blocked").is_err());
        assert_eq!(
            resolve_str(&rt, root, "second").unwrap(),
            "https://example.com/second.js"
        );
        assert_eq!(
            resolve_str(&rt, root, "../legacy/mod.js").unwrap(),
            "https://example.com/modern/mod.js"
        );
        assert_eq!(
            resolve_str(&rt, lib, "dep").unwrap(),
            "https://example.com/lib-v1.js"
        );
        assert_eq!(
            resolve_str(&rt, lib, "extra").unwrap(),
            "https://example.com/lib-extra.js"
        );
        assert_eq!(
            resolve_str(&rt, lib_sub, "dep").unwrap(),
            "https://example.com/lib-sub.js"
        );
    }

    #[test]
    fn stop_modules_clears_pending_queue_and_deferred_state() {
        let mut rt = runtime("https://example.com/app.html");
        let body = rt.doc.body().unwrap();
        let s1 = rt.doc.create_element(
            "script",
            ferrum_html::dom::Namespace::Html,
            vec![("type".into(), "module".into())],
        );
        let s2 = rt.doc.create_element(
            "script",
            ferrum_html::dom::Namespace::Html,
            vec![("type".into(), "module".into())],
        );
        rt.doc.append_child(body, s1);
        rt.doc.append_child(body, s2);

        // Queue one inline deferred module (already parsed) and one remote pending module.
        assert!(rt.queue_module(s1, None, "globalThis.__ran = 1;", true));
        let remote = Url::parse("https://example.com/pending.js").unwrap();
        let pending_id = rt
            .modules
            .allocate(0, remote.clone(), Options::default(), false)
            .unwrap();
        rt.modules.deferred.insert(s2, pending_id);
        rt.modules.jobs.push_back((Target::Script(s2), pending_id));
        assert!(rt.modules_pending());

        rt.stop_modules();
        assert!(!rt.modules_pending(), "stop_modules must clear busy flag");
        assert!(rt.modules.deferred.is_empty());
        assert!(rt.modules.queue.is_empty());
        assert!(rt.modules.jobs.is_empty());
        assert_eq!(rt.modules.active, 0);
        // Unresolved remote URL entry is removed from `by_url` so a later import can retry.
        assert!(!rt
            .modules
            .by_url
            .contains_key(&(0, remote.to_string(), ModuleType::JavaScript)));
    }

    #[test]
    fn browser_interrupt_during_module_eval_does_not_log_spurious_module_error() {
        let mut rt = runtime("https://example.com/app.html");
        let body = rt.doc.body().unwrap();
        let s_int = rt.doc.create_element(
            "script",
            ferrum_html::dom::Namespace::Html,
            vec![("type".into(), "module".into())],
        );
        let s_err = rt.doc.create_element(
            "script",
            ferrum_html::dom::Namespace::Html,
            vec![("type".into(), "module".into())],
        );
        rt.doc.append_child(body, s_int);
        rt.doc.append_child(body, s_err);

        // 1. A module executing under an already-cancelled Interrupt ticket aborts quietly
        //    without logging a bogus "Module error: AbortError: Script interrupted".
        assert!(rt.queue_module(
            s_int,
            None,
            "let x = 0; for (let i = 0; i < 50000; i++) x += i; globalThis.__afterInt = x;",
            true
        ));
        let interrupt = crate::Interrupt::default();
        let stale_version = interrupt.version();
        interrupt.cancel();
        let finished = interrupt.run(stale_version, || rt.execute_deferred_module(s_int));
        assert!(finished);
        assert!(
            rt.console.is_empty(),
            "browser-initiated interrupt must not push console errors: {:?}",
            rt.console
        );
        let after_int = rt.eval_script("typeof globalThis.__afterInt").unwrap();
        assert_eq!(rt.val_to_string(&after_int), "undefined");

        // 2. A genuine JS error in a module (when NOT interrupted) still logs "Module error: ...".
        assert!(rt.queue_module(s_err, None, "throw new TypeError('real-module-boom');", true));
        assert!(rt.execute_deferred_module(s_err));
        assert!(
            rt.console
                .iter()
                .any(|e| e.level == LogLevel::Error && e.text.contains("real-module-boom")),
            "genuine module errors must still be logged: {:?}",
            rt.console
        );
    }

    #[test]
    fn stop_modules_clears_unlinked_dependencies_so_reimport_refetches_and_resolves() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let b_started = Arc::new(AtomicBool::new(false));
        let b_release = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let b_started_srv = Arc::clone(&b_started);
        let b_release_srv = Arc::clone(&b_release);
        let done_srv = Arc::clone(&done);
        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while !done_srv.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                let b_started = Arc::clone(&b_started_srv);
                let b_release = Arc::clone(&b_release_srv);
                let done = Arc::clone(&done_srv);
                workers.push(std::thread::spawn(move || {
                    conn.set_nonblocking(false).unwrap();
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 2048];
                    let n = conn.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
                    let body = match path {
                        "/a.js" => "import { val } from './b.js'; export const out = val + 1;",
                        "/b.js" => {
                            b_started.store(true, Ordering::Release);
                            let wait = Instant::now();
                            while !b_release.load(Ordering::Acquire)
                                && !done.load(Ordering::Acquire)
                                && wait.elapsed() < Duration::from_secs(4)
                            {
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            "export const val = 41;"
                        }
                        _ => "",
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = conn.write_all(resp.as_bytes());
                }));
            }
            for w in workers {
                let _ = w.join();
            }
        });

        let mut rt = runtime(&format!("{base}/index.html"));
        let a_url = format!("{base}/a.js");
        let b_url = format!("{base}/b.js");
        rt.eval_script(&format!(
            "globalThis.__firstFinally = false; \
             import('{a_url}')\
               .then(m => {{ globalThis.__first = m.out; }})\
               .catch(e => {{ globalThis.__firstErr = String(e); }})\
               .finally(() => {{ globalThis.__firstFinally = true; }});"
        ))
        .unwrap();

        // Wait until `/a.js` has parsed & expanded its dependency `/b.js` and `/b.js` is in-flight.
        let start = Instant::now();
        while !b_started.load(Ordering::Acquire) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "/b.js was never requested"
            );
            rt.tick_timers_and_raf();
            std::thread::sleep(Duration::from_millis(2));
        }
        let a_id = *rt
            .modules
            .by_url
            .get(&(0, a_url.clone(), ModuleType::JavaScript))
            .expect("/a.js must be parsed in module map");
        assert!(rt.modules.entries[a_id].record.is_some());
        assert_eq!(
            rt.modules.entries[a_id]
                .record
                .as_ref()
                .unwrap()
                .dependencies
                .len(),
            1
        );

        // Stop cancels `/b.js` and must clear unlinked `dependencies` on `/a.js`.
        rt.stop_modules();
        assert!(!rt.modules_pending());
        assert!(
            rt.modules.entries[a_id]
                .record
                .as_ref()
                .unwrap()
                .dependencies
                .is_empty(),
            "stop_modules must clear dependencies of parsed-but-unlinked records"
        );
        assert!(
            !rt.modules
                .by_url
                .contains_key(&(0, b_url.clone(), ModuleType::JavaScript))
        );

        // Release `/b.js` and dynamically re-import `/a.js`; it must re-fetch `/b.js` and resolve!
        b_release.store(true, Ordering::Release);
        rt.eval_script(&format!(
            "import('{a_url}').then(m => {{ globalThis.__reimported = m.out; }});"
        ))
        .unwrap();
        let wait = Instant::now();
        loop {
            rt.tick_timers_and_raf();
            let v = rt.eval_script("String(globalThis.__reimported)").unwrap();
            if rt.val_to_string(&v) == "42" && !rt.modules_pending() {
                break;
            }
            assert!(
                wait.elapsed() < Duration::from_secs(5),
                "re-importing /a.js hung after stop_modules (pending={})",
                rt.modules_pending()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let first = rt.eval_script("typeof globalThis.__first").unwrap();
        assert_eq!(rt.val_to_string(&first), "undefined");
        let first_err = rt
            .eval_script("`${globalThis.__firstErr}|${globalThis.__firstFinally}`")
            .unwrap();
        let first_err_str = rt.val_to_string(&first_err);
        assert!(
            first_err_str.contains("AbortError") && first_err_str.ends_with("|true"),
            "canceled dynamic import must settle its promise via catch/finally, got: {first_err_str}"
        );

        done.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn stop_modules_reclaims_canceled_slots_from_allocation_budget() {
        let mut rt = runtime("https://example.com/app.html");
        // Retain one parsed inline module so its ID must remain stable across stops.
        let kept_id = rt
            .modules
            .allocate(
                0,
                Url::parse("https://example.com/kept.js").unwrap(),
                Options::default(),
                true,
            )
            .unwrap();
        rt.parse_module(kept_id, "export const ok = 1;").unwrap();

        // Allocate 400 unfinished modules (leaving room within MAX_MODULES = 512), then stop twice.
        for i in 0..400 {
            let url = Url::parse(&format!("https://example.com/m{i}.js")).unwrap();
            rt.modules.allocate(0, url, Options::default(), false).unwrap();
        }
        rt.stop_modules();
        rt.stop_modules();
        assert_eq!(rt.modules.free_slots.len(), 400);
        assert!(rt.modules.entries[kept_id].record.is_some());

        // Retrying 400 allocations reuses reclaimed slots without hitting MAX_MODULES.
        for i in 0..400 {
            let url = Url::parse(&format!("https://example.com/m{i}.js")).unwrap();
            rt.modules
                .allocate(0, url, Options::default(), false)
                .expect("retrying canceled modules must reuse reclaimed slots");
        }
        assert_eq!(rt.modules.free_slots.len(), 0);
        assert_eq!(rt.modules.entries.len(), 401);

        // Filling the remaining 111 slots reaches MAX_MODULES = 512, and the 513th fails.
        for i in 400..511 {
            let url = Url::parse(&format!("https://example.com/m{i}.js")).unwrap();
            rt.modules.allocate(0, url, Options::default(), false).unwrap();
        }
        let overflow = Url::parse("https://example.com/overflow.js").unwrap();
        assert!(
            rt.modules.allocate(0, overflow, Options::default(), false).is_err(),
            "MAX_MODULES cap must still be enforced for live entries"
        );
    }

    #[test]
    fn interrupted_dynamic_import_during_eval_is_retained_and_rejected_by_stop_modules() {
        thread_local! {
            static DYN_INT: std::cell::RefCell<Option<crate::Interrupt>> =
                const { std::cell::RefCell::new(None) };
        }
        fn trigger_cancel(_: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
            DYN_INT.with(|slot| {
                if let Some(int) = slot.borrow().as_ref() {
                    int.cancel();
                }
            });
            Ok(JsVal::Undefined)
        }

        let mut rt = runtime("https://example.com/app.html");
        let interrupt = crate::Interrupt::default();
        DYN_INT.with(|slot| *slot.borrow_mut() = Some(interrupt.clone()));
        rt.set_global_fn("__triggerCancel", trigger_cancel);

        // Pre-populate `/slow-dyn.js` as already fetched & parsed so `import()` immediately
        // evaluates it on the next `tick_modules()` turn.
        let url = Url::parse("https://example.com/slow-dyn.js").unwrap();
        let id = rt
            .modules
            .allocate(0, url, Options::default(), false)
            .unwrap();
        rt.modules.queue.clear();
        rt.parse_module(
            id,
            "__triggerCancel(); let s = 0; for (let i = 0; i < 50000; i++) s += i; export const x = s;",
        )
        .unwrap();

        rt.eval_script(
            "globalThis.__dynFin = false; \
             import('https://example.com/slow-dyn.js')\
               .then(m => { globalThis.__dynOk = m.x; })\
               .catch(e => { globalThis.__dynErr = String(e); })\
               .finally(() => { globalThis.__dynFin = true; });",
        )
        .unwrap();
        assert_eq!(rt.modules.jobs.len(), 1);

        // Interrupt fires mid-evaluation inside `tick_modules()`.
        let ver = interrupt.version();
        interrupt.run(ver, || {
            let _ = rt.tick_timers_and_raf();
        });
        DYN_INT.with(|slot| *slot.borrow_mut() = None);

        assert!(
            rt.console.is_empty(),
            "interrupted dynamic import must not log console errors: {:?}",
            rt.console
        );
        assert_eq!(
            rt.modules.jobs.len(),
            1,
            "interrupted dynamic import job must be retained until stop_modules() rejects it"
        );

        // Following `Command::Stop` runs `stop_modules()`, which must reject the retained promise.
        rt.stop_modules();
        assert!(!rt.modules_pending());
        assert!(rt.modules.jobs.is_empty());

        // Drain microtasks on the next uncancelled turn and verify `.catch()`/`.finally()` ran.
        let fresh_ver = interrupt.version();
        interrupt.run(fresh_ver, || {
            rt.tick_timers_and_raf();
        });
        let outcome = rt
            .eval_script("`${typeof globalThis.__dynOk}|${globalThis.__dynErr}|${globalThis.__dynFin}`")
            .unwrap();
        let outcome_str = rt.val_to_string(&outcome);
        assert!(
            outcome_str.starts_with("undefined|")
                && outcome_str.contains("AbortError")
                && outcome_str.ends_with("|true"),
            "interrupted dynamic import must reject via catch/finally after stop_modules, got: {outcome_str}"
        );
    }

    #[test]
    fn interrupted_tick_timers_and_raf_preserves_queued_timers_raf_and_microtasks() {
        let mut rt = runtime("https://example.com/app.html");
        rt.eval_script(
            r#"
            globalThis.__timer = 0;
            globalThis.__raf = 0;
            globalThis.__queuedMicro = 0;
            setTimeout(() => { globalThis.__timer++; }, 0);
            requestAnimationFrame(() => { globalThis.__raf++; });
            "#,
        )
        .unwrap();

        thread_local! {
            static ACTIVE_INT: std::cell::RefCell<Option<crate::Interrupt>> =
                const { std::cell::RefCell::new(None) };
        }
        fn trigger_cancel(_: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
            ACTIVE_INT.with(|slot| {
                if let Some(int) = slot.borrow().as_ref() {
                    int.cancel();
                }
            });
            Ok(JsVal::Undefined)
        }
        let interrupt = crate::Interrupt::default();
        ACTIVE_INT.with(|slot| *slot.borrow_mut() = Some(interrupt.clone()));
        rt.set_global_fn("__triggerCancel", trigger_cancel);

        let body = rt.doc.body().unwrap();
        let s_mod = rt.doc.create_element(
            "script",
            ferrum_html::dom::Namespace::Html,
            vec![("type".into(), "module".into())],
        );
        rt.doc.append_child(body, s_mod);
        // Queue a non-deferred inline module (evaluated inside `tick_modules()`),
        // which cancels the interrupt mid-turn and then spins.
        assert!(rt.queue_module(
            s_mod,
            None,
            "__triggerCancel(); let s = 0; for (let i = 0; i < 50000; i++) s += i; globalThis.__modDone = s;",
            false
        ));
        let micro_cb = rt
            .eval_script("(() => { globalThis.__queuedMicro++; })")
            .unwrap();
        let JsVal::Object(micro_fn) = micro_cb else {
            panic!("expected function");
        };
        // Enqueue a pending microtask directly so it is ready at the start of the turn.
        rt.microtasks.push_back(Job::Callback(micro_fn));

        // 1. Mid-turn abort inside `tick_modules()` must not execute or consume
        //    subsequent queued microtasks, timers, or rAF callbacks, nor log errors.
        let ver = interrupt.version();
        interrupt.run(ver, || {
            let _ = rt.tick_timers_and_raf();
        });
        assert!(
            rt.console.is_empty(),
            "interrupted tick_timers_and_raf must not log console errors: {:?}",
            rt.console
        );
        assert!(
            !rt.timers.is_empty(),
            "queued timer must not be consumed on interrupted turn"
        );
        assert!(
            !rt.raf_queue.is_empty(),
            "queued rAF must not be consumed on interrupted turn"
        );
        assert!(
            !rt.microtasks.is_empty(),
            "queued microtask must not be consumed on interrupted turn"
        );

        // 2. A pre-cancelled turn must also bail immediately without consuming them.
        let stale_ver = interrupt.version().wrapping_sub(1);
        interrupt.run(stale_ver, || {
            assert!(!rt.tick_timers_and_raf());
        });
        assert!(!rt.timers.is_empty());
        assert!(!rt.raf_queue.is_empty());
        assert!(!rt.microtasks.is_empty());

        // 3. On the next uncancelled turn, all queued callbacks run cleanly.
        let fresh_ver = interrupt.version();
        interrupt.run(fresh_ver, || {
            rt.tick_timers_and_raf();
        });
        let summary = rt
            .eval_script("`${globalThis.__timer}:${globalThis.__raf}:${globalThis.__queuedMicro}:${typeof globalThis.__modDone}`")
            .unwrap();
        assert_eq!(rt.val_to_string(&summary), "1:1:1:undefined");
        assert!(
            rt.console.is_empty(),
            "unexpected console entries: {:?}",
            rt.console
        );
    }
}
