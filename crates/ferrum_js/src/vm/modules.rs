//! Per-document module map and evaluation jobs. Module environments are not
//! globals. Imported identifiers and namespace properties reference the
//! exporting environment so updates are visible through re-exports.
use super::*;
use crate::{
    parser::modules::{self as parser, Module, ModuleType, Phase},
    requests::Transfer,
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
const MAX_RUNNING: usize = 6;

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
    base: Url,
    options: Options,
    record: Option<Record>,
    error: Option<JsVal>,
}
#[derive(Clone, Copy)]
enum Target {
    Script(NodeId),
    Promise(ObjId, Phase),
}
type Finished = (usize, Transfer, Result<HttpResponse, String>);
pub(super) struct ModuleMap {
    by_url: HashMap<(String, ModuleType), usize>,
    #[cfg(feature = "conformance")]
    fixtures: Option<Rc<HashMap<String, Vec<u8>>>>,
    entries: Vec<Entry>,
    aliases: HashMap<EnvId, HashMap<String, Binding>>,
    namespaces: HashMap<ObjId, HashMap<String, Binding>>,
    import_map: HashMap<String, Url>,
    deferred: HashMap<NodeId, usize>,
    jobs: VecDeque<(Target, usize)>,
    queue: VecDeque<usize>,
    active: usize,
    bytes: usize,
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
            aliases: HashMap::new(),
            namespaces: HashMap::new(),
            import_map: HashMap::new(),
            deferred: HashMap::new(),
            jobs: VecDeque::new(),
            queue: VecDeque::new(),
            active: 0,
            bytes: 0,
            tx,
            rx,
            owner: Arc::new(()),
        }
    }
}

pub use ferrum_net::javascript_mime;

