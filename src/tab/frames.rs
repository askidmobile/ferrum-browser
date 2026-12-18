//! Embedded documents have their own tab pipeline, interpreter and raster.
//! Only the compositor sees the surface of a cross-origin frame.
use super::*;
use ferrum_js::frames::{self as bridge, Endpoint, Message};
use ferrum_net::{EmbedPolicy, ReferrerPolicy};
use std::{cell::RefCell, rc::Rc};

const MAX_DEPTH: usize = 3;
const MAX_FRAMES: usize = 16;
const MAX_SURFACE_PIXELS: u64 = 4_194_304;

// A hidden or unrepresentable child has no surface by design. Keep its dirty
// bits and JS tasks alive, but invalidate the parent only when it can paint it.
// A resize, style update or zoom change will schedule a new parent paint.
fn surface_size(rect: &Rect, zoom: f32) -> Option<(u32, u32)> {
    let width = (rect.width * zoom).round() as u32;
    let height = (rect.height * zoom).round() as u32;
    ((1..=4096).contains(&width)
        && (1..=4096).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_SURFACE_PIXELS)
        .then_some((width, height))
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) context: Option<Context>,
    pub(super) parent: bridge::Parent,
    pub(super) denied: bool,
    pub(super) surfaces: HashMap<NodeId, RgbaImage>,
    children: HashMap<NodeId, Child>,
    scanned: Option<u64>,
    tree: Rc<()>,
    pub(super) focus: Option<NodeId>,
    pub(super) pressed: Option<NodeId>,
}

// Only the duration of a parent callback may see a child's runtime.
// The host owns the sole strong reference and returns it to the child
// before normal loading, layout or input handling continues.
struct LinkedChild<'a> {
    id: NodeId,
    tab: &'a mut Tab,
    cell: Option<Rc<RefCell<JsRuntime>>>,
    generation: u64,
}
impl Drop for LinkedChild<'_> {
    fn drop(&mut self) {
        let vm = Rc::into_inner(self.cell.take().unwrap())
            .expect("frame bridge retained a strong reference")
            .into_inner();
        let layout = vm.doc.dirty_generation != self.generation || vm.dom_mutated || vm.focus_changed;
        if layout {
            self.tab.needs_style_and_layout = true;
        }
        if layout || vm.canvas_dirty {
            self.tab.needs_repaint = true;
            self.tab.bump_paint_epoch();
        }
        self.tab.js = Some(vm);
    }
}

impl Host {
    pub(super) fn with_children<T>(
        &mut self,
        parent: &mut JsRuntime,
        run: impl FnOnce(&mut JsRuntime) -> T,
    ) -> T {
        if self.children.is_empty() || parent.frames.opaque {
            return run(parent);
        }
        let mut links = Vec::new();
        for (&id, child) in &mut self.children {
            if child.is_visual_mirror() {
                continue;
            }
            let tab = &mut *child.tab;
            if child.loaded != Some(tab.nav_generation)
                || tab.frames.denied
                || !tab.js_enabled
                || tab.frames.context.as_ref().is_none_or(|ctx| ctx.opaque)
                || parent.frames.restricted.contains(&id)
                || !parent.iframe_docs.contains_key(&id)
            {
                continue;
            }
            let Some(vm) = tab.js.take() else { continue };
            let generation = vm.doc.dirty_generation;
            let cell = Rc::new(RefCell::new(vm));
            let handle = Rc::downgrade(&cell);
            let link = LinkedChild { id, tab, cell: Some(cell), generation };
            if bridge::link_child(parent, id, &handle) {
                links.push(link);
            }
        }
        let result = run(parent);
        for link in &links {
            let child = link.cell.as_ref().unwrap().borrow();
            if child.focus_changed {
                if child.focused_node.is_some() && parent.focused_node == Some(link.id) {
                    self.focus = Some(link.id);
                } else if self.focus == Some(link.id) {
                    self.focus = None;
                }
            }
            bridge::refresh_child(parent, link.id, &child);
        }
        result
    }

    pub(super) fn reset(&mut self) {
        self.surfaces.clear();
        self.children.clear();
        self.scanned = None;
        self.focus = None;
        self.pressed = None;
        self.denied = false;
    }
    pub(super) fn has_child(&self, id: NodeId) -> bool {
        self.children.contains_key(&id)
    }
    pub(super) fn child_is_capturing(&self, id: NodeId) -> bool {
        self.children
            .get(&id)
            .is_some_and(|child| !child.tab.frames.denied && child.tab.is_capturing_pointer())
    }
    pub(super) fn keyboard_target(&mut self) -> Option<&mut Tab> {
        let child = self.children.get_mut(&self.focus?)?;
        (!child.tab.frames.denied).then_some(&mut child.tab)
    }
    pub(super) fn child_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.children.values().map(|c| c.tab.as_ref())
    }
    pub(super) fn child_tabs_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        self.children.values_mut().map(|c| c.tab.as_mut())
    }
    pub(super) fn stop_loading(&mut self, mut parent_js: Option<&mut JsRuntime>) {
        for (&id, child) in &mut self.children {
            let mirror = child.is_visual_mirror();
            let uncommitted = child.loaded != Some(child.tab.nav_generation);
            child.tab.stop_loading();
            if uncommitted && !mirror {
                if let Some(js) = parent_js.as_deref_mut() {
                    bridge::set_document(js, id, None);
                    if child.parent_realm != 0 {
                        js.on_nested_remote_frame_done(id);
                    }
                }
                child.loaded = Some(child.tab.nav_generation);
            }
        }
    }
}
pub(super) struct Context {
    pub policy: EmbedPolicy,
    pub opaque: bool,
    pub no_forms: bool,
    pub extra_depth: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct InheritPolicy {
    parent_realm: u16,
    mirror_host: Option<NodeId>,
    extra_depth: usize,
    scripts_allowed: bool,
    opaque: bool,
    no_forms: bool,
}
impl Default for InheritPolicy {
    fn default() -> Self {
        Self {
            parent_realm: 0,
            mirror_host: None,
            extra_depth: 0,
            scripts_allowed: true,
            opaque: false,
            no_forms: false,
        }
    }
}
struct Child {
    spec: Spec,
    inherit: InheritPolicy,
    tab: Box<Tab>,
    loaded: Option<u64>,
    caret: bool,
    parent_realm: u16,
    mirror_host: Option<NodeId>,
    mirror_remote_slots: Vec<(NodeId, NodeId)>,
}
impl Child {
    fn is_visual_mirror(&self) -> bool {
        matches!(self.spec.source, Source::VisualMirror(..))
    }
}
#[derive(PartialEq, Eq)]
struct Spec {
    source: Source,
    sandbox: Option<String>,
    referrer: Option<ReferrerPolicy>,
}
#[derive(PartialEq, Eq)]
enum Source {
    Inline(String),
    Written(u64, String),
    /// Live scriptless visual surface mirror for an in-heap child realm `(sub_doc, live_gen)`.
    VisualMirror(NodeId, u64),
    Remote(u64, Url),
    RemoteForm(u64, Url),
    Blocked,
}
impl Spec {
    fn read(
        doc: &Document,
        id: NodeId,
        base: &Url,
        written: Option<&(u64, String)>,
        live_mirror: Option<(NodeId, u64)>,
        nav_override: Option<&(u64, bridge::FrameNav)>,
        in_heap: bool,
    ) -> Option<Self> {
        let e = doc.as_element(id)?;
        if e.tag_name != "iframe" {
            return None;
        }
        if in_heap {
            let (sub_doc, live_gen) = live_mirror?;
            return Some(Self {
                source: Source::VisualMirror(sub_doc, live_gen),
                sandbox: e.get_attr("sandbox").map(str::to_owned),
                referrer: e.get_attr("referrerpolicy").and_then(ReferrerPolicy::parse),
            });
        }
        let source = if let Some((seq, nav)) = nav_override {
            match nav {
                bridge::FrameNav::Url(url) => Source::Remote(*seq, url.clone()),
                bridge::FrameNav::Form(req) => Source::RemoteForm(*seq, req.url.clone()),
            }
        } else if let Some(html) = e.get_attr("srcdoc") {
            Source::Inline(html.to_string())
        } else {
            let src = e.get_attr("src").unwrap_or("").trim();
            if src.is_empty() || src.eq_ignore_ascii_case("about:blank") {
                // Render script-populated `iframe.contentDocument.open()/write()/close()`
                // inside a real child Tab so its markup, styles, and `<script>` execute.
                if let Some((seq, html)) = written {
                    Source::Written(*seq, html.clone())
                } else {
                    return None;
                }
            } else {
                base.join_subresource(src)
                    .map(|u| Source::Remote(0, u))
                    .unwrap_or(Source::Blocked)
            }
        };
        Some(Self {
            source,
            sandbox: e.get_attr("sandbox").map(str::to_owned),
            referrer: e.get_attr("referrerpolicy").and_then(ReferrerPolicy::parse),
        })
    }
    fn allows(&self, token: &str) -> bool {
        self.sandbox.as_ref().is_none_or(|flags| {
            flags
                .split_ascii_whitespace()
                .any(|v| v.eq_ignore_ascii_case(token))
        })
    }
}

impl Tab {
    /// Committed same-origin children available to native diagnostics.
    /// Never include an opaque document, a stale navigation, or an
    /// uncommitted child whose final post-redirect origin is unknown.
    pub fn embedded_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.frames.children.iter().filter_map(|(&id, child)| {
            if child.is_visual_mirror() {
                return None;
            }
            let parent = self.js.as_ref()?;
            let tab = child.tab.as_ref();
            let inner = tab.js.as_ref()?;
            (child.loaded == Some(tab.nav_generation)
                && !tab.frames.denied
                && !parent.frames.opaque
                && !inner.frames.opaque
                && !parent.frames.restricted.contains(&id)
                && self.frames.context.as_ref().is_none_or(|ctx| !ctx.opaque)
                && tab.frames.context.as_ref().is_some_and(|ctx| !ctx.opaque)
                && parent.iframe_docs.contains_key(&id)
                && parent.is_connected_frame_node(id)
                && matches!(self.url.scheme.as_str(), "http" | "https")
                && self.url.same_origin(&tab.url)
                && parent.base_url.same_origin(&inner.base_url))
            .then_some(tab)
        })
    }