impl ModuleMap {
    pub(super) fn trace(&self, mut obj: impl FnMut(ObjId), mut env: impl FnMut(EnvId)) {
        for e in &self.entries {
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
        for (target, _) in &self.jobs {
            if let Target::Promise(p, _) = target {
                obj(*p);
            }
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.active > 0
            || !self.queue.is_empty()
            || !self.jobs.is_empty()
            || !self.deferred.is_empty()
    }
    fn resolve(&self, base: &Url, spec: &str) -> Result<Url, String> {
        if let Some(x) = self.import_map.get(spec) {
            return Ok(x.clone());
        }
        if let Some((k, url)) = self
            .import_map
            .iter()
            .filter(|(k, _)| k.ends_with('/') && spec.starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
        {
            let resolved = url.join(&spec[k.len()..])?;
            if resolved.to_string().starts_with(&url.to_string()) {
                return Ok(resolved);
            }
            return Err("Module specifier escapes its import map prefix".into());
        }
        if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
            return base.join(spec);
        }
        if spec.contains(':') {
            return Url::parse(spec);
        }
        Err(format!("Unresolved bare module specifier {spec:?}"))
    }
    fn allocate(&mut self, url: Url, options: Options, inline: bool) -> Result<usize, String> {
        if options.kind == ModuleType::Unsupported {
            return Err("Unsupported import attributes".into());
        }
        let key = (url.to_string(), options.kind);
        if !inline && let Some(id) = self.by_url.get(&key) {
            if !options.integrity.is_empty()
                && options.integrity != self.entries[*id].options.integrity
            {
                return Err("Module identity has different integrity metadata".into());
            }
            return Ok(*id);
        }
        if self.entries.len() >= MAX_MODULES {
            return Err("Module count limit exceeded".into());
        }
        let id = self.entries.len();
        self.entries.push(Entry {
            base: url,
            options,
            record: None,
            error: None,
        });
        if !inline {
            self.by_url.insert(key, id);
            self.queue.push_back(id);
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
    pub fn register_import_map(&mut self, source: &str) {
        if let Ok(obj) = json_parse_str(self, source)
            && let Ok(JsVal::Object(map)) = self.get_prop(&obj, "imports")
        {
            for (k, v) in &self.heap[map.0].props {
                if let JsVal::Str(path) = &v.value
                    && (path.starts_with("./")
                        || path.starts_with("../")
                        || path.starts_with('/')
                        || path.contains(':'))
                    && let Ok(url) = self.document_base_url.join(path)
                    && (!k.ends_with('/') || url.path.ends_with('/'))
                {
                    self.modules
                        .import_map
                        .entry(k.as_ref().to_owned())
                        .or_insert(url);
                }
            }
        }
    }
    fn parse_module(&mut self, id: usize, text: &str) -> Result<(), JsVal> {
        self.module_bytes(text.len())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let (program, data) = self.read_module_source(id, text)?;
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
        self.hoist_declarations(&program.body, env);
        if let Some(value) = data {
            self.define_var(env, "*default*", value, VarKind::Const);
        }
        let code = coroutine::ModuleCode::prepare(self, std::mem::take(&mut program.body))?;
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
        let url = self.document_base_url.clone();
        let options = Options { credentials, ..Default::default() };
        let root = self.modules.allocate(url.clone(), options, true).map_err(|e| self.throw_str(e))?;
        self.modules.by_url.insert((url.to_string(), ModuleType::JavaScript), root);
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
            ObjectKind::Function(JsFunction::Bound {
                target,
                bound_this: base.clone(),
                bound_args: Vec::new(),
            }),
        );
        let meta = self.alloc_obj(None, ObjectKind::Ordinary);
        self.set_prop_raw(meta, "url", JsVal::str(url.to_string()));
        self.set_prop_raw(f, "meta", JsVal::Object(meta));
        for (name, handler) in [
            ("source", dynamic_source as NativeFn),
            ("defer", dynamic_defer),
        ] {
            let handler = self.alloc_native_fn(name, handler);
            let wrapper = self.alloc_obj(
                Some(self.function_proto),
                ObjectKind::Function(JsFunction::Bound {
                    target: handler,
                    bound_this: base.clone(),
                    bound_args: Vec::new(),
                }),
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
        self.console.push(ConsoleEntry {
            level: LogLevel::Error,
            text: format!("Module error: {reason}"),
        });
    }
    fn finish_module(&mut self, target: Target, id: usize) -> bool {
        let result = match target {
            Target::Promise(_, phase) => self.module_phase(id, phase),
            Target::Script(_) => self.evaluate_module(id),
        };
        if matches!(&result, Ok(None)) {
            return false;
        }
        match target {
            Target::Promise(p, _) => match result {
                Ok(Some(ns)) => self.settle_promise(p, JsVal::Object(ns), false),
                Err(reason) => self.settle_promise(p, reason, true),
                _ => {}
            },
            Target::Script(nid) => {
                let external = self.doc.get_attribute(nid, "src").is_some();
                let name = if let Err(e) = result {
                    let message = self.format_console_val(&e, 0);
                    self.module_error(message);
                    "error"
                } else if external {
                    "load"
                } else {
                    return true;
                };
                crate::dispatch_dom_event(
                    self,
                    Some(nid),
                    crate::DomEventInit {
                        event_type: name.into(),
                        ..Default::default()
                    },
                );
            }
        }
        self.drain_microtasks();
        true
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
            parser_inserted: true,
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
        let id = match self.modules.allocate(base, options, inline) {
            Ok(id) => id,
            Err(e) => {
                self.module_error(e);
                return false;
            }
        };
        if inline && let Err(e) = self.parse_module(id, code) {
            self.modules.entries[id].error = Some(e);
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
    fn pump_modules(&mut self) {
        while self.modules.active < MAX_RUNNING {
            let Some(id) = self.modules.queue.pop_front() else {
                break;
            };
            #[cfg(feature = "conformance")]
            if self.modules.fixtures.is_some() {
                self.load_conformance_fixture(id);
                continue;
            }
            self.modules.active += 1;
            let entry = &self.modules.entries[id];
            let url = entry.base.clone();
            let opts = entry.options.clone();
            let origin = self.base_url.clone();
            let policy = self.csp.clone();
            let http = self.http_client.clone();
            let tx = self.modules.tx.clone();
            let alive = Arc::downgrade(&self.modules.owner);
            let transfer = Transfer::new(&HttpRequest::subresource_get(url.clone(), &origin));
            let started = Instant::now();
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
                    let _ = tx.send((id, info, response));
                },
            );
        }
    }
    pub(super) fn tick_modules(&mut self) -> bool {
        let mut changed = false;
        while let Ok((id, info, result)) = self.modules.rx.try_recv() {
            changed = true;
            if let Ok(response) = &result {
                let initial = self.modules.entries[id].base.to_string();
                self.record_resource(&initial, response, "script");
            }
            self.transfers.push(info);
            let evaluated = result
                .map_err(|e| self.throw_str(format!("TypeError: {e}")))
                .and_then(|r| {
                    if !(200..300).contains(&r.status) {
                        return Err(self.throw_str(format!(
                            "TypeError: HTTP {} while loading a module",
                            r.status
                        )));
                    }
                    let mime = r.content_type().unwrap_or("").to_owned();
                    self.modules.entries[id].base = r.final_url;
                    self.accept_module(id, &mime, &r.body)
                });
            if let Err(msg) = evaluated {
                self.modules.entries[id].error = Some(msg);
            }
            self.modules.active -= 1;
        }
        self.pump_modules();
        // Imports made by an evaluating module are scheduled for a later turn.
        for _ in 0..self.modules.jobs.len() {
            let Some((target, id)) = self.modules.jobs.pop_front() else {
                break;
            };
            if self.finish_module(target, id) {
                changed = true;
            } else {
                self.modules.jobs.push_back((target, id));
            }
        }
        changed
    }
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
            .resolve(&url, &spec)
            .map_err(|e| rt.throw_str(format!("TypeError: {e}")))?;
        opts.kind = kind;
        opts.integrity.clear();
        opts.parser_inserted = false;
        rt.modules
            .allocate(u, opts, false)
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