    pub(super) fn with_parent<T>(
        &mut self,
        outer: &mut Option<JsRuntime>,
        f: impl FnOnce(&mut Tab) -> T,
    ) -> T {
        self.with_parent_in_realm(0, outer, f)
    }

    pub(super) fn with_parent_in_realm<T>(
        &mut self,
        parent_realm: u16,
        outer: &mut Option<JsRuntime>,
        f: impl FnOnce(&mut Tab) -> T,
    ) -> T {
        if self.frames.context.as_ref().is_none_or(|c| c.opaque) {
            return f(self);
        }
        let Some(mut vm) = outer.take() else {
            return f(self);
        };
        let prev_realm = if parent_realm != 0 {
            vm.enter_active_realm(parent_realm)
        } else {
            None
        };
        let parent = Rc::new(std::cell::RefCell::new(vm));
        self.frames.parent = Rc::downgrade(&parent);
        if let Some(rt) = &mut self.js {
            bridge::link_parent(rt, &self.frames.parent);
        }
        let result = f(self);
        self.frames.parent = bridge::Parent::new();
        *outer = Rc::into_inner(parent).map(|p| {
            let mut vm = p.into_inner();
            if let Some(prev) = prev_realm {
                vm.leave_realm(prev);
            }
            vm
        });
        result
    }

    pub(super) fn in_frame<T>(&mut self, id: NodeId, f: impl FnOnce(&mut Tab) -> T) -> T {
        let child = self.frames.children.get_mut(&id).unwrap();
        let parent_realm = child.parent_realm;
        child.tab.with_parent_in_realm(parent_realm, &mut self.js, f)
    }

    fn embed(
        &mut self,
        id: NodeId,
        spec: Spec,
        inherit: InheritPolicy,
        storage: &mut BrowserStorage,
    ) {
        let mut ancestors = self
            .frames
            .context
            .as_ref()
            .map(|c| c.policy.ancestors.clone())
            .unwrap_or_default();
        ancestors.push(self.url.clone());
        let parent_extra_depth = self
            .frames
            .context
            .as_ref()
            .map_or(0, |c| c.extra_depth);
        let extra_depth = parent_extra_depth.saturating_add(inherit.extra_depth);
        let policy = EmbedPolicy {
            ancestors,
            parent_policy: self.csp.clone(),
            object: false,
        };
        let is_visual_mirror = matches!(spec.source, Source::VisualMirror(..));
        let allowed = policy.ancestors.len().saturating_add(extra_depth) <= MAX_DEPTH
            && Rc::strong_count(&self.frames.tree) <= MAX_FRAMES
            && !ferrum_platform::stack_is_low();
        if !allowed {
            if !is_visual_mirror
                && let Some(js) = self.js.as_mut()
            {
                bridge::set_document(js, id, None);
            }
            return;
        }
        let opaque = inherit.opaque
            || !spec.allows("allow-same-origin")
            || self.frames.context.as_ref().is_some_and(|p| p.opaque);
        let no_forms = inherit.no_forms
            || !spec.allows("allow-forms")
            || self.frames.context.as_ref().is_some_and(|p| p.no_forms);
        let mut client = self.http.clone();
        if opaque {
            client.cookies = ferrum_net::CookieJar::new();
            client.cache = ferrum_net::HttpCache::new();
        } else {
            client.cookies = client.cookies.for_top_level(&self.url);
        }
        let mut tab = Box::new(Tab::empty(
            self.id,
            self.url.clone(),
            client,
            storage,
            300.,
            150.,
        ));
        tab.session_storage = if opaque {
            Default::default()
        } else {
            self.session_storage.clone()
        };
        tab.page_visible = self.page_visible;
        tab.page_focused = self.page_focused && self.frames.focus == Some(id);
        tab.frames.context = Some(Context {
            policy,
            opaque,
            no_forms,
            extra_depth,
        });
        tab.frames.tree = self.frames.tree.clone();
        // Opaque sandboxed frames have isolated cookies, cache, sessionStorage,
        // and no synchronous parent VM bridge, so `sandbox="allow-scripts"` can
        // safely execute scripts inside the frame.
        tab.js_enabled = !is_visual_mirror
            && self.js_enabled
            && inherit.scripts_allowed
            && spec.allows("allow-scripts");
        tab.zoom = self.zoom;
        tab.dark_mode = self.dark_mode;
        tab.reduced_motion = self.reduced_motion;
        tab.language = self.language;
        if !is_visual_mirror
            && let Some(js) = self.js.as_mut()
        {
            bridge::set_document(js, id, None);
        }
        let mut mirror_remote_slots = Vec::new();
        match &spec.source {
            Source::VisualMirror(_, _) => {
                let (doc, remote_slots) = self
                    .js
                    .as_ref()
                    .and_then(|js| js.clone_in_heap_frame_doc(id))
                    .unwrap_or_default();
                mirror_remote_slots = remote_slots;
                tab.install_document(
                    self.url.clone(),
                    String::new(),
                    doc,
                    None,
                    self.csp.clone(),
                    storage,
                );
            }
            Source::Inline(contents) | Source::Written(_, contents) => {
                tab.with_parent_in_realm(inherit.parent_realm, &mut self.js, |frame| {
                    frame.install_html_document(
                        self.url.clone(),
                        contents.clone(),
                        None,
                        self.csp.clone(),
                        storage,
                    )
                });
            }
            Source::Remote(_, url)
                if tab.frames.context.as_ref().unwrap().policy.allows(url)
                    && !tab
                        .frames
                        .context
                        .as_ref()
                        .unwrap()
                        .policy
                        .ancestors
                        .iter()
                        .any(|a| a == url) =>
            {
                let mut req = HttpRequest::subresource_get(url.clone(), &self.url);
                req.referrer_policy = spec.referrer;
                tab.send_request(req, false, storage);
            }
            Source::RemoteForm(_, url)
                if tab.frames.context.as_ref().unwrap().policy.allows(url)
                    && !tab
                        .frames
                        .context
                        .as_ref()
                        .unwrap()
                        .policy
                        .ancestors
                        .iter()
                        .any(|a| a == url) =>
            {
                if let Some(mut req) = self
                    .js
                    .as_ref()
                    .and_then(|js| js.frames.nav_overrides.get(&id))
                    .and_then(|(_, nav)| match nav {
                        bridge::FrameNav::Form(req) => Some(req.clone()),
                        bridge::FrameNav::Url(_) => None,
                    })
                {
                    if req.referrer_policy.is_none() {
                        req.referrer_policy = spec.referrer;
                    }
                    tab.send_request(req, false, storage);
                } else {
                    tab.frames.denied = true;
                }
            }
            _ => {
                tab.frames.denied = true;
                if let Some(js) = self.js.as_mut()
                    && js.console.len() < 512
                {
                    let detail = match &spec.source {
                        Source::Remote(_, url) | Source::RemoteForm(_, url) => {
                            format!("Blocked iframe navigation: {url}")
                        }
                        _ => String::from("Blocked iframe with invalid or disallowed source"),
                    };
                    js.console.push(ConsoleEntry {
                        level: LogLevel::Warn,
                        text: detail,
                    });
                }
            }
        }
        let loaded = is_visual_mirror.then_some(tab.nav_generation);
        self.frames.children.insert(
            id,
            Child {
                spec,
                inherit,
                tab,
                loaded,
                caret: false,
                parent_realm: inherit.parent_realm,
                mirror_host: inherit.mirror_host,
                mirror_remote_slots,
            },
        );
        if !is_visual_mirror
            && let Some(js) = self.js.as_mut()
        {
            js.frames.waiting += 1;
        }
    }

    pub(super) fn discover_frames(&mut self, storage: &mut BrowserStorage) {
        let Some(js) = self.js.as_mut() else {
            return;
        };
        if self.frames.scanned == Some(js.doc.dirty_generation) {
            return;
        }
        let mut specs: Vec<(NodeId, Spec, InheritPolicy)> = Vec::new();
        for (id,_) in js.doc.active_elements(self.js_enabled) {
            if !js.doc.as_element(id).is_some_and(|el| el.tag_name=="iframe") {
                continue;
            }
            if specs.len() >= MAX_FRAMES {
                if !js.owns_in_heap_frame(id) {
                    bridge::set_document(js, id, None);
                }
                continue;
            }
            if let Some(spec) = Spec::read(
                &js.doc,
                id,
                &self.resolve_base_url,
                js.frames.written_docs.get(&id),
                js.in_heap_frame_live_version(id),
                js.frames.nav_overrides.get(&id),
                js.owns_in_heap_frame(id),
            ) {
                specs.push((id, spec, InheritPolicy::default()));
            }
        }
        for info in js.in_heap_remote_frames() {
            if specs.len() >= MAX_FRAMES {
                bridge::set_document(js, info.frame, None);
                continue;
            }
            if let Some(spec) = Spec::read(
                &js.doc,
                info.frame,
                &info.base_url,
                js.frames.written_docs.get(&info.frame),
                None,
                js.frames.nav_overrides.get(&info.frame),
                false,
            ) {
                specs.push((
                    info.frame,
                    spec,
                    InheritPolicy {
                        parent_realm: info.parent_realm,
                        mirror_host: Some(info.root_in_heap_frame),
                        extra_depth: usize::from(info.depth),
                        scripts_allowed: info.scripts_allowed,
                        opaque: info.opaque,
                        no_forms: info.no_forms,
                    },
                ));
            }
        }
        let mut mirror_updates: Vec<(NodeId, Spec, Document, Vec<(NodeId, NodeId)>)> = Vec::new();
        let mut stale = Vec::new();
        for (&id, child) in &self.frames.children {
            if let Some((_, new_spec, inherit)) = specs.iter().find(|(n, _, _)| *n == id) {
                if *new_spec == child.spec && child.inherit == *inherit {
                    continue;
                }
                if child.is_visual_mirror()
                    && matches!(new_spec.source, Source::VisualMirror(..))
                    && child.spec.sandbox == new_spec.sandbox
                    && child.spec.referrer == new_spec.referrer
                    && child.inherit == *inherit
                    && let Some((live_doc, remote_slots)) = js.clone_in_heap_frame_doc(id)
                {
                    mirror_updates.push((
                        id,
                        Spec {
                            source: match new_spec.source {
                                Source::VisualMirror(d, g) => Source::VisualMirror(d, g),
                                _ => unreachable!(),
                            },
                            sandbox: new_spec.sandbox.clone(),
                            referrer: new_spec.referrer,
                        },
                        live_doc,
                        remote_slots,
                    ));
                    continue;
                }
            }
            stale.push((id, child.is_visual_mirror()));
        }
        for (id, was_mirror) in stale {
            self.frames.children.remove(&id);
            self.frames.surfaces.remove(&id);
            if self.frames.focus == Some(id) {
                self.frames.focus = None;
            }
            if self.frames.pressed == Some(id) {
                self.frames.pressed = None;
            }
            if !specs.iter().any(|(n, _, _)| *n == id) && !js.owns_in_heap_frame(id) {
                js.frames.written_docs.remove(&id);
            }
            if !was_mirror && !js.owns_in_heap_frame(id) {
                bridge::detach(js, id);
            }
        }
        self.frames.scanned = Some(js.doc.dirty_generation);
        js.frames.waiting = self
            .frames
            .children
            .values()
            .filter(|f| f.loaded.is_none())
            .count();
        let mirror_updated = !mirror_updates.is_empty();
        for (id, spec, live_doc, remote_slots) in mirror_updates {
            if let Some(child) = self.frames.children.get_mut(&id) {
                child.spec = spec;
                child.mirror_remote_slots = remote_slots;
                child.tab.install_document(
                    self.url.clone(),
                    String::new(),
                    live_doc,
                    None,
                    self.csp.clone(),
                    storage,
                );
                child.loaded = Some(child.tab.nav_generation);
            }
        }
        if mirror_updated {
            self.needs_repaint = true;
            self.bump_paint_epoch();
        }
        for (id, spec, inherit) in specs {
            if !self.frames.children.contains_key(&id) {
                self.embed(id, spec, inherit, storage);
            }
        }
        let active_pending: HashSet<NodeId> = self
            .frames
            .children
            .iter()
            .filter_map(|(&id, c)| (!c.is_visual_mirror() && c.loaded.is_none()).then_some(id))
            .collect();
        if let Some(js) = self.js.as_mut() {
            js.reconcile_pending_remote_frames(&active_pending);
        }
    }

    pub(super) fn tick_frames(&mut self, storage: &mut BrowserStorage) {
        self.discover_frames(storage);
        let Some(js) = self.js.as_mut() else {
            return;
        };
        // Drain only the current batch. Messages sent from listeners are tasks
        // for a later turn and must not recursively invoke the receiver.
        let mut inbox: Vec<(u16, Endpoint, Message)> = Vec::new();
        for message in std::mem::take(&mut js.frames.outbox) {
            match message.to {
                Endpoint::Local => inbox.push((0, Endpoint::Local, message)),
                Endpoint::Parent | Endpoint::Top => {
                    self.js.as_mut().unwrap().frames.outbox.push_back(message)
                }
                Endpoint::Child(id) => {
                    if let Some(child) = self.frames.children.get_mut(&id) {
                        let parent_realm = child.parent_realm;
                        child.tab.with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                            if let Some(rt) = &mut tab.js {
                                bridge::deliver(rt, Endpoint::Parent, message);
                            }
                        });
                    }
                }
            }
        }
        let mut waiting = 0;
        let mut loaded: Vec<(NodeId, u16)> = Vec::new();
        let mut dirty_mirrors: Vec<NodeId> = Vec::new();
        for (&id, child) in &mut self.frames.children {
            let visual_mirror = child.is_visual_mirror();
            let parent_realm = child.parent_realm;
            let mirror_host = child.mirror_host;
            let tab = &mut child.tab;
            let focused = self.page_focused && self.frames.focus == Some(id);
            tab.with_parent_in_realm(parent_realm, &mut self.js, |child| {
                child.set_page_activity(self.page_visible,focused);
                child.tick(storage)
            });
            let js = self.js.as_mut().unwrap();
            if !tab.frames.denied
                && tab.js.is_some()
                && (tab.needs_repaint
                    || tab.needs_style_and_layout
                    || !self.frames.surfaces.contains_key(&id))
            {
                if let Some(host_id) = mirror_host {
                    dirty_mirrors.push(host_id);
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                } else if self.layout.as_ref().is_none_or(|layout| {
                    layout.node_bounds.get(&id).and_then(|r| surface_size(r, self.zoom)).is_some()
                }) {
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
            }
            if let Some(rt) = &mut tab.js {
                let batch = std::mem::take(&mut rt.frames.outbox);
                for m in batch {
                    match m.to {
                        Endpoint::Parent => inbox.push((parent_realm, Endpoint::Child(id), m)),
                        Endpoint::Top if self.frames.context.is_none() => {
                            inbox.push((0, Endpoint::Child(id), m))
                        }
                        Endpoint::Top => js.frames.outbox.push_back(m),
                        _ => rt.frames.outbox.push_back(m),
                    }
                }
            }
            if visual_mirror {
                continue;
            }
            if child.loaded == Some(tab.nav_generation) {
                if let Some(rt) = &tab.js {
                    bridge::refresh_child(js, id, rt);
                }
                continue;
            }
            let ready = tab.frames.denied
                || (!tab.is_loading() && (tab.window_load_fired || !tab.js_enabled));
            if !ready {
                if child.loaded.take().is_some() {
                    bridge::set_document(js, id, None);
                }
                waiting += 1;
                continue;
            }
            child.loaded = Some(tab.nav_generation);
            let same_origin = !tab.frames.denied
                && !tab.frames.context.as_ref().unwrap().opaque
                && self.url.same_origin(&tab.url);
            bridge::set_document(js, id, if same_origin { tab.doc() } else { None });
            loaded.push((id, parent_realm));
            if let Some(host_id) = mirror_host {
                dirty_mirrors.push(host_id);
            }
            self.needs_repaint = true;
        }
        for host_id in dirty_mirrors {
            if let Some(host) = self.frames.children.get_mut(&host_id) {
                host.tab.needs_repaint = true;
            }
        }
        let js = self.js.as_mut().unwrap();
        js.frames.waiting = waiting;
        if !loaded.is_empty() || !inbox.is_empty() {
            self.frames.with_children(js, |js| {
                for (id, parent_realm) in loaded {
                    if let Some(prev) = js.enter_active_realm(parent_realm) {
                        dispatch_dom_event(
                            js,
                            Some(id),
                            DomEventInit {
                                event_type: "load".into(),
                                ..Default::default()
                            },
                        );
                        js.leave_realm(prev);
                    }
                    if parent_realm != 0 {
                        js.on_nested_remote_frame_done(id);
                    }
                }
                for (target_realm, source, msg) in inbox {
                    if let Some(prev) = js.enter_active_realm(target_realm) {
                        bridge::deliver(js, source, msg);
                        js.leave_realm(prev);
                    }
                }
            });
        }
    }

    pub(super) fn advance_child_image_animations_at(&mut self, now: std::time::Instant) -> bool {
        let mut parent_changed = false;
        let layout = self.layout.as_ref();
        let zoom = self.zoom;
        for (&id, child) in &mut self.frames.children {
            let tab = &mut child.tab;
            if tab.frames.denied {
                continue;
            }
            if tab.advance_animated_images_at_inner(now)
                && tab.js.is_some()
                && layout.is_none_or(|l| {
                    l.node_bounds
                        .get(&id)
                        .and_then(|r| surface_size(r, zoom))
                        .is_some()
                })
            {
                parent_changed = true;
            }
        }
        parent_changed
    }

    pub(super) fn render_frames(&mut self, fonts: &mut FontSystem, caret: bool) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        // Precompute bounding rects for nested remote frames hosted inside visual mirrors.
        let mut nested_rects: HashMap<NodeId, Rect> = HashMap::new();
        for host in self.frames.children.values() {
            if !host.is_visual_mirror() || host.mirror_remote_slots.is_empty() {
                continue;
            }
            for &(dst_f, src_f) in &host.mirror_remote_slots {
                let rect = host
                    .tab
                    .layout
                    .as_ref()
                    .and_then(|l| l.node_bounds.get(&dst_f).copied())
                    .unwrap_or(Rect {
                        x: 0.,
                        y: 0.,
                        width: 300.,
                        height: 150.,
                    });
                nested_rects.insert(src_f, rect);
            }
        }
        let mut mirror_ids = Vec::new();
        // Pass 1: render non-mirror frames (including nested remote descendants).
        for (&id, child) in &mut self.frames.children {
            if child.is_visual_mirror() {
                mirror_ids.push(id);
                continue;
            }
            let rect = if child.mirror_host.is_some() {
                nested_rects.get(&id).copied()
            } else {
                layout.node_bounds.get(&id).copied()
            };
            let Some(rect) = rect else {
                self.frames.surfaces.remove(&id);
                continue;
            };
            if child.tab.frames.denied || child.tab.js.is_none() {
                self.frames.surfaces.remove(&id);
                child.tab.needs_repaint = false;
                child.tab.needs_style_and_layout = false;
                continue;
            }
            let Some((width, height)) = surface_size(&rect, self.zoom) else {
                self.frames.surfaces.remove(&id);
                continue;
            };
            let visible_caret = caret && self.frames.focus == Some(id);
            let tab = &mut child.tab;
            if self
                .frames
                .surfaces
                .get(&id)
                .is_some_and(|img| img.width == width && img.height == height)
                && !tab.needs_repaint
                && !tab.needs_style_and_layout
                && child.caret == visible_caret
                && tab.zoom == self.zoom
                && tab.dark_mode == self.dark_mode
                && tab.reduced_motion == self.reduced_motion
                && tab.language == self.language
            {
                continue;
            }
            child.caret = visible_caret;
            tab.zoom = self.zoom;
            tab.dark_mode = self.dark_mode;
            if tab.reduced_motion != self.reduced_motion {
                tab.set_reduced_motion(self.reduced_motion);
            }
            if tab.language != self.language {
                tab.set_language(self.language);
            }
            let mut painter = Painter::new(width, height);
            let vp = Rect {
                x: 0.,
                y: 0.,
                width: width as f32,
                height: height as f32,
            };
            tab.paint(&mut painter, fonts, vp, visible_caret);
            let mut image = RgbaImage::new(width, height);
            for (rgba, pixel) in image.data.chunks_exact_mut(4).zip(painter.pixels) {
                rgba.copy_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8, 255]);
            }
            tab.needs_repaint = false;
            self.frames.surfaces.insert(id, image);
        }
        // Pass 2: composite nested remote surfaces into each visual mirror, then paint mirrors.
        for id in mirror_ids {
            let Some(child) = self.frames.children.get_mut(&id) else {
                continue;
            };
            let Some(rect) = layout.node_bounds.get(&id) else {
                self.frames.surfaces.remove(&id);
                continue;
            };
            if child.tab.frames.denied || child.tab.js.is_none() {
                self.frames.surfaces.remove(&id);
                child.tab.needs_repaint = false;
                child.tab.needs_style_and_layout = false;
                continue;
            }
            let Some((width, height)) = surface_size(rect, self.zoom) else {
                self.frames.surfaces.remove(&id);
                continue;
            };
            for &(dst_f, src_f) in &child.mirror_remote_slots {
                if let Some(surface) = self.frames.surfaces.get(&src_f) {
                    child.tab.frames.surfaces.insert(dst_f, surface.clone());
                } else {
                    child.tab.frames.surfaces.remove(&dst_f);
                }
            }
            let visible_caret = caret && self.frames.focus == Some(id);
            let tab = &mut child.tab;
            if self
                .frames
                .surfaces
                .get(&id)
                .is_some_and(|img| img.width == width && img.height == height)
                && !tab.needs_repaint
                && !tab.needs_style_and_layout
                && child.caret == visible_caret
                && tab.zoom == self.zoom
                && tab.dark_mode == self.dark_mode
                && tab.reduced_motion == self.reduced_motion
                && tab.language == self.language
            {
                continue;
            }
            child.caret = visible_caret;
            tab.zoom = self.zoom;
            tab.dark_mode = self.dark_mode;
            if tab.reduced_motion != self.reduced_motion {
                tab.set_reduced_motion(self.reduced_motion);
            }
            if tab.language != self.language {
                tab.set_language(self.language);
            }
            let mut painter = Painter::new(width, height);
            let vp = Rect {
                x: 0.,
                y: 0.,
                width: width as f32,
                height: height as f32,
            };
            tab.paint(&mut painter, fonts, vp, visible_caret);
            let mut image = RgbaImage::new(width, height);
            for (rgba, pixel) in image.data.chunks_exact_mut(4).zip(painter.pixels) {
                rgba.copy_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8, 255]);
            }
            tab.needs_repaint = false;
            self.frames.surfaces.insert(id, image);
        }
    }

    pub(crate) fn set_language(&mut self, lang: crate::i18n::Language) {
        self.language = lang;
        if let Some(js) = &mut self.js {
            js.set_languages(lang.navigator_languages());
        }
        for child in self.frames.children.values_mut() {
            child.tab.set_language(lang);
        }
    }

    pub fn set_reduced_motion(&mut self, reduced: bool) {
        let changed = self.reduced_motion != reduced;
        self.reduced_motion = reduced;
        let js_changed = self
            .js
            .as_mut()
            .is_some_and(|js| js.set_reduced_motion(reduced));
        if changed || js_changed {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        for child in self.frames.children.values_mut() {
            child.tab.set_reduced_motion(reduced);
        }
    }

    pub(super) fn frame_at(&self, vp: Rect, x: f32, y: f32) -> Option<(NodeId, Rect, f32, f32)> {
        if self.frames.children.is_empty() {
            return None;
        }
        let hit = self.hit_test(vp, x, y)?;
        let frame = self.frames.children.get(&hit.node)?;
        let rect = self.layout.as_ref()?.node_bounds.get(&hit.node)?;
        if frame.tab.frames.denied || !self.frames.surfaces.contains_key(&hit.node) {
            return None;
        }
        let viewport = Rect {
            x: 0.,
            y: 0.,
            width: rect.width * self.zoom,
            height: rect.height * self.zoom,
        };
        Some((
            hit.node,
            viewport,
            hit.offset_x * self.zoom,
            hit.offset_y * self.zoom,
        ))
    }
    pub(super) fn frame_coords(&self, id: NodeId, vp: Rect, sx: f32, sy: f32) -> Option<(Rect, f32, f32)> {
        let frame = self.frames.children.get(&id)?;
        if frame.tab.frames.denied || !self.frames.surfaces.contains_key(&id) {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let rect = layout.node_bounds.get(&id)?;
        let scale = self.zoom.max(0.1);
        let offsets = ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y };
        let vx = (sx - vp.x) / scale;
        let vy = (sy - vp.y) / scale;
        let (offset_x, offset_y) = layout.viewport_point_to_node_offset(
            id,
            vx,
            vy,
            self.scroll_x / scale,
            self.scroll_y / scale,
            Some(&offsets),
        )?;
        let viewport = Rect {
            x: 0.,
            y: 0.,
            width: rect.width * self.zoom,
            height: rect.height * self.zoom,
        };
        Some((viewport, offset_x * self.zoom, offset_y * self.zoom))
    }
    pub(super) fn child(&mut self, id: NodeId) -> &mut Tab {
        &mut self.frames.children.get_mut(&id).unwrap().tab
    }
}

#[cfg(test)]
mod stop_loading_tests {
    use super::*;

    #[test]
    fn stop_loading_clears_uncommitted_iframe_document_and_preserves_committed_child() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/parent.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url,
            r#"<!doctype html><body>
                <iframe id="stay" srcdoc="<p>stay</p>"></iframe>
                <iframe id="nav" srcdoc="<p>initial</p>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        for _ in 0..10 {
            tab.tick(&mut storage);
            if !tab.is_loading() && tab.embedded_tabs().count() == 2 {
                break;
            }
        }
        assert_eq!(tab.embedded_tabs().count(), 2);
        let stay_id = tab.doc().unwrap().get_element_by_id("stay").unwrap();
        let nav_id = tab.doc().unwrap().get_element_by_id("nav").unwrap();
        assert!(tab.js.as_ref().unwrap().iframe_docs.contains_key(&stay_id));
        assert!(tab.js.as_ref().unwrap().iframe_docs.contains_key(&nav_id));

        // Simulate `#nav` starting an uncommitted cross-origin navigation whose
        // `nav_generation` bumped before `tick_frames()` cleared `child.loaded`.
        {
            let nav_child = tab.frames.children.get_mut(&nav_id).unwrap();
            nav_child.tab.url = Url::parse("https://cross-origin.example/secret").unwrap();
            nav_child.tab.nav_generation = nav_child.tab.nav_generation.wrapping_add(1);
            assert_ne!(nav_child.loaded, Some(nav_child.tab.nav_generation));
        }

        tab.stop_loading();
        assert!(!tab.is_loading());
        let js = tab.js.as_ref().unwrap();
        // Committed same-origin sibling stays intact; uncommitted child is cleared & restricted.
        assert!(js.iframe_docs.contains_key(&stay_id));
        assert!(!js.frames.restricted.contains(&stay_id));
        assert!(!js.iframe_docs.contains_key(&nav_id));
        assert!(js.frames.restricted.contains(&nav_id));
        assert_eq!(tab.embedded_tabs().count(), 1);
        let nav_child = tab.frames.children.get(&nav_id).unwrap();
        assert_eq!(nav_child.loaded, Some(nav_child.tab.nav_generation));
    }
}
