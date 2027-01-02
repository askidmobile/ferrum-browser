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
pub(super) struct MirrorPointer {
    pub(super) realm: Option<u16>,
    pub(super) path: Vec<NodeId>,
    pub(super) last_init: Option<DomEventInit>,
    pub(super) last_client: Option<(f32, f32)>,
    pub(super) remote_child: Option<NodeId>,
    pub(super) active: Option<(u16, NodeId)>,
    pub(super) suppress_mouse: bool,
}

#[derive(Default)]
pub(super) struct Host {
    pub(super) context: Option<Context>,
    pub(super) parent: bridge::Parent,
    pub(super) denied: bool,
    pub(super) is_visual_mirror: bool,
    pub(super) surfaces: HashMap<NodeId, RgbaImage>,
    children: HashMap<NodeId, Child>,
    scanned: Option<u64>,
    tree: Rc<()>,
    pub(super) focus: Option<NodeId>,
    pub(super) pressed: Option<NodeId>,
    pub(super) mirror_focus_realm: Option<u16>,
    pub(super) mirror_pointer: MirrorPointer,
    pub(super) mirror_press: Option<(u16, NodeId, MouseButton)>,
    pub(super) mirror_press_remote: Option<(NodeId, Rect, f32, f32)>,
    pub(super) ancestor_microtasks_pending: bool,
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
        self.tab.harvest_js_telemetry();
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
            if child.doc_exposed != Some(tab.nav_generation)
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

    pub(super) fn reset(&mut self, owner_scope: u64) {
        let mut retired_scopes = Vec::new();
        for child in self.children.values() {
            child.tab.collect_cache_scopes(&mut retired_scopes);
        }
        self.surfaces.clear();
        self.children.clear();
        self.scanned = None;
        self.focus = None;
        self.pressed = None;
        self.mirror_focus_realm = None;
        self.mirror_pointer = MirrorPointer::default();
        self.mirror_press = None;
        self.mirror_press_remote = None;
        self.ancestor_microtasks_pending = false;
        self.denied = false;
        crate::resource_cache::release_ephemeral_scopes(&retired_scopes, &[owner_scope]);
        crate::resource_cache_host::release_retired_ephemeral_scopes(
            &retired_scopes,
            &[owner_scope],
        );
    }

    fn is_committed_same_origin_child(
        parent_ctx: Option<&Context>,
        parent: &JsRuntime,
        id: NodeId,
        child: &Child,
    ) -> bool {
        if child.is_visual_mirror() {
            return false;
        }
        let tab = child.tab.as_ref();
        let Some(inner) = tab.js.as_ref() else {
            return false;
        };
        (child.doc_exposed == Some(tab.nav_generation)
            || child.loaded == Some(tab.nav_generation))
            && !tab.frames.denied
            && tab.js_enabled
            && !parent.frames.opaque
            && !inner.frames.opaque
            && parent_ctx.is_none_or(|ctx| !ctx.opaque)
            && tab.frames.context.as_ref().is_some_and(|ctx| !ctx.opaque)
            && !parent.frames.restricted.contains(&id)
            && !parent.is_restricted_iframe_node(id)
            && parent.iframe_docs.contains_key(&id)
            && parent.is_connected_frame_node(id)
            && matches!(parent.base_url.scheme.as_str(), "http" | "https")
            && parent.base_url.same_origin(&inner.base_url)
    }

    fn has_same_origin_subtree_microtasks(&self, parent: &JsRuntime) -> bool {
        if self.children.is_empty() || parent.frames.opaque {
            return false;
        }
        self.children.iter().any(|(&id, child)| {
            Self::is_committed_same_origin_child(self.context.as_ref(), parent, id, child)
                && child.tab.js.as_ref().is_some_and(|inner| {
                    inner.has_pending_microtasks()
                        || child.tab.frames.has_same_origin_subtree_microtasks(inner)
                })
        })
    }

    fn has_other_same_origin_subtree_microtasks(
        &self,
        parent: &JsRuntime,
        exclude: NodeId,
    ) -> bool {
        if self.children.len() <= 1 || parent.frames.opaque {
            return false;
        }
        self.children.iter().any(|(&id, child)| {
            id != exclude
                && Self::is_committed_same_origin_child(self.context.as_ref(), parent, id, child)
                && child.tab.js.as_ref().is_some_and(|inner| {
                    inner.has_pending_microtasks()
                        || child.tab.frames.has_same_origin_subtree_microtasks(inner)
                })
        })
    }

    pub(super) fn has_same_origin_descendant_microtasks(&self, parent: &JsRuntime) -> bool {
        if self.children.is_empty() || parent.frames.opaque {
            return false;
        }
        self.children.iter().any(|(&id, child)| {
            Self::is_committed_same_origin_child(self.context.as_ref(), parent, id, child)
                && child
                    .tab
                    .js
                    .as_ref()
                    .is_some_and(|inner| child.tab.frames.has_same_origin_subtree_microtasks(inner))
        })
    }
    pub(super) fn has_child(&self, id: NodeId) -> bool {
        self.children.contains_key(&id)
    }
    pub(super) fn is_visual_mirror(&self, id: NodeId) -> bool {
        self.children.get(&id).is_some_and(Child::is_visual_mirror)
    }
    pub(super) fn child_is_capturing(&self, id: NodeId) -> bool {
        self.children
            .get(&id)
            .is_some_and(|child| !child.tab.frames.denied && child.tab.is_capturing_pointer())
    }
    pub(super) fn keyboard_target(&mut self) -> Option<&mut Tab> {
        let child = self.children.get_mut(&self.focus?)?;
        (!child.tab.frames.denied && !child.is_visual_mirror()).then_some(&mut child.tab)
    }
    pub(super) fn mirror_keyboard_realm(&self, js: Option<&JsRuntime>) -> Option<u16> {
        let id = self.focus?;
        let realm = self.mirror_focus_realm?;
        (self.is_visual_mirror(id) || js.is_some_and(|j| j.owns_in_heap_frame(id))).then_some(realm)
    }
    pub(super) fn sync_mirror_focus(&mut self, js: &JsRuntime) -> bool {
        let mut changed = false;
        for child in self.children.values_mut() {
            if child.is_visual_mirror() {
                changed |= sync_mirror_focus_recursive(js, child);
            }
        }
        changed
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
            let uncommitted = child.doc_exposed != Some(child.tab.nav_generation);
            child.tab.stop_loading();
            if !mirror {
                if uncommitted {
                    if let Some(js) = parent_js.as_deref_mut() {
                        bridge::set_document(js, id, None);
                        if child.parent_realm != 0 {
                            js.on_nested_remote_frame_done(id);
                        }
                    }
                    child.doc_exposed = None;
                    child.tab.doc_committed_gen = None;
                    child.tab.synced_parent_doc_gen = None;
                }
                if child.loaded != Some(child.tab.nav_generation) {
                    child.loaded = Some(child.tab.nav_generation);
                }
            }
        }
    }
}
pub(super) struct Context {
    pub frame_id: NodeId,
    pub policy: EmbedPolicy,
    pub opaque: bool,
    pub no_forms: bool,
    pub extra_depth: usize,
    pub self_path: bridge::FramePath,
    pub parent_path: bridge::FramePath,
    pub grandparent_path: bridge::FramePath,
    pub attr_name: String,
    pub frame_name: String,
    pub prev_origin: Option<String>,
    pub parent_permissions: ferrum_js::fullscreen::PermissionsPolicy,
    pub parent_origin: String,
    pub container_allow: Option<String>,
    pub container_allow_fullscreen: bool,
    pub src_origin: Option<String>,
    pub initial_parent_frames: Vec<bridge::FrameEntry>,
    pub initial_top_frames: Vec<bridge::FrameEntry>,
    pub initial_parent_window_name: Option<String>,
    pub initial_top_window_name: Option<String>,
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
    doc_exposed: Option<u64>,
    caret: bool,
    parent_realm: u16,
    mirror_host: Option<NodeId>,
    mirror_realm: u16,
    mirror_doc_gen: u64,
    mirror_scroll_notified: (f32, f32),
    mirror_to_live: HashMap<NodeId, NodeId>,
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
    /// Explicit host-managed `about:blank` reset (e.g. opaque sandboxed iframe).
    Blank(u64),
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
        let mut nav_referrer = None;
        let source = if let Some((seq, nav)) = nav_override {
            match nav {
                bridge::FrameNav::Url(url, rpol) => {
                    nav_referrer = *rpol;
                    if url.scheme == "about" && url.opaque.as_deref() == Some("blank") {
                        Source::Blank(*seq)
                    } else {
                        Source::Remote(*seq, url.clone())
                    }
                }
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
            referrer: nav_referrer
                .or_else(|| e.get_attr("referrerpolicy").and_then(ReferrerPolicy::parse)),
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

fn same_document_url(a: &Url, b: &Url) -> bool {
    a.scheme == b.scheme
        && a.host == b.host
        && a.port == b.port
        && a.path == b.path
        && a.query == b.query
        && a.opaque == b.opaque
        && a.username() == b.username()
        && a.password() == b.password()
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
            (child.doc_exposed == Some(tab.nav_generation)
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

    fn drain_parent_microtasks_linked(&mut self) {
        let Some(js) = self.js.as_mut() else {
            return;
        };
        if !js.has_pending_microtasks() {
            return;
        }
        self.frames.with_children(js, JsRuntime::tick_microtasks_only);
        if js.dom_mutated {
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        } else if js.canvas_dirty {
            self.needs_repaint = true;
        }
    }

    pub(super) fn in_frame<T>(&mut self, id: NodeId, f: impl FnOnce(&mut Tab) -> T) -> T {
        let child = self.frames.children.get_mut(&id).unwrap();
        let parent_realm = child.parent_realm;
        let result = child.tab.with_parent_in_realm(parent_realm, &mut self.js, f);
        self.drain_parent_microtasks_linked();
        result
    }

    fn container_src_origin(&self, id: NodeId, parent_realm: u16) -> Option<String> {
        let js = self.js.as_ref()?;
        let el = js.doc.as_element(id)?;
        // Per W3C Permissions Policy §7.2, `srcdoc` and absent/empty/`about:blank` `src`
        // attributes inherit the embedding document's origin as the `'src'` origin.
        if el.get_attr("srcdoc").is_some() {
            return None;
        }
        let src = el.get_attr("src").unwrap_or("").trim();
        if src.is_empty() || src.eq_ignore_ascii_case("about:blank") {
            return None;
        }
        let base_url = js.document_base_url_for_realm(parent_realm);
        let resolved = base_url
            .join_subresource(src)
            .ok()
            .or_else(|| Url::parse_web(src, Some(base_url)).ok());
        Some(resolved.map_or_else(|| String::from("null"), |u| u.web_origin()))
    }

    fn embed(
        &mut self,
        id: NodeId,
        spec: Spec,
        inherit: InheritPolicy,
        inherit_csp: Option<CspPolicy>,
        preserved_name: Option<(String, Option<String>)>,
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
            parent_policy: inherit_csp.or_else(|| self.csp.clone()),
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
            || self.frames.context.as_ref().is_some_and(|p| p.opaque)
            || self.popup_sandbox.is_some_and(|sb| !sb.allow_same_origin);
        let no_forms = inherit.no_forms
            || !spec.allows("allow-forms")
            || self.frames.context.as_ref().is_some_and(|p| p.no_forms)
            || self.popup_sandbox.is_some_and(|sb| !sb.allow_forms);
        let mut child_popup_sandbox = self.popup_sandbox;
        if let Some(in_heap_sb) = self
            .js
            .as_ref()
            .and_then(|js| js.realm_effective_popup_sandbox(inherit.parent_realm))
        {
            child_popup_sandbox = Some(
                child_popup_sandbox.map_or(in_heap_sb, |prev| prev.intersect(in_heap_sb)),
            );
        }
        if let Some(attr) = &spec.sandbox {
            let frame_sb = ferrum_js::PopupSandbox::from_attr(attr);
            child_popup_sandbox = Some(
                child_popup_sandbox.map_or(frame_sb, |prev| prev.intersect(frame_sb)),
            );
        }
        let mut client = self.http.clone();
        if opaque {
            client.cookies = ferrum_net::CookieJar::new();
            client.cache = ferrum_net::HttpCache::new();
        } else {
            client.cookies = client.cookies.for_top_level(&self.url);
        }
        let (attr_name, container_allow, container_allow_fullscreen) = self
            .js
            .as_ref()
            .and_then(|js| js.doc.as_element(id))
            .map(|el| {
                let name = el.get_attr("name").unwrap_or("").to_owned();
                let allow = el.get_attr("allow").map(str::to_owned);
                let allow_fs = el.get_attr("allowfullscreen").is_some();
                (name, allow, allow_fs)
            })
            .unwrap_or_else(|| (String::new(), None, false));
        let (frame_name, prev_origin) = match preserved_name {
            Some((name, origin)) => (name, origin),
            None => (attr_name.clone(), None),
        };
        let src_origin = self.container_src_origin(id, inherit.parent_realm);
        let parent_origin = self.url.web_origin();
        let mut parent_permissions = self.permissions_policy.clone();
        deny_in_heap_feature_restrictions(
            &mut parent_permissions,
            self.js.as_ref(),
            inherit.parent_realm,
        );
        let initial_parent_frames = self.build_parent_frame_entries(inherit.parent_realm, id);
        let initial_top_frames = self.build_top_frame_entries(
            inherit.parent_realm,
            inherit.mirror_host,
            inherit.extra_depth,
            &initial_parent_frames,
        );
        let mut tab = Box::new(Tab::empty(
            self.id,
            self.url.clone(),
            client,
            storage,
            300.,
            150.,
        ));
        // Frames inherit their embedder's processed-cache scope so an opaque
        // context's descendants stay inside its isolation; an opaque
        // sandboxed frame gets a fresh ephemeral scope of its own.
        tab.resource_cache_scope = self.resource_cache_scope;
        tab.ephemeral_owner = self.ephemeral_owner;
        tab.ephemeral_scope_base = self.ephemeral_scope_base;
        // srcdoc/written frames inherit the embedder's document cache policy;
        // remote children replace it from their own MainDocument response.
        tab.document_cacheable = self.document_cacheable;
        if opaque {
            // Opaque sandboxed frame: never share processed artifacts with
            // the embedding document or its profile. Its scopes draw offsets
            // from the parent tab's host-issued base range.
            self.ensure_ephemeral_base();
            tab.ephemeral_owner = self.ephemeral_owner;
            tab.ephemeral_scope_base = self.ephemeral_scope_base;
            tab.resource_cache_scope =
                crate::resource_cache::ephemeral_scope_for(self.ephemeral_scope_base);
        }
        tab.preserve_net_log = self.preserve_net_log;
        if let Some(waker) = &self.net_waker {
            tab.set_net_waker(Arc::clone(waker));
        }
        tab.session_storage = if opaque {
            Default::default()
        } else {
            self.session_storage.clone()
        };
        tab.page_visible = self.page_visible;
        tab.page_focused = self.page_focused && self.frames.focus == Some(id);
        let (parent_path, grandparent_path, mut self_path) =
            if let Some(ctx) = self.frames.context.as_ref() {
                (ctx.self_path, ctx.parent_path, ctx.self_path)
            } else {
                let mut pp = bridge::FramePath::default();
                if let Some(host_id) = inherit.mirror_host {
                    pp.push_back(host_id);
                }
                (pp, bridge::FramePath::default(), bridge::FramePath::default())
            };
        self_path.push_back(id);
        let initial_parent_window_name = self.current_window_name().filter(|n| !n.is_empty());
        let initial_top_window_name = if self.frames.context.is_none() {
            initial_parent_window_name.clone()
        } else {
            self.frames
                .context
                .as_ref()
                .and_then(|c| c.initial_top_window_name.clone())
        };
        tab.frames.context = Some(Context {
            frame_id: id,
            policy,
            opaque,
            no_forms,
            extra_depth,
            self_path,
            parent_path,
            grandparent_path,
            attr_name,
            frame_name,
            prev_origin,
            parent_permissions: parent_permissions.clone(),
            parent_origin: parent_origin.clone(),
            container_allow: container_allow.clone(),
            container_allow_fullscreen,
            src_origin: src_origin.clone(),
            initial_parent_frames,
            initial_top_frames,
            initial_parent_window_name,
            initial_top_window_name,
        });
        tab.frames.is_visual_mirror = is_visual_mirror;
        tab.frames.tree = self.frames.tree.clone();
        tab.popup_sandbox = child_popup_sandbox;
        tab.host_named_windows = self.host_named_windows.clone();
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
        let mut mirror_realm = 0u16;
        let mut mirror_doc_gen = 0u64;
        let mut mirror_scroll_notified = (0.0f32, 0.0f32);
        let mut mirror_to_live = HashMap::new();
        let mut mirror_remote_slots = Vec::new();
        match &spec.source {
            Source::VisualMirror(_, _) => {
                if let Some(mirror) = self
                    .js
                    .as_ref()
                    .and_then(|js| js.clone_in_heap_frame_doc(id))
                {
                    let (realm, doc_gen, scroll_notified, to_live, remote_slots) = install_mirror_doc(
                        &mut tab,
                        mirror,
                        self.csp.as_ref(),
                        storage,
                        None,
                    );
                    mirror_realm = realm;
                    mirror_doc_gen = doc_gen;
                    mirror_scroll_notified = scroll_notified;
                    mirror_to_live = to_live;
                    mirror_remote_slots = remote_slots;
                } else {
                    tab.install_document(
                        self.url.clone(),
                        String::new(),
                        Document::new(),
                        None,
                        self.csp.clone(),
                        storage,
                    );
                }
            }
            Source::Blank(_) => {
                let blank_url = Url::parse("about:blank").expect("about:blank is valid");
                // An about:blank child inherits the parent's Permissions-Policy
                // (including container `allow`), so policy denials propagate.
                let child_policy = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
                    &parent_permissions,
                    &parent_origin,
                    container_allow.as_deref(),
                    container_allow_fullscreen,
                    src_origin.as_deref(),
                    &parent_origin,
                    opaque,
                );
                tab.allow_fullscreen = child_policy.allows_self("fullscreen", &parent_origin);
                tab.permissions_policy = child_policy;
                tab.with_parent_in_realm(inherit.parent_realm, &mut self.js, |frame| {
                    frame.install_html_document(
                        blank_url,
                        String::new(),
                        None,
                        self.csp.clone(),
                        storage,
                    )
                });
            }
            Source::Inline(contents) => {
                let child_policy = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
                    &parent_permissions,
                    &parent_origin,
                    container_allow.as_deref(),
                    container_allow_fullscreen,
                    src_origin.as_deref(),
                    &parent_origin,
                    opaque,
                );
                tab.allow_fullscreen = child_policy.allows_self("fullscreen", &parent_origin);
                tab.permissions_policy = child_policy;
                tab.with_parent_in_realm(inherit.parent_realm, &mut self.js, |frame| {
                    frame.install_srcdoc_document(
                        self.url.clone(),
                        contents.clone(),
                        None,
                        self.csp.clone(),
                        storage,
                    )
                });
            }
            Source::Written(_, contents) => {
                let child_policy = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
                    &parent_permissions,
                    &parent_origin,
                    container_allow.as_deref(),
                    container_allow_fullscreen,
                    src_origin.as_deref(),
                    &parent_origin,
                    opaque,
                );
                tab.allow_fullscreen = child_policy.allows_self("fullscreen", &parent_origin);
                tab.permissions_policy = child_policy;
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
                        bridge::FrameNav::Url(_, _) => None,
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
        let doc_exposed = if is_visual_mirror {
            Some(tab.nav_generation)
        } else {
            tab.synced_parent_doc_gen
        };
        self.frames.children.insert(
            id,
            Child {
                spec,
                inherit,
                tab,
                loaded,
                doc_exposed,
                caret: false,
                parent_realm: inherit.parent_realm,
                mirror_host: inherit.mirror_host,
                mirror_realm,
                mirror_doc_gen,
                mirror_scroll_notified,
                mirror_to_live,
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
        if self.frames.is_visual_mirror {
            return;
        }
        let Some(js) = self.js.as_mut() else {
            return;
        };
        if self.frames.scanned == Some(js.doc.dirty_generation) {
            return;
        }
        let mut specs: Vec<(NodeId, Spec, InheritPolicy, Option<CspPolicy>)> = Vec::new();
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
                specs.push((id, spec, InheritPolicy::default(), None));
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
                    info.csp,
                ));
            }
        }
        let mut mirror_updates: Vec<(NodeId, Spec, ferrum_js::MirrorDoc)> = Vec::new();
        let mut stale = Vec::new();
        for (&id, child) in &self.frames.children {
            if let Some((_, new_spec, inherit, _)) = specs.iter().find(|(n, _, _, _)| *n == id) {
                if *new_spec == child.spec && child.inherit == *inherit {
                    continue;
                }
                if child.is_visual_mirror()
                    && matches!(new_spec.source, Source::VisualMirror(..))
                    && child.spec.sandbox == new_spec.sandbox
                    && child.spec.referrer == new_spec.referrer
                    && child.inherit == *inherit
                    && let Some(mirror) = js.clone_in_heap_frame_doc(id)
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
                        mirror,
                    ));
                    continue;
                }
            }
            stale.push((id, child.is_visual_mirror()));
        }
        let mut preserved_names: HashMap<NodeId, (String, Option<String>)> = HashMap::new();
        let mut retired_children: Vec<(Box<Tab>, bool)> = Vec::new();
        let mut retired_scopes: Vec<u64> = Vec::new();
        for (id, was_mirror) in stale {
            let removed = self.frames.children.remove(&id);
            if let Some(prev_child) = removed {
                prev_child.tab.collect_cache_scopes(&mut retired_scopes);
                if !was_mirror
                    && specs.iter().any(|(n, _, _, _)| *n == id)
                    && let Some(prev_ctx) = prev_child.tab.frames.context.as_ref()
                {
                    let name = prev_child
                        .tab
                        .js
                        .as_ref()
                        .map(bridge::window_name)
                        .unwrap_or_else(|| prev_ctx.frame_name.clone());
                    preserved_names.insert(id, (name, prev_ctx.prev_origin.clone()));
                }
                retired_children.push((prev_child.tab, was_mirror));
            }
            self.frames.surfaces.remove(&id);
        if let Some(js) = self.js.as_mut() {
            js.frame_surfaces.remove(&id);
        }
            if self.frames.focus == Some(id) {
                self.frames.focus = None;
                self.frames.mirror_focus_realm = None;
            }
            if self.frames.pressed == Some(id) {
                self.frames.pressed = None;
                self.frames.mirror_press = None;
            }
            if !specs.iter().any(|(n, _, _, _)| *n == id) && !js.owns_in_heap_frame(id) {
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
        for (mut child_tab, was_mirror) in retired_children {
            self.retire_child_telemetry(&mut child_tab, true);
            if !was_mirror && self.preserve_net_log {
                self.absorb_removed_child_net_logs(&mut child_tab);
            }
        }
        let mirror_updated = !mirror_updates.is_empty();
        for (id, spec, mirror) in mirror_updates {
            if let Some(child) = self.frames.children.get_mut(&id) {
                let preserved = snapshot_mirror_css_tree(child);
                child.spec = spec;
                let (realm, doc_gen, scroll_notified, to_live, remote_slots) = install_mirror_doc(
                    &mut child.tab,
                    mirror,
                    self.csp.as_ref(),
                    storage,
                    Some(preserved),
                );
                child.mirror_realm = realm;
                child.mirror_doc_gen = doc_gen;
                child.mirror_scroll_notified = scroll_notified;
                child.mirror_to_live = to_live;
                child.mirror_remote_slots = remote_slots;
                child.loaded = Some(child.tab.nav_generation);
                child.doc_exposed = Some(child.tab.nav_generation);
            }
        }
        if mirror_updated {
            self.needs_repaint = true;
            self.bump_paint_epoch();
        }
        for (id, spec, inherit, inherit_csp) in specs {
            if !self.frames.children.contains_key(&id) {
                let preserved = preserved_names.remove(&id);
                self.embed(id, spec, inherit, inherit_csp, preserved, storage);
            }
        }
        self.release_dropped_child_scopes(&retired_scopes);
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

    fn frame_entry_name(
        &self,
        js: &JsRuntime,
        nid: NodeId,
        parent_non_opaque: bool,
        parent_http: bool,
    ) -> String {
        if let Some(child) = self.frames.children.get(&nid)
            && !child.is_visual_mirror()
        {
            let same_origin_child = !child.tab.frames.denied
                && parent_non_opaque
                && parent_http
                && child.tab.frames.context.as_ref().is_none_or(|c| !c.opaque)
                && self.url.same_origin(&child.tab.url);
            if same_origin_child {
                child
                    .tab
                    .js
                    .as_ref()
                    .map(bridge::window_name)
                    .or_else(|| {
                        child
                            .tab
                            .frames
                            .context
                            .as_ref()
                            .map(|c| c.frame_name.clone())
                    })
                    .unwrap_or_else(|| js.doc.get_attribute(nid, "name").unwrap_or_default())
            } else {
                js.doc.get_attribute(nid, "name").unwrap_or_default()
            }
        } else if !js.frames.restricted.contains(&nid)
            && let Some(realm) = bridge::active_realm_for_frame(js, nid)
        {
            bridge::window_name_for_realm(js, realm)
                .unwrap_or_else(|| js.doc.get_attribute(nid, "name").unwrap_or_default())
        } else {
            js.doc.get_attribute(nid, "name").unwrap_or_default()
        }
    }

    fn build_descendant_frame_entries(
        &self,
        parent_realm: u16,
        prefix_path: bridge::FramePath,
        depth_left: usize,
    ) -> Vec<bridge::FrameEntry> {
        if depth_left == 0 {
            return Vec::new();
        }
        let Some(js) = self.js.as_ref() else {
            return Vec::new();
        };
        let connected = bridge::connected_iframes_in_realm(js, parent_realm);
        let parent_non_opaque = self.frames.context.as_ref().is_none_or(|c| !c.opaque);
        let parent_http = matches!(self.url.scheme.as_str(), "http" | "https");
        let mut out = Vec::with_capacity(connected.len());
        for nid in connected {
            let mut path = prefix_path;
            path.push_back(nid);
            let name = self.frame_entry_name(js, nid, parent_non_opaque, parent_http);
            let children = if let Some(child) = self.frames.children.get(&nid)
                && !child.is_visual_mirror()
            {
                child
                    .tab
                    .build_descendant_frame_entries(0, path, depth_left - 1)
            } else if let Some(realm) = bridge::active_realm_for_frame(js, nid) {
                self.build_descendant_frame_entries(realm, path, depth_left - 1)
            } else {
                Vec::new()
            };
            out.push(bridge::FrameEntry {
                node_id: nid,
                name,
                target: bridge::ChildTarget::RemotePath(path),
                children,
            });
        }
        out
    }

    fn build_parent_frame_entries(
        &self,
        parent_realm: u16,
        self_frame: NodeId,
    ) -> Vec<bridge::FrameEntry> {
        let Some(js) = self.js.as_ref() else {
            return Vec::new();
        };
        let connected = bridge::connected_iframes_in_realm(js, parent_realm);
        let parent_non_opaque = self.frames.context.as_ref().is_none_or(|c| !c.opaque);
        let parent_http = matches!(self.url.scheme.as_str(), "http" | "https");
        let parent_prefix = self
            .frames
            .context
            .as_ref()
            .map_or_else(bridge::FramePath::default, |c| c.self_path);
        let mut out = Vec::with_capacity(connected.len());
        for nid in connected {
            let mut path = parent_prefix;
            path.push_back(nid);
            let name = self.frame_entry_name(js, nid, parent_non_opaque, parent_http);
            let children = if let Some(child) = self.frames.children.get(&nid)
                && !child.is_visual_mirror()
            {
                child
                    .tab
                    .build_descendant_frame_entries(0, path, MAX_DEPTH)
            } else if let Some(realm) = bridge::active_realm_for_frame(js, nid) {
                self.build_descendant_frame_entries(realm, path, MAX_DEPTH)
            } else {
                Vec::new()
            };
            let target = if nid == self_frame {
                bridge::ChildTarget::SelfWindow
            } else {
                bridge::ChildTarget::Sibling(nid)
            };
            out.push(bridge::FrameEntry {
                node_id: nid,
                name,
                target,
                children,
            });
        }
        out
    }

    fn build_top_frame_entries(
        &self,
        parent_realm: u16,
        mirror_host: Option<NodeId>,
        extra_depth: usize,
        parent_entries: &[bridge::FrameEntry],
    ) -> Vec<bridge::FrameEntry> {
        let Some(ctx) = &self.frames.context else {
            if parent_realm == 0 {
                return parent_entries.to_vec();
            }
            let root_frame = mirror_host.unwrap_or(NodeId(0));
            return self
                .build_parent_frame_entries(0, root_frame)
                .into_iter()
                .map(|e| bridge::FrameEntry {
                    node_id: e.node_id,
                    name: e.name,
                    target: match e.target {
                        bridge::ChildTarget::SelfWindow => {
                            if extra_depth <= 1 {
                                bridge::ChildTarget::ParentWindow
                            } else {
                                bridge::ChildTarget::TopChild(e.node_id)
                            }
                        }
                        bridge::ChildTarget::ParentWindow => {
                            bridge::ChildTarget::TopChild(e.node_id)
                        }
                        bridge::ChildTarget::Sibling(n) | bridge::ChildTarget::TopChild(n) => {
                            bridge::ChildTarget::TopChild(n)
                        }
                        bridge::ChildTarget::RemotePath(p) => bridge::ChildTarget::RemotePath(p),
                    },
                    children: e.children,
                })
                .collect();
        };
        let self_depth = ctx.policy.ancestors.len().saturating_add(ctx.extra_depth);
        let source = if self_depth <= 1 {
            &ctx.initial_parent_frames
        } else {
            &ctx.initial_top_frames
        };
        // Only a direct child of a depth-1 frame (with parent_realm == 0) has
        // `self` as its immediate `ParentWindow` in `top.frames`; deeper frames
        // (e.g. top -> A -> B -> C) must rebase A to `TopChild(e.node_id)` so
        // `C`'s `top.frames["A"]` resolves to A rather than C's parent B.
        let direct_child_of_top_child = self_depth <= 1 && parent_realm == 0;
        source
            .iter()
            .map(|e| bridge::FrameEntry {
                node_id: e.node_id,
                name: e.name.clone(),
                target: match e.target {
                    bridge::ChildTarget::SelfWindow if direct_child_of_top_child => {
                        bridge::ChildTarget::ParentWindow
                    }
                    bridge::ChildTarget::SelfWindow | bridge::ChildTarget::ParentWindow => {
                        bridge::ChildTarget::TopChild(e.node_id)
                    }
                    bridge::ChildTarget::Sibling(n) | bridge::ChildTarget::TopChild(n) => {
                        bridge::ChildTarget::TopChild(n)
                    }
                    bridge::ChildTarget::RemotePath(p) => bridge::ChildTarget::RemotePath(p),
                },
                children: e.children.clone(),
            })
            .collect()
    }

    fn sync_children_frame_hierarchy(&mut self) {
        let name_updates = self
            .js
            .as_mut()
            .map(|js| std::mem::take(&mut js.frames.name_updates))
            .unwrap_or_default();
        for (id, new_name) in name_updates {
            if let Some(child) = self.frames.children.get_mut(&id)
                && !child.is_visual_mirror()
            {
                if let Some(ctx) = child.tab.frames.context.as_mut() {
                    ctx.attr_name = new_name.clone();
                    ctx.frame_name = new_name.clone();
                }
                if let Some(rt) = child.tab.js.as_mut() {
                    bridge::set_window_name(rt, &new_name);
                }
            }
        }
        if self.frames.children.is_empty() {
            return;
        }
        let child_ids: Vec<(NodeId, u16, Option<NodeId>, usize)> = self
            .frames
            .children
            .iter()
            .filter_map(|(&id, c)| {
                (!c.is_visual_mirror()).then_some((
                    id,
                    c.parent_realm,
                    c.mirror_host,
                    c.inherit.extra_depth,
                ))
            })
            .collect();
        if child_ids.is_empty() {
            return;
        }
        let parent_opaque = self.frames.context.as_ref().is_some_and(|c| c.opaque);
        let parent_http = matches!(self.url.scheme.as_str(), "http" | "https");
        let mut updates = Vec::with_capacity(child_ids.len());
        for (id, parent_realm, mirror_host, extra_depth) in child_ids {
            let parent_entries = self.build_parent_frame_entries(parent_realm, id);
            let top_entries =
                self.build_top_frame_entries(parent_realm, mirror_host, extra_depth, &parent_entries);
            let (container_allow, container_allow_fs) = self
                .js
                .as_ref()
                .and_then(|js| js.doc.as_element(id))
                .map(|el| {
                    (
                        el.get_attr("allow").map(str::to_owned),
                        el.get_attr("allowfullscreen").is_some(),
                    )
                })
                .unwrap_or((None, false));
            let container_src_origin = self.container_src_origin(id, parent_realm);
            let mut child_path = self
                .frames
                .context
                .as_ref()
                .map_or_else(bridge::FramePath::default, |c| c.self_path);
            child_path.push_back(id);
            let child_entries = self
                .frames
                .children
                .get(&id)
                .map(|c| c.tab.build_descendant_frame_entries(0, child_path, MAX_DEPTH))
                .unwrap_or_default();
            let child_name_for_parent = self.frames.children.get(&id).and_then(|c| {
                let child_opaque = c.tab.frames.context.as_ref().is_some_and(|ctx| ctx.opaque);
                let same_origin_child = !c.tab.frames.denied
                    && !parent_opaque
                    && !child_opaque
                    && parent_http
                    && self.url.same_origin(&c.tab.url);
                if same_origin_child {
                    c.tab
                        .js
                        .as_ref()
                        .map(bridge::window_name)
                        .or_else(|| c.tab.frames.context.as_ref().map(|ctx| ctx.frame_name.clone()))
                } else {
                    None
                }
            });
            updates.push((
                id,
                parent_entries,
                top_entries,
                container_allow,
                container_allow_fs,
                container_src_origin,
                child_entries,
                child_name_for_parent,
            ));
        }
        let self_eff_origin = self.effective_origin();
        let self_window_name = self.current_window_name().filter(|n| !n.is_empty());
        let top_window_name_raw = if self.frames.context.is_none() {
            self_window_name.clone()
        } else {
            self.frames
                .context
                .as_ref()
                .and_then(|c| c.initial_top_window_name.clone())
        };
        for (
            id,
            parent_entries,
            top_entries,
            container_allow,
            container_allow_fs,
            container_src_origin,
            child_entries,
            child_name_for_parent,
        ) in updates
        {
            if let Some(js) = self.js.as_mut() {
                bridge::set_child_frame_entries(js, id, child_entries);
                bridge::set_child_frame_name(js, id, child_name_for_parent);
            }
            if let Some(child) = self.frames.children.get_mut(&id) {
                let child_opaque = child
                    .tab
                    .frames
                    .context
                    .as_ref()
                    .is_some_and(|c| c.opaque);
                let child_eff_origin = child.tab.effective_origin();
                let same_origin_parent = !child.tab.frames.denied
                    && !parent_opaque
                    && !child_opaque
                    && self_eff_origin != "null"
                    && child_eff_origin == self_eff_origin;
                let same_origin_top = !child.tab.frames.denied
                    && !child_opaque
                    && child_eff_origin != "null"
                    && child
                        .tab
                        .frames
                        .context
                        .as_ref()
                        .and_then(|c| c.policy.ancestors.first())
                        .is_some_and(|top| {
                            matches!(top.scheme.as_str(), "http" | "https")
                                && top.web_origin() == child_eff_origin
                        });
                if let Some(ctx) = child.tab.frames.context.as_mut() {
                    ctx.initial_parent_frames = parent_entries.clone();
                    ctx.initial_top_frames = top_entries.clone();
                    ctx.initial_parent_window_name = self_window_name.clone();
                    ctx.initial_top_window_name = top_window_name_raw.clone();
                    // Dynamic `allow`/`allowfullscreen` changes are stored for
                    // future child navigations and live in-heap checks. An
                    // already-committed child Tab keeps the `permissions_policy`
                    // and runtime clipboard/fullscreen flags computed at commit;
                    // recomputing those live is a known T-018 P3 remainder.
                    ctx.container_allow = container_allow;
                    ctx.container_allow_fullscreen = container_allow_fs;
                    ctx.src_origin = container_src_origin;
                }
                if let Some(rt) = child.tab.js.as_mut() {
                    bridge::sync_remote_state(
                        rt,
                        parent_entries,
                        top_entries,
                        same_origin_parent,
                        same_origin_parent
                            .then(|| self_window_name.clone())
                            .flatten(),
                        same_origin_top
                            .then(|| top_window_name_raw.clone())
                            .flatten(),
                    );
                }
            }
        }
    }

    fn deliver_along_path(
        &mut self,
        mut target_path: bridge::FramePath,
        source_path: bridge::FramePath,
        msg: Message,
    ) {
        let Some(next_id) = target_path.pop_front() else {
            return;
        };
        if let Some(child) = self.frames.children.get_mut(&next_id)
            && !child.is_visual_mirror()
        {
            if target_path.is_empty() {
                let parent_realm = child.parent_realm;
                let source_ep = if source_path.is_empty() {
                    Endpoint::Top
                } else if source_path.len == 1 {
                    Endpoint::TopChild(source_path.nodes[0])
                } else {
                    Endpoint::RemotePath(source_path)
                };
                child.tab.with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                    if let Some(rt) = &mut tab.js {
                        bridge::deliver(rt, source_ep, msg);
                    }
                });
            } else {
                child.tab.deliver_along_path(target_path, source_path, msg);
            }
        } else if target_path.is_empty()
            && let Some(target_realm) = self
                .js
                .as_ref()
                .and_then(|js| bridge::active_realm_for_frame(js, next_id))
        {
            let source_ep = if source_path.is_empty() {
                Endpoint::Local
            } else if source_path.len == 1 {
                Endpoint::Child(source_path.nodes[0])
            } else {
                Endpoint::RemotePath(source_path)
            };
            if let Some(js) = self.js.as_mut()
                && let Some(prev) = js.enter_active_realm(target_realm)
            {
                bridge::deliver(js, source_ep, msg);
                js.leave_realm(prev);
            }
        }
    }

    fn navigate_child_frame(
        &mut self,
        target_id: NodeId,
        url: Url,
        replace: bool,
        referrer_policy: Option<ferrum_net::ReferrerPolicy>,
        storage: &mut BrowserStorage,
    ) {
        if let Some(child) = self.frames.children.get_mut(&target_id)
            && !child.is_visual_mirror()
            && !child.tab.frames.denied
        {
            let committed = child.doc_exposed == Some(child.tab.nav_generation)
                || child.loaded == Some(child.tab.nav_generation);
            let current_url = child
                .tab
                .js
                .as_ref()
                .map_or(&child.tab.url, |rt| &rt.base_url);
            if committed && url.fragment.is_some() && same_document_url(current_url, &url) {
                let parent_realm = child.parent_realm;
                let url_for_nav = url.clone();
                child
                    .tab
                    .with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                        if let Some(rt) = tab.js.as_mut() {
                            rt.apply_same_document_fragment(url_for_nav, replace);
                            tab.apply_history_changes();
                        } else {
                            tab.fragment_entry(url_for_nav, !replace);
                        }
                    });
                let updated_url = self.frames.children.get(&target_id).map(|c| {
                    c.tab
                        .js
                        .as_ref()
                        .map_or_else(|| c.tab.url.clone(), |rt| rt.base_url.clone())
                });
                if let (Some(js), Some(updated_url)) = (self.js.as_mut(), updated_url) {
                    bridge::sync_mirror_url(js, target_id, &updated_url);
                }
                self.needs_repaint = true;
                return;
            }
            if matches!(url.scheme.as_str(), "http" | "https")
                && child.tab.frames.context.as_ref().is_some_and(|ctx| {
                    ctx.policy.allows(&url) && !ctx.policy.ancestors.iter().any(|a| a == &url)
                })
                && self.url.allows_navigation_to(&url)
            {
                let next_restricted = self.frames.context.as_ref().is_some_and(|c| c.opaque)
                    || self.js.as_ref().is_some_and(|js| {
                        js.frames.opaque
                            || !js.doc.as_element(target_id).is_some_and(|el| {
                                el.get_attr("sandbox").is_none_or(|flags| {
                                    flags
                                        .split_ascii_whitespace()
                                        .any(|s| s.eq_ignore_ascii_case("allow-same-origin"))
                                })
                            })
                    })
                    || !self.url.same_origin(&url);
                if let Some(js) = self.js.as_mut() {
                    js.frames.pending_child_ops.retain(|(id, _)| *id != target_id);
                    // Never lift `restricted` early before the new document commits.
                    if next_restricted {
                        js.frames.restricted.insert(target_id);
                    }
                }
                let mut req = HttpRequest::subresource_get(url, &self.url);
                req.referrer_policy = referrer_policy.or(child.spec.referrer);
                req.initiator_url = Some(self.url.clone());
                child.tab.send_request(req, !replace, storage);
                return;
            }
        }
        if let Some(js) = self.js.as_mut() {
            if bridge::navigate_in_heap_frame(js, target_id, url.clone(), replace, referrer_policy)
            {
                return;
            }
            bridge::schedule_child_nav_with_referrer(js, target_id, url, referrer_policy);
        }
    }

    fn navigate_along_path(
        &mut self,
        mut target_path: bridge::FramePath,
        url: Url,
        replace: bool,
        referrer_policy: Option<ferrum_net::ReferrerPolicy>,
        storage: &mut BrowserStorage,
    ) {
        let Some(next_id) = target_path.pop_front() else {
            return;
        };
        if target_path.is_empty() {
            self.navigate_child_frame(next_id, url, replace, referrer_policy, storage);
            return;
        }
        if let Some(child) = self.frames.children.get_mut(&next_id)
            && !child.is_visual_mirror()
        {
            child
                .tab
                .navigate_along_path(target_path, url, replace, referrer_policy, storage);
        }
    }

    pub(super) fn propagate_focused_child_activity(&mut self, visible: bool, focused: bool) {
        if let Some(focused_child) = self.frames.focus
            && let Some(child) = self.frames.children.get_mut(&focused_child)
            && !child.is_visual_mirror()
        {
            let parent_realm = child.parent_realm;
            child
                .tab
                .with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                    tab.set_page_activity(visible, focused);
                });
        }
    }

    pub(super) fn focus_remote_child(&mut self, id: NodeId, focus: bool) {
        if focus {
            if !self.frames.has_child(id) || self.frames.is_visual_mirror(id) {
                return;
            }
            if let Some(prev) = self.frames.focus
                && prev != id
                && !self.frames.is_visual_mirror(prev)
                && let Some(prev_child) = self.frames.children.get_mut(&prev)
            {
                let page_visible = self.page_visible;
                let parent_realm = prev_child.parent_realm;
                prev_child
                    .tab
                    .with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                        tab.set_page_activity(page_visible, false);
                        if let Some(cjs) = tab.js.as_mut() {
                            input::move_focus(cjs, None, &mut tab.edited_field);
                        }
                    });
            }
            self.mirror_blur();
            self.frames.focus = Some(id);
            if let Some(js) = self.js.as_mut() {
                input::move_focus(js, Some(id), &mut self.edited_field);
                self.interaction.focused = js.focused_node_in_main_realm();
                // When this embedded tab focuses one of its own children (via
                // `Endpoint::Local`, `Endpoint::Sibling`, or `Endpoint::Child`),
                // propagate focus up to the embedding ancestor chain so the top
                // tab routes keyboard focus and `page_focused` down to the child.
                if self.frames.context.is_some()
                    && (!self.page_focused
                        || js.frames.focus_outbox.iter().any(|r| !r.focus))
                    && js.frames.focus_outbox.len() < 64
                {
                    js.frames.focus_outbox.push_back(bridge::RemoteFocus {
                        to: Endpoint::Local,
                        focus: true,
                    });
                }
            }
            if let Some(child) = self.frames.children.get_mut(&id) {
                let page_visible = self.page_visible;
                let page_focused = self.page_focused;
                let parent_realm = child.parent_realm;
                child.tab.with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                    tab.set_page_activity(page_visible, page_focused);
                });
            }
            self.needs_repaint = true;
        } else {
            let was_focused = self.frames.focus == Some(id);
            if was_focused {
                self.frames.focus = None;
            }
            if let Some(child) = self.frames.children.get_mut(&id)
                && !child.is_visual_mirror()
                && (was_focused || child.tab.page_focused)
            {
                let page_visible = self.page_visible;
                let parent_realm = child.parent_realm;
                child.tab.with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                    tab.set_page_activity(page_visible, false);
                    if let Some(cjs) = tab.js.as_mut() {
                        input::move_focus(cjs, None, &mut tab.edited_field);
                    }
                });
            }
            if let Some(js) = self.js.as_mut()
                && js.focused_node == Some(id)
            {
                input::move_focus(js, None, &mut self.edited_field);
                self.interaction.focused = js.focused_node_in_main_realm();
            }
            if was_focused {
                self.needs_repaint = true;
            }
        }
    }

    fn focus_along_path(&mut self, mut target_path: bridge::FramePath, focus: bool) {
        let Some(next_id) = target_path.pop_front() else {
            return;
        };
        if target_path.is_empty() {
            self.focus_remote_child(next_id, focus);
            return;
        }
        if focus {
            self.focus_remote_child(next_id, true);
        }
        if let Some(child) = self.frames.children.get_mut(&next_id)
            && !child.is_visual_mirror()
        {
            child.tab.focus_along_path(target_path, focus);
        }
    }

    pub(super) fn tick_frames(&mut self, storage: &mut BrowserStorage) {
        self.discover_frames(storage);
        self.sync_children_frame_hierarchy();
        let child_ops = match self.js.as_mut() {
            Some(js) => std::mem::take(&mut js.frames.pending_child_ops),
            None => return,
        };
        for (id, op) in child_ops {
            let allowed_by_parent = self.js.as_ref().is_some_and(|p| {
                !self.frames.context.as_ref().is_some_and(|c| c.opaque)
                    && !p.frames.opaque
                    && !p.frames.restricted.contains(&id)
                    && !p.is_restricted_iframe_node(id)
                    && p.is_connected_frame_node(id)
            });
            if !allowed_by_parent {
                continue;
            }
            let Some(child) = self.frames.children.get_mut(&id) else {
                continue;
            };
            if child.is_visual_mirror()
                || child.tab.frames.denied
                || child.tab.frames.context.as_ref().is_none_or(|c| c.opaque)
                || !self.url.same_origin(&child.tab.url)
            {
                continue;
            }
            match op {
                bridge::ChildLocationOp::Fragment { url, replace } => {
                    if (child.doc_exposed != Some(child.tab.nav_generation)
                        && child.loaded != Some(child.tab.nav_generation))
                        || !same_document_url(&child.tab.url, &url)
                    {
                        continue;
                    }
                    if let Some(rt) = child.tab.js.as_mut() {
                        rt.apply_same_document_fragment(url, replace);
                        child.tab.apply_history_changes();
                    } else {
                        child.tab.fragment_entry(url, !replace);
                    }
                    let updated_url = child.tab.url.clone();
                    if let Some(js) = self.js.as_mut() {
                        bridge::sync_mirror_url(js, id, &updated_url);
                    }
                    self.needs_repaint = true;
                }
                bridge::ChildLocationOp::Reload => {
                    let mut ran_inline = false;
                    match &child.spec.source {
                        Source::Blank(_) => {
                            let blank_url =
                                Url::parse("about:blank").expect("about:blank is valid");
                            let parent_csp = self.csp.clone();
                            let parent_realm = child.parent_realm;
                            child.tab.with_parent_in_realm(
                                parent_realm,
                                &mut self.js,
                                |frame| {
                                    frame.install_html_document(
                                        blank_url,
                                        String::new(),
                                        None,
                                        parent_csp,
                                        storage,
                                    )
                                },
                            );
                        }
                        Source::Inline(html) => {
                            let html = html.clone();
                            let parent_url = self.url.clone();
                            let parent_csp = self.csp.clone();
                            let parent_realm = child.parent_realm;
                            child.tab.with_parent_in_realm(
                                parent_realm,
                                &mut self.js,
                                |frame| {
                                    frame.install_srcdoc_document(
                                        parent_url,
                                        html,
                                        None,
                                        parent_csp,
                                        storage,
                                    )
                                },
                            );
                            ran_inline = true;
                        }
                        Source::Written(_, html) => {
                            let html = html.clone();
                            let parent_url = self.url.clone();
                            let parent_csp = self.csp.clone();
                            let parent_realm = child.parent_realm;
                            child.tab.with_parent_in_realm(
                                parent_realm,
                                &mut self.js,
                                |frame| {
                                    frame.install_html_document(
                                        parent_url,
                                        html,
                                        None,
                                        parent_csp,
                                        storage,
                                    )
                                },
                            );
                            ran_inline = true;
                        }
                        Source::Remote(_, _) | Source::RemoteForm(_, _) => {
                            let mut req =
                                HttpRequest::subresource_get(child.tab.url.clone(), &self.url);
                            req.referrer_policy = child.spec.referrer;
                            req.cache_mode = ferrum_net::CacheMode::NoCache;
                            child.tab.send_request(req, false, storage);
                        }
                        Source::Blocked | Source::VisualMirror(..) => {}
                    }
                    if ran_inline {
                        self.drain_parent_microtasks_linked();
                    }
                }
            }
        }
        let Some(js) = self.js.as_mut() else {
            return;
        };
        // Drain only the current batch. Messages sent from listeners are tasks
        // for a later turn and must not recursively invoke the receiver.
        let mut inbox: Vec<(u16, Endpoint, Message)> = Vec::new();
        let mut sibling_msgs: Vec<(Endpoint, NodeId, Message)> = Vec::new();
        let mut path_msgs: Vec<(bridge::FramePath, bridge::FramePath, Message)> = Vec::new();
        let mut child_navs: Vec<(NodeId, Url, bool, Option<ferrum_net::ReferrerPolicy>)> =
            Vec::new();
        let mut path_navs: Vec<(
            bridge::FramePath,
            Url,
            bool,
            Option<ferrum_net::ReferrerPolicy>,
        )> = Vec::new();
        let mut focus_ops: Vec<(NodeId, bool)> = Vec::new();
        let mut path_focus_ops: Vec<(bridge::FramePath, bool)> = Vec::new();
        for nav in std::mem::take(&mut js.frames.nav_outbox) {
            match nav.to {
                Endpoint::Child(id) => {
                    child_navs.push((id, nav.url, nav.replace, nav.referrer_policy));
                }
                Endpoint::TopChild(target_id) if self.frames.context.is_none() => {
                    child_navs.push((target_id, nav.url, nav.replace, nav.referrer_policy));
                }
                Endpoint::RemotePath(path) if self.frames.context.is_none() => {
                    path_navs.push((path, nav.url, nav.replace, nav.referrer_policy));
                }
                Endpoint::Parent
                | Endpoint::Top
                | Endpoint::Sibling(_)
                | Endpoint::TopChild(_)
                | Endpoint::RemotePath(_) => {
                    if self.frames.context.is_some() {
                        js.frames.nav_outbox.push_back(nav);
                    }
                }
                Endpoint::Local => {}
            }
        }
        for req in std::mem::take(&mut js.frames.focus_outbox) {
            match req.to {
                Endpoint::Child(id) => focus_ops.push((id, req.focus)),
                Endpoint::TopChild(target_id) if self.frames.context.is_none() => {
                    focus_ops.push((target_id, req.focus));
                }
                Endpoint::RemotePath(path) if self.frames.context.is_none() => {
                    path_focus_ops.push((path, req.focus));
                }
                Endpoint::Parent
                | Endpoint::Top
                | Endpoint::Sibling(_)
                | Endpoint::TopChild(_)
                | Endpoint::RemotePath(_) => {
                    if self.frames.context.is_some() {
                        js.frames.focus_outbox.push_back(req);
                    }
                }
                Endpoint::Local => {
                    if self.frames.context.is_some() {
                        js.frames.focus_outbox.push_back(req);
                    } else {
                        if let Some(prev) = self.frames.focus {
                            focus_ops.push((prev, false));
                        }
                        if !req.focus && js.focused_node.is_some() {
                            input::move_focus(js, None, &mut self.edited_field);
                            self.interaction.focused = js.focused_node_in_main_realm();
                        }
                    }
                }
            }
        }
        for message in std::mem::take(&mut js.frames.outbox) {
            match message.to {
                Endpoint::Local => inbox.push((0, Endpoint::Local, message)),
                Endpoint::RemotePath(path) if self.frames.context.is_none() => {
                    path_msgs.push((path, bridge::FramePath::default(), message));
                }
                Endpoint::Parent
                | Endpoint::Top
                | Endpoint::Sibling(_)
                | Endpoint::TopChild(_)
                | Endpoint::RemotePath(_) => {
                    if self.frames.context.is_some() {
                        self.js.as_mut().unwrap().frames.outbox.push_back(message);
                    }
                }
                Endpoint::Child(id) => {
                    if let Some(child) = self.frames.children.get_mut(&id) {
                        let parent_realm = child.parent_realm;
                        let source_ep = if message.from_realm != 0 && message.from_realm != parent_realm
                        {
                            self.js
                                .as_ref()
                                .and_then(|js| bridge::frame_for_realm(js, message.from_realm))
                                .map(|(sender_frame, sender_parent)| {
                                    if sender_parent == parent_realm {
                                        Endpoint::Sibling(sender_frame)
                                    } else if sender_parent == 0 {
                                        Endpoint::TopChild(sender_frame)
                                    } else {
                                        Endpoint::Parent
                                    }
                                })
                                .unwrap_or(Endpoint::Parent)
                        } else {
                            Endpoint::Parent
                        };
                        child.tab.with_parent_in_realm(parent_realm, &mut self.js, |tab| {
                            if let Some(rt) = &mut tab.js {
                                bridge::deliver(rt, source_ep, message);
                            }
                        });
                    }
                    self.drain_parent_microtasks_linked();
                }
            }
        }
        let mut waiting = 0;
        let mut loaded: Vec<(NodeId, u16)> = Vec::new();
        let mut dirty_mirrors: Vec<NodeId> = Vec::new();
        let mut loading_mirror_realms: HashSet<u16> = HashSet::new();
        let mut loading_css_mirror_realms: HashSet<u16> = HashSet::new();
        let mut installed_mirror_gens: HashMap<u16, u64> = HashMap::new();
        let mut mirror_link_events: Vec<(u16, NodeId, &'static str)> = Vec::new();
        let mut mirror_anim_notices: Vec<(u16, NodeId, ferrum_js::CssAnimationNotice)> = Vec::new();
        let mut child_open_reqs: Vec<(bool, String, bool, bool, ferrum_js::OpenTabRequest, bool)> =
            Vec::new();
        let self_eff_origin = self.effective_origin();
        let child_ids: Vec<NodeId> = self.frames.children.keys().copied().collect();
        for id in child_ids {
            let sibling_pending = self.js.as_ref().is_some_and(|p| {
                self.frames.has_other_same_origin_subtree_microtasks(p, id)
            });
            let Some(child) = self.frames.children.get_mut(&id) else {
                continue;
            };
            let visual_mirror = child.is_visual_mirror();
            let parent_realm = child.parent_realm;
            let mirror_host = child.mirror_host;
            let focused = self.page_focused && self.frames.focus == Some(id);
            if visual_mirror {
                child.tab.set_page_activity(self.page_visible, focused);
                tick_visual_mirror_recursive(child, storage);
                collect_mirror_css_animation_notices_recursive(child, &mut mirror_anim_notices);
                let js = self.js.as_mut().unwrap();
                sync_mirror_images_recursive(js, child);
                if sync_mirror_stylesheets_recursive(js, child, &mut mirror_link_events) {
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
                if sync_mirror_media_recursive(js, child) {
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
                if apply_mirror_pending_scrolls(js, child) {
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
                collect_loading_mirror_realms_recursive(
                    child,
                    &mut loading_mirror_realms,
                    &mut loading_css_mirror_realms,
                    &mut installed_mirror_gens,
                );
                if !child.tab.frames.denied
                    && child.tab.js.is_some()
                    && (visual_mirror_needs_repaint(child)
                        || !self.frames.surfaces.contains_key(&id))
                    && self.layout.as_ref().is_none_or(|layout| {
                        layout
                            .node_bounds
                            .get(&id)
                            .and_then(|r| surface_size(r, self.zoom))
                            .is_some()
                    })
                {
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
                continue;
            }
            {
                let same_origin_for_gate = self.js.as_ref().is_some_and(|p| {
                    Host::is_committed_same_origin_child(self.frames.context.as_ref(), p, id, child)
                });
                let peer_pending = same_origin_for_gate
                    && (self.frames.ancestor_microtasks_pending
                        || sibling_pending
                        || self
                            .js
                            .as_ref()
                            .is_some_and(JsRuntime::has_pending_microtasks));
                let tab = &mut child.tab;
                // Clear stale document exposure from an earlier navigation before ticking the child.
                if (child
                    .doc_exposed
                    .is_some_and(|g| g != tab.nav_generation)
                    || child.loaded.is_some_and(|g| g != tab.nav_generation))
                    && tab.synced_parent_doc_gen != Some(tab.nav_generation)
                {
                    child.doc_exposed = None;
                    child.loaded = None;
                    if let Some(js) = self.js.as_mut() {
                        bridge::set_document(js, id, None);
                    }
                }
                tab.frames.ancestor_microtasks_pending = peer_pending;
                let child_action = tab.with_parent_in_realm(parent_realm, &mut self.js, |child| {
                    child.set_page_activity(self.page_visible, focused);
                    child.tick(storage)
                });
                tab.frames.ancestor_microtasks_pending = false;
                let issuing_gen = self.nav_generation;
                let child_opaque = tab.frames.context.as_ref().is_some_and(|c| c.opaque);
                let child_origin = tab.effective_origin();
                let allows_top_uncond = child.spec.allows("allow-top-navigation");
                let allows_top_activated = child
                    .spec
                    .allows("allow-top-navigation-by-user-activation");
                if let TabAction::OpenNewTab(req) = child_action {
                    child_open_reqs.push((
                        child_opaque,
                        child_origin.clone(),
                        allows_top_uncond,
                        allows_top_activated,
                        req,
                        false,
                    ));
                }
                for (_, req, focus) in tab.opened_by_page() {
                    child_open_reqs.push((
                        child_opaque,
                        child_origin.clone(),
                        allows_top_uncond,
                        allows_top_activated,
                        req,
                        focus,
                    ));
                }
                for (_, seq, op) in tab.take_popup_ops() {
                    let _ = ferrum_js::enqueue_tagged_popup_op(
                        &mut self.pending_popup_ops,
                        issuing_gen,
                        seq,
                        op,
                        64,
                    );
                }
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
                        layout
                            .node_bounds
                            .get(&id)
                            .and_then(|r| surface_size(r, self.zoom))
                            .is_some()
                    }) {
                        self.video_only_nodes.clear();
                        self.needs_repaint = true;
                    }
                }
                if let Some(rt) = &mut tab.js {
                    let batch = std::mem::take(&mut rt.frames.outbox);
                    for mut m in batch {
                        match m.to {
                            Endpoint::Parent => inbox.push((parent_realm, Endpoint::Child(id), m)),
                            Endpoint::Top => {
                                m.source_path.push_front(id);
                                if self.frames.context.is_none() {
                                    let src = if m.source_path.len <= 1 {
                                        Endpoint::Child(id)
                                    } else {
                                        Endpoint::RemotePath(m.source_path)
                                    };
                                    inbox.push((0, src, m));
                                } else {
                                    js.frames.outbox.push_back(m);
                                }
                            }
                            Endpoint::Sibling(target_id) => {
                                sibling_msgs.push((Endpoint::Sibling(id), target_id, m));
                            }
                            Endpoint::TopChild(target_id) => {
                                m.source_path.push_front(id);
                                if self.frames.context.is_none() {
                                    let src = if m.source_path.len <= 1 {
                                        Endpoint::Sibling(id)
                                    } else {
                                        Endpoint::RemotePath(m.source_path)
                                    };
                                    sibling_msgs.push((src, target_id, m));
                                } else {
                                    js.frames.outbox.push_back(m);
                                }
                            }
                            Endpoint::RemotePath(target_path) => {
                                m.source_path.push_front(id);
                                if self.frames.context.is_none() {
                                    let src_path = m.source_path;
                                    path_msgs.push((target_path, src_path, m));
                                } else {
                                    js.frames.outbox.push_back(m);
                                }
                            }
                            _ => rt.frames.outbox.push_back(m),
                        }
                    }
                    let nav_batch = std::mem::take(&mut rt.frames.nav_outbox);
                    let allows_top_uncond = child.spec.allows("allow-top-navigation");
                    let allows_top_activated = child
                        .spec
                        .allows("allow-top-navigation-by-user-activation");
                    for nav in nav_batch {
                        let allows_top_nav =
                            allows_top_uncond || (allows_top_activated && nav.user_activation);
                        match nav.to {
                            Endpoint::Parent => {
                                if parent_realm != 0 {
                                    if let Some((parent_frame, _)) =
                                        bridge::frame_for_realm(js, parent_realm)
                                    {
                                        child_navs.push((
                                            parent_frame,
                                            nav.url,
                                            nav.replace,
                                            nav.referrer_policy,
                                        ));
                                    }
                                } else if self.frames.context.is_some() || allows_top_nav {
                                    if self.frames.context.is_none() && !allows_top_uncond {
                                        rt.consume_user_activation();
                                    }
                                    let is_blank = nav.url.scheme == "about"
                                        && nav.url.opaque.as_deref() == Some("blank");
                                    js.pending_navigation = Some(nav.url.to_string());
                                    js.pending_navigation_referrer_policy = nav.referrer_policy;
                                    js.pending_navigation_creator_base = nav.creator_base_url;
                                    js.pending_navigation_creator_origin = nav.creator_origin;
                                    js.pending_navigation_explicit_blank = is_blank;
                                    js.replace_navigation = nav.replace;
                                }
                            }
                            Endpoint::Top => {
                                if allows_top_nav {
                                    if self.frames.context.is_none() {
                                        if !allows_top_uncond {
                                            rt.consume_user_activation();
                                        }
                                        let is_blank = nav.url.scheme == "about"
                                            && nav.url.opaque.as_deref() == Some("blank");
                                        js.pending_navigation = Some(nav.url.to_string());
                                        js.pending_navigation_referrer_policy = nav.referrer_policy;
                                        js.pending_navigation_creator_base = nav.creator_base_url;
                                        js.pending_navigation_creator_origin = nav.creator_origin;
                                        js.pending_navigation_explicit_blank = is_blank;
                                        js.replace_navigation = nav.replace;
                                    } else {
                                        js.frames.nav_outbox.push_back(nav);
                                    }
                                }
                            }
                            Endpoint::Sibling(target_id) => {
                                child_navs.push((
                                    target_id,
                                    nav.url,
                                    nav.replace,
                                    nav.referrer_policy,
                                ));
                            }
                            Endpoint::TopChild(target_id) if self.frames.context.is_none() => {
                                child_navs.push((
                                    target_id,
                                    nav.url,
                                    nav.replace,
                                    nav.referrer_policy,
                                ));
                            }
                            Endpoint::TopChild(_) => js.frames.nav_outbox.push_back(nav),
                            Endpoint::RemotePath(path) if self.frames.context.is_none() => {
                                path_navs.push((path, nav.url, nav.replace, nav.referrer_policy));
                            }
                            Endpoint::RemotePath(_) => js.frames.nav_outbox.push_back(nav),
                            _ => rt.frames.nav_outbox.push_back(nav),
                        }
                    }
                    let focus_batch = std::mem::take(&mut rt.frames.focus_outbox);
                    for req in focus_batch {
                        match req.to {
                            Endpoint::Local => {
                                focus_ops.push((id, req.focus));
                            }
                            Endpoint::Parent => {
                                if let Some(prev) = self.frames.focus {
                                    focus_ops.push((prev, false));
                                }
                                if self.frames.focus != Some(id) {
                                    focus_ops.push((id, false));
                                }
                                if !req.focus && js.focused_node.is_some() {
                                    input::move_focus(js, None, &mut self.edited_field);
                                    self.interaction.focused = js.focused_node_in_main_realm();
                                }
                                if self.frames.context.is_some()
                                    && js.frames.focus_outbox.len() < 64
                                {
                                    js.frames.focus_outbox.push_back(bridge::RemoteFocus {
                                        to: Endpoint::Local,
                                        focus: req.focus,
                                    });
                                }
                            }
                            Endpoint::Top => {
                                if self.frames.context.is_none() {
                                    if let Some(prev) = self.frames.focus {
                                        focus_ops.push((prev, false));
                                    }
                                    if !req.focus && js.focused_node.is_some() {
                                        input::move_focus(js, None, &mut self.edited_field);
                                        self.interaction.focused = js.focused_node_in_main_realm();
                                    }
                                } else {
                                    if req.focus
                                        && let Some(prev) = self.frames.focus
                                    {
                                        focus_ops.push((prev, false));
                                    }
                                    js.frames.focus_outbox.push_back(req);
                                }
                            }
                            Endpoint::Sibling(target_id) => {
                                focus_ops.push((target_id, req.focus));
                            }
                            Endpoint::TopChild(target_id) if self.frames.context.is_none() => {
                                focus_ops.push((target_id, req.focus));
                            }
                            Endpoint::TopChild(_) => js.frames.focus_outbox.push_back(req),
                            Endpoint::RemotePath(path) if self.frames.context.is_none() => {
                                path_focus_ops.push((path, req.focus));
                            }
                            Endpoint::RemotePath(_) => js.frames.focus_outbox.push_back(req),
                            _ => rt.frames.focus_outbox.push_back(req),
                        }
                    }
                }
                // Clear stale document exposure if a new navigation started during `tab.tick()`,
                // without wiping a replacement document already synchronized by `install_document()`.
                if child
                    .doc_exposed
                    .is_some_and(|g| g != tab.nav_generation)
                    || child.loaded.is_some_and(|g| g != tab.nav_generation)
                {
                    child.loaded = None;
                    if tab.synced_parent_doc_gen == Some(tab.nav_generation) {
                        child.doc_exposed = Some(tab.nav_generation);
                    } else {
                        child.doc_exposed = None;
                        bridge::set_document(js, id, None);
                    }
                }
                // Expose same-origin `iframe.contentDocument` immediately on document commit
                // (`install_document`) instead of waiting for `window.onload`!
                if tab.frames.denied {
                    if child.doc_exposed != Some(tab.nav_generation) {
                        bridge::set_document(js, id, None);
                        child.doc_exposed = Some(tab.nav_generation);
                    }
                } else if tab.doc_committed_gen == Some(tab.nav_generation) && tab.js.is_some() {
                    if child.doc_exposed != Some(tab.nav_generation) {
                        if tab.synced_parent_doc_gen != Some(tab.nav_generation) {
                            let same_origin = !tab.frames.context.as_ref().unwrap().opaque
                                && self_eff_origin != "null"
                                && tab.effective_origin() == self_eff_origin;
                            let child_url = tab.js.as_ref().map_or(&tab.url, |rt| &rt.base_url);
                            let child_base = tab
                                .js
                                .as_ref()
                                .map_or(&tab.resolve_base_url, |rt| &rt.document_base_url);
                            bridge::set_document_with_base(
                                js,
                                id,
                                if same_origin {
                                    tab.doc().map(|doc| (doc, child_url, child_base))
                                } else {
                                    None
                                },
                            );
                            tab.synced_parent_doc_gen = Some(tab.nav_generation);
                        } else if let Some(rt) = &tab.js {
                            bridge::refresh_child(js, id, rt);
                        }
                        child.doc_exposed = Some(tab.nav_generation);
                    } else if let Some(rt) = &tab.js {
                        bridge::refresh_child(js, id, rt);
                    }
                }
                if child.loaded != Some(tab.nav_generation) {
                    let ready = tab.frames.denied
                        || (!tab.is_loading() && (tab.window_load_fired || !tab.js_enabled));
                    if !ready {
                        waiting += 1;
                    } else {
                        child.loaded = Some(tab.nav_generation);
                        if child.doc_exposed != Some(tab.nav_generation) {
                            let same_origin = !tab.frames.denied
                                && !tab.frames.context.as_ref().unwrap().opaque
                                && self_eff_origin != "null"
                                && tab.effective_origin() == self_eff_origin;
                            let child_url = tab.js.as_ref().map_or(&tab.url, |rt| &rt.base_url);
                            let child_base = tab
                                .js
                                .as_ref()
                                .map_or(&tab.resolve_base_url, |rt| &rt.document_base_url);
                            bridge::set_document_with_base(
                                js,
                                id,
                                if same_origin {
                                    tab.doc().map(|doc| (doc, child_url, child_base))
                                } else {
                                    None
                                },
                            );
                            child.doc_exposed = Some(tab.nav_generation);
                        }
                        loaded.push((id, parent_realm));
                        if let Some(host_id) = mirror_host {
                            dirty_mirrors.push(host_id);
                        }
                        self.needs_repaint = true;
                    }
                }
            }
            self.drain_parent_microtasks_linked();
        }
        let issuing_gen = self.nav_generation;
        for (child_opaque, child_origin, allows_top_uncond, allows_top_activated, req, focus) in
            child_open_reqs
        {
            if self.try_resolve_child_named_open(
                child_opaque,
                &child_origin,
                allows_top_uncond,
                allows_top_activated,
                &req,
                req.allow_create,
                storage,
            ) {
                continue;
            }
            if Tab::url_allows_open_target(&self.url, &req.url) && self.pending_open_tabs.len() < 8
            {
                self.pending_open_tabs.push_back((issuing_gen, req, focus));
            }
        }
        // Route sibling-to-sibling and relayed TopChild messages.
        for (source_ep, target_id, msg) in sibling_msgs {
            if let Some(target_child) = self.frames.children.get_mut(&target_id)
                && !target_child.is_visual_mirror()
            {
                let target_parent_realm = target_child.parent_realm;
                target_child.tab.with_parent_in_realm(
                    target_parent_realm,
                    &mut self.js,
                    |tab| {
                        if let Some(rt) = &mut tab.js {
                            bridge::deliver(rt, source_ep, msg);
                        }
                    },
                );
            } else if let Some(target_realm) = self
                .js
                .as_ref()
                .and_then(|js| bridge::active_realm_for_frame(js, target_id))
            {
                let in_heap_src = match source_ep {
                    Endpoint::Sibling(fid) => Endpoint::Child(fid),
                    other => other,
                };
                inbox.push((target_realm, in_heap_src, msg));
            }
        }
        // Deliver path-addressed replies and navigations down nested remote trees.
        for (target_path, source_path, msg) in path_msgs {
            self.deliver_along_path(target_path, source_path, msg);
        }
        for (target_id, url, replace, ref_pol) in child_navs {
            self.navigate_child_frame(target_id, url, replace, ref_pol, storage);
        }
        for (target_path, url, replace, ref_pol) in path_navs {
            self.navigate_along_path(target_path, url, replace, ref_pol, storage);
        }
        for (target_id, focus) in focus_ops {
            self.focus_remote_child(target_id, focus);
        }
        for (target_path, focus) in path_focus_ops {
            self.focus_along_path(target_path, focus);
        }
        for host_id in dirty_mirrors {
            if let Some(host) = self.frames.children.get_mut(&host_id) {
                host.tab.needs_repaint = true;
            }
        }
        let js = self.js.as_mut().unwrap();
        for (realm, live_node, notice) in mirror_anim_notices {
            js.dispatch_css_animation_notice(realm, live_node, notice);
        }
        for (realm, link_nid, event_type) in mirror_link_events {
            js.mark_mirror_style_settled(realm, link_nid);
            let href = js
                .doc
                .get_attribute(link_nid, "href")
                .unwrap_or_default();
            if js.record_fired_mirror_link(realm, link_nid, href)
                && let Some(prev) = js.enter_active_realm(realm)
            {
                let _ = dispatch_dom_event(
                    js,
                    Some(link_nid),
                    DomEventInit {
                        event_type: String::from(event_type),
                        bubbles: false,
                        cancelable: false,
                        ..Default::default()
                    },
                );
                js.leave_realm(prev);
            }
        }
        js.flush_image_events();
        js.reconcile_mirror_resources(
            &loading_mirror_realms,
            &loading_css_mirror_realms,
            &installed_mirror_gens,
        );
        if js.dom_mutated {
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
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
        // Precompute bounding rects for nested remote frames hosted inside visual mirrors
        // recursively across all nested in-heap mirror depths (only on the owning host Tab,
        // never inside a visual mirror's own sub-paint).
        let mut nested_rects: HashMap<NodeId, Rect> = HashMap::new();
        if !self.frames.is_visual_mirror {
            for host in self.frames.children.values() {
                if host.is_visual_mirror() {
                    collect_mirror_remote_rects(
                        &host.tab,
                        &host.mirror_remote_slots,
                        &mut nested_rects,
                    );
                }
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
            if tab.dark_mode != self.dark_mode {
                tab.set_dark_mode(self.dark_mode);
            }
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
        for &id in &mirror_ids {
            let Some(child) = self.frames.children.get_mut(&id) else {
                continue;
            };
            if !self.frames.is_visual_mirror
                && let Some(js) = self.js.as_mut()
            {
                let _ = apply_mirror_pending_scrolls(js, child);
            }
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
            if !self.frames.is_visual_mirror
                && inject_mirror_remote_surfaces(
                    &mut child.tab,
                    &child.mirror_remote_slots,
                    &self.frames.surfaces,
                )
            {
                child.tab.needs_repaint = true;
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
            if tab.dark_mode != self.dark_mode {
                tab.set_dark_mode(self.dark_mode);
            }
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
        // Pass 2 completed: keep JsRuntime frame surfaces synced for View Transition captures.
        if let Some(js) = self.js.as_mut() {
            js.frame_surfaces = self.frames.surfaces.clone();
        }
        // Publish painted mirror layout metrics and settled scroll offsets back
        // to the live child realms so JS geometry & scroll queries match the mirror.
        if !self.frames.is_visual_mirror
            && !mirror_ids.is_empty()
            && let Some(js) = self.js.as_mut()
        {
            let mut notified = false;
            for id in mirror_ids {
                if let Some(child) = self.frames.children.get_mut(&id) {
                    notified |= publish_mirror_layouts_recursive(js, child);
                }
            }
            if notified {
                self.needs_repaint = true;
            }
        }
    }

    pub(crate) fn set_dark_mode(&mut self, dark_mode: bool) {
        let changed = self.dark_mode != dark_mode;
        self.dark_mode = dark_mode;
        if changed {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            // A theme flip rewrites `<picture><source media>` / `<link media>`
            // selection without a layout-generation bump.
            self.reset_scan_caches();
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
            if let Some(js) = &mut self.js {
                let z = self.zoom.max(0.1);
                js.resize_viewport((self.viewport_w / z, self.viewport_h / z), dark_mode);
            }
        }
        self.propagate_dark_mode(dark_mode);
    }

    pub(super) fn propagate_dark_mode(&mut self, dark_mode: bool) {
        for child in self.frames.children.values_mut() {
            if child.tab.dark_mode != dark_mode {
                child.tab.set_dark_mode(dark_mode);
            }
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
        if reduced {
            self.smooth_scroll.cancel();
        }
        let js_changed = self
            .js
            .as_mut()
            .is_some_and(|js| js.set_reduced_motion(reduced));
        if changed || js_changed {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            // Media-query driven `<link media>` / `<source media>` discovery
            // must re-run when the motion preference flips.
            self.reset_scan_caches();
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

    /// Syncs wheel-driven scroll positions from a visual mirror subtree back into
    /// the live child realm(s) in `self.js`.
    pub(super) fn sync_mirror_scroll_to_js(&mut self, id: NodeId) {
        if !self.frames.is_visual_mirror
            && let Some(js) = self.js.as_mut()
            && let Some(child) = self.frames.children.get_mut(&id)
            && child.is_visual_mirror()
        {
            sync_mirror_scroll_recursive(js, child);
        }
    }

    /// Routes wheel input landing on an in-heap child visual mirror: dispatches
    /// the cancelable DOM `wheel` event in the owning live child realm (or
    /// forwards to a nested host-backed remote iframe), honors `preventDefault()`
    /// to suppress both scrolling and scroll chaining, and otherwise scrolls the
    /// mirror and syncs resulting offsets back to the live realm.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mirror_wheel(
        &mut self,
        id: NodeId,
        vp: Rect,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        mods: Modifiers,
        dispatch_wheel: bool,
    ) -> ScrollOutcome {
        if !self.frames.is_visual_mirror {
            let resolved = self
                .frames
                .children
                .get_mut(&id)
                .and_then(|c| resolve_mirror_hit(c, vp, x, y, false));
            match resolved {
                Some(MirrorHit::Remote {
                    frame_id,
                    vp: r_vp,
                    x: rx,
                    y: ry,
                }) => {
                    if self.frames.has_child(frame_id) {
                        let (outcome, child_repaint) = self.in_frame(frame_id, |child| {
                            let outcome =
                                child.scroll_at_inner(r_vp, rx, ry, dx, dy, mods, dispatch_wheel);
                            (outcome, child.needs_repaint)
                        });
                        match outcome {
                            ScrollOutcome::Prevented => {
                                if child_repaint {
                                    self.needs_repaint = true;
                                }
                                return ScrollOutcome::Prevented;
                            }
                            ScrollOutcome::Moved => {
                                self.needs_repaint = true;
                                return ScrollOutcome::Moved;
                            }
                            ScrollOutcome::Unhandled => {}
                        }
                    }
                }
                Some(MirrorHit::Live {
                    realm,
                    live_node,
                    client_x,
                    client_y,
                    offset_x,
                    offset_y,
                    zoom,
                    ..
                }) => {
                    if dispatch_wheel
                        && self
                            .js
                            .as_mut()
                            .is_some_and(JsRuntime::has_wheel_listener)
                    {
                        let mut cancelled = false;
                        if let Some(js) = self.js.as_mut()
                            && let Some(prev) = js.enter_active_realm(realm)
                        {
                            let target = if js.doc.as_element(live_node).is_some() {
                                Some(live_node)
                            } else {
                                let doc_root = js
                                    .doc
                                    .nodes
                                    .get(live_node.0)
                                    .map_or(live_node, |n| n.owner_doc);
                                js.doc
                                    .child_ids(doc_root)
                                    .find(|&c| js.doc.as_element(c).is_some())
                                    .and_then(|html| {
                                        js.doc
                                            .child_ids(html)
                                            .find(|&c| {
                                                js.doc
                                                    .as_element(c)
                                                    .is_some_and(|e| e.tag_name == "body")
                                            })
                                            .or(Some(html))
                                    })
                                    .or(Some(live_node))
                            };
                            let z = zoom.max(0.1);
                            cancelled = dispatch_dom_event(
                                js,
                                target,
                                DomEventInit {
                                    event_type: String::from("wheel"),
                                    client_x,
                                    client_y,
                                    offset_x,
                                    offset_y,
                                    buttons: self.mouse_buttons_mask,
                                    ctrl_key: mods.ctrl,
                                    shift_key: mods.shift,
                                    alt_key: mods.alt,
                                    delta_x: dx / z,
                                    delta_y: dy / z,
                                    delta_z: 0.0,
                                    delta_mode: 0,
                                    bubbles: true,
                                    cancelable: true,
                                    ..Default::default()
                                },
                            );
                            if js.dom_mutated {
                                js.doc.mark_dirty();
                                self.needs_repaint = true;
                            }
                            js.leave_realm(prev);
                        }
                        if let (Some(js), Some(child)) =
                            (self.js.as_mut(), self.frames.children.get_mut(&id))
                            && apply_mirror_pending_scrolls(js, child)
                        {
                            self.needs_repaint = true;
                        }
                        if cancelled {
                            self.needs_repaint = true;
                            return ScrollOutcome::Prevented;
                        }
                    }
                }
                None => {}
            }
        }
        let (outcome, child_repaint) = self.in_frame(id, |child| {
            let outcome = child.scroll_at_inner(vp, x, y, dx, dy, mods, false);
            (outcome, child.needs_repaint)
        });
        match outcome {
            ScrollOutcome::Prevented => {
                if child_repaint {
                    self.needs_repaint = true;
                }
                ScrollOutcome::Prevented
            }
            ScrollOutcome::Moved => {
                self.sync_mirror_scroll_to_js(id);
                self.needs_repaint = true;
                ScrollOutcome::Moved
            }
            ScrollOutcome::Unhandled => ScrollOutcome::Unhandled,
        }
    }

    /// Blurs any focused element inside an in-heap child realm when focus leaves
    /// its visual mirror.
    pub(super) fn mirror_blur(&mut self) {
        let Some(realm) = self.frames.mirror_focus_realm.take() else {
            return;
        };
        if let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let prev_focused = js.focused_node;
            input::move_focus(js, None, &mut self.edited_field);
            if let Some(pid) = prev_focused {
                js.doc.mark_tree_mutated(pid);
            }
            js.doc.mark_dirty();
            js.leave_realm(prev);
        }
        let _ = self.sync_focus_from_js();
        self.needs_repaint = true;
    }

    fn mirror_client_coords(&self, realm: u16, vp_rect: Rect, sx: f32, sy: f32) -> (f32, f32) {
        let scale = self.zoom.max(0.1);
        let vx = (sx - vp_rect.x) / scale;
        let vy = (sy - vp_rect.y) / scale;
        let Some(js) = &self.js else {
            return (vx, vy);
        };
        let mut chain = Vec::new();
        let mut cur = realm;
        for _ in 0..=16 {
            if cur == 0 {
                break;
            }
            let Some(frame) = js.realm_frame_node(cur) else {
                break;
            };
            chain.push((cur, frame));
            match js.realm_parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        chain.reverse();
        let Some(&(_, top_frame)) = chain.first() else {
            return (vx, vy);
        };
        let offsets = ScrollAxes {
            x: &self.elem_scroll_x,
            y: &self.elem_scroll_y,
        };
        let Some((mut cx, mut cy)) = self.layout.as_ref().and_then(|l| {
            l.viewport_point_to_node_offset(
                top_frame,
                vx,
                vy,
                self.scroll_x / scale,
                self.scroll_y / scale,
                Some(&offsets),
            )
        }) else {
            return (vx, vy);
        };
        let mut cur_child = self.frames.children.get(&top_frame);
        for &(_, nested_live_frame) in chain.iter().skip(1) {
            let Some(child) = cur_child else {
                break;
            };
            let Some((&dst_f, _)) = child
                .mirror_to_live
                .iter()
                .find(|(_, l)| **l == nested_live_frame)
            else {
                break;
            };
            let c_zoom = child.tab.zoom.max(0.1);
            let c_offsets = ScrollAxes {
                x: &child.tab.elem_scroll_x,
                y: &child.tab.elem_scroll_y,
            };
            if let Some((nx, ny)) = child.tab.layout.as_ref().and_then(|l| {
                l.viewport_point_to_node_offset(
                    dst_f,
                    cx,
                    cy,
                    child.tab.scroll_x / c_zoom,
                    child.tab.scroll_y / c_zoom,
                    Some(&c_offsets),
                )
            }) {
                cx = nx;
                cy = ny;
            }
            cur_child = child.tab.frames.children.get(&dst_f);
        }
        (cx, cy)
    }

    pub(super) fn set_mirror_active_node(&mut self, next: Option<(u16, NodeId)>) {
        if self.frames.mirror_pointer.active == next {
            return;
        }
        self.frames.mirror_pointer.active = next;
        for child in self.frames.children.values_mut() {
            if child.is_visual_mirror() && sync_mirror_active_recursive(next, child) {
                self.needs_repaint = true;
            }
        }
    }

    pub(super) fn mirror_captured_pointer_down(
        &mut self,
        realm: u16,
        button: MouseButton,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) -> bool {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        let btn_num = match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        let next_buttons = self.mouse_buttons_mask | bit;
        let suppress_mouse = self.frames.mirror_pointer.suppress_mouse;
        let inside = vp_rect.contains(sx, sy);
        let (client_x, client_y) = self.mirror_client_coords(realm, vp_rect, sx, sy);
        let mut handled = false;
        if let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let base_init = DomEventInit {
                button: btn_num,
                buttons: next_buttons,
                client_x,
                client_y,
                offset_x: client_x,
                offset_y: client_y,
                bubbles: true,
                cancelable: true,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            if let Some(cap_node) = js.process_pending_pointer_capture(1, &base_init) {
                handled = true;
                self.mouse_buttons_mask = next_buttons;
                js.set_pointer_active(1, inside || next_buttons != 0, next_buttons != 0);
                let target_realm = js.pointer_capture_realm(1).map_or(realm, |(r, _)| r);
                if let Some(prev_cap) = js.enter_active_realm(target_realm) {
                    let (ox, oy) = js
                        .client_box(cap_node)
                        .map_or((client_x, client_y), |(l, t, _, _)| (client_x - l, client_y - t));
                    dispatch_dom_event(
                        js,
                        Some(cap_node),
                        DomEventInit {
                            event_type: String::from("pointermove"),
                            offset_x: ox,
                            offset_y: oy,
                            ..base_init.clone()
                        },
                    );
                    if !suppress_mouse {
                        dispatch_dom_event(
                            js,
                            Some(cap_node),
                            DomEventInit {
                                event_type: String::from("mousedown"),
                                offset_x: ox,
                                offset_y: oy,
                                ..base_init
                            },
                        );
                    }
                    js.leave_realm(prev_cap);
                }
            }
            js.leave_realm(prev);
        }
        if handled {
            self.needs_repaint = true;
        }
        handled
    }

    pub(super) fn mirror_captured_pointer_move(
        &mut self,
        realm: u16,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) -> bool {
        let (client_x, client_y) = self.mirror_client_coords(realm, vp_rect, sx, sy);
        let buttons = self.mouse_buttons_mask;
        let inside = vp_rect.contains(sx, sy);
        let suppress_mouse = self.frames.mirror_pointer.suppress_mouse;
        let mut dispatched = false;
        if let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            js.set_pointer_active(1, inside || buttons != 0, buttons != 0);
            let base_init = DomEventInit {
                buttons,
                client_x,
                client_y,
                offset_x: client_x,
                offset_y: client_y,
                bubbles: true,
                cancelable: true,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            if let Some(cap_node) = js.process_pending_pointer_capture(1, &base_init) {
                dispatched = true;
                let target_realm = js.pointer_capture_realm(1).map_or(realm, |(r, _)| r);
                if let Some(prev_cap) = js.enter_active_realm(target_realm) {
                    let (ox, oy) = js
                        .client_box(cap_node)
                        .map_or((client_x, client_y), |(l, t, _, _)| (client_x - l, client_y - t));
                    for (kind, btn) in [("pointermove", -1), ("mousemove", 0)] {
                        if btn == 0 && suppress_mouse {
                            continue;
                        }
                        dispatch_dom_event(
                            js,
                            Some(cap_node),
                            DomEventInit {
                                event_type: kind.into(),
                                button: btn,
                                offset_x: ox,
                                offset_y: oy,
                                ..base_init.clone()
                            },
                        );
                    }
                    js.leave_realm(prev_cap);
                }
            }
            js.leave_realm(prev);
        }
        self.needs_repaint = true;
        dispatched
    }

    pub(super) fn mirror_captured_pointer_up(
        &mut self,
        realm: u16,
        button: MouseButton,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) -> bool {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        let btn_num = match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        };
        let next_buttons = self.mouse_buttons_mask & !bit;
        let release = next_buttons == 0;
        let suppress_mouse = self.frames.mirror_pointer.suppress_mouse;
        let inside = vp_rect.contains(sx, sy);
        let (client_x, client_y) = self.mirror_client_coords(realm, vp_rect, sx, sy);
        let mut handled = false;
        if let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let base_init = DomEventInit {
                button: btn_num,
                buttons: next_buttons,
                client_x,
                client_y,
                offset_x: client_x,
                offset_y: client_y,
                bubbles: true,
                cancelable: true,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            if let Some(cap_node) = js.process_pending_pointer_capture(1, &base_init) {
                handled = true;
                self.mouse_buttons_mask = next_buttons;
                if release {
                    self.frames.mirror_pointer.suppress_mouse = false;
                    self.frames.mirror_press = None;
                }
                let target_realm = js.pointer_capture_realm(1).map_or(realm, |(r, _)| r);
                let (ox, oy) = js
                    .client_box(cap_node)
                    .map_or((client_x, client_y), |(l, t, _, _)| (client_x - l, client_y - t));
                if release {
                    js.set_pointer_active(1, true, false);
                }
                if let Some(prev_cap) = js.enter_active_realm(target_realm) {
                    dispatch_dom_event(
                        js,
                        Some(cap_node),
                        DomEventInit {
                            event_type: if release { "pointerup" } else { "pointermove" }.into(),
                            offset_x: ox,
                            offset_y: oy,
                            ..base_init.clone()
                        },
                    );
                    if !suppress_mouse {
                        dispatch_dom_event(
                            js,
                            Some(cap_node),
                            DomEventInit {
                                event_type: String::from("mouseup"),
                                offset_x: ox,
                                offset_y: oy,
                                ..base_init.clone()
                            },
                        );
                    }
                    js.leave_realm(prev_cap);
                }
                if release {
                    let release_init = DomEventInit {
                        offset_x: ox,
                        offset_y: oy,
                        ..base_init
                    };
                    js.implicit_release_pointer_capture(1, &release_init);
                    js.set_pointer_active(1, inside, false);
                }
            }
            js.doc.mark_dirty();
            js.leave_realm(prev);
        }
        if button == MouseButton::Left {
            self.set_mirror_active_node(None);
        }
        self.needs_repaint = true;
        handled
    }

    fn mirror_leave_pointer_events(&mut self) {
        if let Some(remote_id) = self.frames.mirror_pointer.remote_child.take()
            && self.frames.has_child(remote_id)
        {
            self.in_frame(remote_id, |child| child.leave_pointer());
        }
        let old_realm = self.frames.mirror_pointer.realm.take();
        let old_path = std::mem::take(&mut self.frames.mirror_pointer.path);
        let last_init = self.frames.mirror_pointer.last_init.take();
        self.frames.mirror_pointer.last_client = None;
        if let Some(realm) = old_realm
            && !old_path.is_empty()
            && let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let mut leave_init = last_init.unwrap_or_default();
            leave_init.buttons = self.mouse_buttons_mask;
            leave_init.pointer_id = Some(1);
            pointer::boundaries(js, &old_path, &[], &leave_init, |rt, nid, cx, cy| {
                rt.client_box(nid)
                    .map(|(left, top, _, _)| (cx - left, cy - top))
            });
            if js.dom_mutated {
                js.doc.mark_dirty();
            }
            js.leave_realm(prev);
        }
    }

    /// Dispatches `pointerout`/`pointerleave`/`mouseout`/`mouseleave` against the
    /// live child realm path and clears mirror `:hover` state when the pointer
    /// exits visual mirror frames.
    pub(super) fn mirror_leave_pointer(&mut self) {
        self.mirror_leave_pointer_events();
        self.set_mirror_active_node(None);
        for child in self.frames.children.values_mut() {
            if child.is_visual_mirror() {
                clear_mirror_hover_recursive(child);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mirror_update_live_pointer(
        &mut self,
        realm: u16,
        live_node: NodeId,
        client_x: f32,
        client_y: f32,
        offset_x: f32,
        offset_y: f32,
        mods: Modifiers,
        moving: bool,
    ) {
        if let Some(remote_id) = self.frames.mirror_pointer.remote_child.take()
            && self.frames.has_child(remote_id)
        {
            self.in_frame(remote_id, |child| child.leave_pointer());
        }
        let same_realm = self.frames.mirror_pointer.realm == Some(realm);
        if !same_realm && self.frames.mirror_pointer.realm.is_some() {
            self.mirror_leave_pointer_events();
        }
        let buttons = self.mouse_buttons_mask;
        let mut base_init = DomEventInit {
            buttons,
            client_x,
            client_y,
            offset_x,
            offset_y,
            bubbles: true,
            cancelable: true,
            ctrl_key: mods.ctrl,
            shift_key: mods.shift,
            alt_key: mods.alt,
            pointer_id: Some(1),
            ..Default::default()
        };
        let Some(js) = &mut self.js else { return };
        let Some(prev) = js.enter_active_realm(realm) else {
            return;
        };
        js.set_pointer_active(1, true, buttons != 0);
        let captured = js.process_pending_pointer_capture(1, &base_init);
        let target = captured.or_else(|| resolve_live_pointer_element(&js.doc, live_node));
        if let Some(cap) = captured
            && let Some((left, top, _, _)) = js.client_box(cap)
        {
            base_init.offset_x = client_x - left;
            base_init.offset_y = client_y - top;
        }
        let new_path: Vec<NodeId> = target
            .into_iter()
            .flat_map(|nid| std::iter::once(nid).chain(js.doc.event_path(nid, true)))
            .filter(|&nid| js.doc.as_element(nid).is_some())
            .collect();
        let prev_client = if same_realm {
            self.frames.mirror_pointer.last_client
        } else {
            None
        };
        let old_path = if same_realm {
            std::mem::replace(&mut self.frames.mirror_pointer.path, new_path)
        } else {
            self.frames.mirror_pointer.realm = Some(realm);
            self.frames.mirror_pointer.path = new_path;
            Vec::new()
        };
        self.frames.mirror_pointer.last_init = Some(base_init.clone());
        self.frames.mirror_pointer.last_client = Some((client_x, client_y));
        if old_path != self.frames.mirror_pointer.path {
            pointer::boundaries(
                js,
                &old_path,
                &self.frames.mirror_pointer.path,
                &base_init,
                |rt, nid, cx, cy| {
                    rt.client_box(nid)
                        .map(|(left, top, _, _)| (cx - left, cy - top))
                },
            );
        }
        if moving {
            if let Some((px, py)) = prev_client {
                base_init.movement = (client_x - px, client_y - py);
            }
            let move_target = target.unwrap_or(live_node);
            let suppress_mouse = self.frames.mirror_pointer.suppress_mouse;
            for (kind, button) in [("pointermove", -1), ("mousemove", 0)] {
                if button == 0 && suppress_mouse {
                    continue;
                }
                if js.pointer_event_observed(move_target, kind, true) {
                    dispatch_dom_event(
                        js,
                        Some(move_target),
                        DomEventInit {
                            event_type: kind.into(),
                            button,
                            ..base_init.clone()
                        },
                    );
                }
            }
        }
        if js.dom_mutated {
            js.doc.mark_dirty();
        }
        js.leave_realm(prev);
    }

    pub(super) fn mirror_retest_pointer(
        &mut self,
        id: NodeId,
        vp: Rect,
        x: f32,
        y: f32,
        mods: Modifiers,
    ) {
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, x, y, true));
        let Some(hit) = resolved else {
            self.mirror_leave_pointer();
            return;
        };
        match hit {
            MirrorHit::Remote { frame_id, vp, x, y } => {
                if self.frames.mirror_pointer.realm.is_some() {
                    self.mirror_leave_pointer();
                }
                if let Some(prev_remote) = self.frames.mirror_pointer.remote_child
                    && prev_remote != frame_id
                    && self.frames.has_child(prev_remote)
                {
                    self.in_frame(prev_remote, |child| child.leave_pointer());
                }
                self.frames.mirror_pointer.remote_child = Some(frame_id);
                if self.frames.has_child(frame_id) {
                    self.in_frame(frame_id, |child| {
                        child.pointer.last = Some(pointer::Location { vp, x, y, mods });
                        child.pointer.retest = true;
                    });
                }
            }
            MirrorHit::Live {
                realm,
                live_node,
                client_x,
                client_y,
                offset_x,
                offset_y,
                link_url,
                ..
            } => {
                self.hovered_link = link_url;
                self.mirror_update_live_pointer(
                    realm, live_node, client_x, client_y, offset_x, offset_y, mods, false,
                );
                self.needs_repaint = true;
            }
        }
    }

    pub(super) fn mirror_mouse_move(
        &mut self,
        id: NodeId,
        vp: Rect,
        x: f32,
        y: f32,
        mods: Modifiers,
        fonts: &mut FontSystem,
    ) -> CursorIcon {
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, x, y, true));
        let Some(hit) = resolved else {
            self.mirror_leave_pointer();
            return CursorIcon::Default;
        };
        match hit {
            MirrorHit::Remote { frame_id, vp, x, y } => {
                if self.frames.mirror_pointer.realm.is_some() {
                    self.mirror_leave_pointer();
                }
                if let Some(prev_remote) = self.frames.mirror_pointer.remote_child
                    && prev_remote != frame_id
                    && self.frames.has_child(prev_remote)
                {
                    self.in_frame(prev_remote, |child| child.leave_pointer());
                }
                self.frames.mirror_pointer.remote_child = Some(frame_id);
                if self.frames.has_child(frame_id) {
                    let cursor =
                        self.in_frame(frame_id, |child| child.handle_mouse_move(vp, x, y, mods, fonts));
                    self.hovered_link = self.child(frame_id).hovered_link.clone();
                    self.needs_repaint = true;
                    return cursor;
                }
                CursorIcon::Default
            }
            MirrorHit::Live {
                realm,
                live_node,
                mirror_node,
                client_x,
                client_y,
                offset_x,
                offset_y,
                page_pt,
                cursor,
                link_url,
                layout,
                zoom,
                ..
            } => {
                self.hovered_link = link_url;
                self.mirror_update_live_pointer(
                    realm, live_node, client_x, client_y, offset_x, offset_y, mods, true,
                );
                if self.mouse_buttons_mask & 1 != 0
                    && self.frames.mirror_pointer.active == Some((realm, live_node))
                    && let (Some(l), Some(js)) = (&layout, &mut self.js)
                    && js.focused_node == Some(live_node)
                    && let Some(el) = js
                        .doc
                        .as_element_mut(live_node)
                        .filter(|e| e.is_text_control())
                    && let Some(pos) = ferrum_layout::text_control_offset(
                        l,
                        &mut js.fonts,
                        mirror_node,
                        el,
                        (offset_x, offset_y),
                        zoom,
                        true,
                    )
                {
                    if el.select_temporal_segment_at_display_offset(pos, true) {
                        el.selection = None;
                    } else {
                        let before = el.selection;
                        el.selection = Some((el.selection_ends().0, pos));
                        if el.selection != before {
                            js.queue_select_event(live_node);
                        }
                    }
                    js.doc.mark_tree_mutated(live_node);
                    js.doc.mark_dirty();
                } else if self.mouse_buttons_mask & 1 != 0
                    && self.update_mirror_text_selection(realm, page_pt)
                {
                    self.needs_repaint = true;
                    return CursorIcon::Text;
                }
                self.needs_repaint = true;
                cursor
            }
        }
    }

    pub(super) fn mirror_hits_live_node(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        target_live: NodeId,
    ) -> bool {
        let Some((id, vp, x, y)) = self.frame_at(vp_rect, sx, sy) else {
            return false;
        };
        if !self.frames.is_visual_mirror(id) {
            return false;
        }
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, x, y, false));
        let Some(MirrorHit::Live { live_node, .. }) = resolved else {
            return false;
        };
        if live_node == target_live {
            return true;
        }
        self.js
            .as_ref()
            .is_some_and(|js| resolve_live_focus_target(js, live_node) == Some(target_live))
    }

    pub(super) fn mirror_keyboard_scroll(
        &mut self,
        realm: u16,
        key: Key,
        mods: Modifiers,
    ) -> bool {
        if mods.ctrl || mods.alt {
            return false;
        }
        if !matches!(
            key,
            Key::Down
                | Key::Up
                | Key::Left
                | Key::Right
                | Key::PageDown
                | Key::PageUp
                | Key::Space
                | Key::Home
                | Key::End
        ) {
            return false;
        }
        let mut chain = Vec::new();
        if let Some(js) = self.js.as_ref() {
            let mut cur = realm;
            for _ in 0..=16 {
                if cur == 0 {
                    break;
                }
                let Some(frame) = js.realm_frame_node(cur) else {
                    break;
                };
                chain.push((cur, frame));
                match js.realm_parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
        chain.reverse();
        let Some(&(_, top_frame)) = chain.first() else {
            return false;
        };
        let scrolled = self
            .frames
            .children
            .get_mut(&top_frame)
            .is_some_and(|top_child| scroll_mirror_chain(top_child, &chain[1..], key, mods));
        if scrolled {
            if let Some(top_child) = self.frames.children.get_mut(&top_frame) {
                top_child.tab.needs_repaint = true;
            }
            self.sync_mirror_scroll_to_js(top_frame);
            self.needs_repaint = true;
        }
        self.suppress_char = key == Key::Space;
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn mirror_mouse_down(
        &mut self,
        id: NodeId,
        outer_vp: Rect,
        sx: f32,
        sy: f32,
        vp: Rect,
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Modifiers,
        fonts: &mut FontSystem,
    ) -> bool {
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, x, y, false));
        let Some(hit) = resolved else {
            return false;
        };
        match hit {
            MirrorHit::Remote { frame_id, vp, x, y } => {
                if self.frames.has_child(frame_id) {
                    self.mirror_blur();
                    self.frames.focus = Some(frame_id);
                    // Keep `pressed` pointing at the top-level visual mirror host so
                    // `frame_coords` locates it on `MouseUp` and routes back here.
                    self.frames.pressed = Some(id);
                    self.frames.mirror_press_remote = Some((frame_id, vp, x, y));
                    self.in_frame(frame_id, |child| {
                        child.handle_mouse_down(vp, button, x, y, mods, fonts)
                    });
                    self.needs_repaint = true;
                }
                false
            }
            MirrorHit::Live {
                realm,
                live_node,
                mirror_node,
                client_x,
                client_y,
                offset_x,
                offset_y,
                page_pt,
                is_interactive,
                layout,
                zoom,
                ..
            } => {
                self.leave_child(Some(id));
                if button == MouseButton::Left {
                    self.clear_selection();
                }
                self.mirror_update_live_pointer(
                    realm, live_node, client_x, client_y, offset_x, offset_y, mods, false,
                );
                self.frames.pressed = Some(id);
                let start = self.mouse_buttons_mask == 0;
                if start || button == MouseButton::Left {
                    self.frames.mirror_press = Some((realm, live_node, button));
                }
                let btn_num = match button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                };
                let buttons_bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                };
                self.mouse_buttons_mask |= buttons_bit;
                let buttons = self.mouse_buttons_mask;
                let mut open_select_node = None;
                let mut start_range_node: Option<(u16, NodeId, String)> = None;
                let mut active_target = None;
                let mut start_text_selection = false;
                let live_editable_caret = if button == MouseButton::Left {
                    layout.as_ref().and_then(|layout| {
                        let child = find_mirror_child_mut(&mut self.frames.children, realm)?;
                        let mirror_js = child.tab.js.as_mut()?;
                        let mirror_host =
                            ferrum_js::content_editable::editing_host(mirror_js, mirror_node)?;
                        let (mnode, off) = ferrum_layout::content_editable_offset(
                            layout,
                            &mut mirror_js.fonts,
                            &mirror_js.doc,
                            mirror_host,
                            page_pt,
                            zoom,
                        )?;
                        let live_text = child.mirror_to_live.get(&mnode).copied()?;
                        Some((live_text, off))
                    })
                } else {
                    None
                };
                if let Some(js) = &mut self.js
                    && let Some(prev) = js.enter_active_realm(realm)
                {
                    if button == MouseButton::Left {
                        js.note_user_input();
                    }
                    js.set_pointer_active(1, true, buttons != 0);
                    let base_init = DomEventInit {
                        button: btn_num,
                        buttons,
                        client_x,
                        client_y,
                        offset_x,
                        offset_y,
                        bubbles: true,
                        cancelable: true,
                        ctrl_key: mods.ctrl,
                        shift_key: mods.shift,
                        alt_key: mods.alt,
                        pointer_id: Some(1),
                        ..Default::default()
                    };
                    let captured = js.process_pending_pointer_capture(1, &base_init);
                    let target = captured.unwrap_or(live_node);
                    let (ox, oy) = if let Some(cap) = captured
                        && let Some((l, t, _, _)) = js.client_box(cap)
                    {
                        (client_x - l, client_y - t)
                    } else {
                        (offset_x, offset_y)
                    };
                    if button == MouseButton::Left {
                        active_target = Some((realm, target));
                    }
                    let pointer_cancelled = dispatch_dom_event(
                        js,
                        Some(target),
                        DomEventInit {
                            event_type: if start { "pointerdown" } else { "pointermove" }.into(),
                            offset_x: ox,
                            offset_y: oy,
                            ..base_init.clone()
                        },
                    );
                    if start {
                        self.frames.mirror_pointer.suppress_mouse = pointer_cancelled;
                    }
                    let mouse_cancelled = self.frames.mirror_pointer.suppress_mouse
                        || dispatch_dom_event(
                            js,
                            Some(target),
                            DomEventInit {
                                event_type: String::from("mousedown"),
                                offset_x: ox,
                                offset_y: oy,
                                ..base_init
                            },
                        );
                    let prevented = pointer_cancelled || mouse_cancelled;
                    if button == MouseButton::Left && !prevented {
                        let focus_target = resolve_live_focus_target(js, live_node);
                        let effective_focus = focus_target.or_else(|| js.realm_frame_node(realm));
                        let prev_focused = js.focused_node;
                        let was_focused = prev_focused == focus_target;
                        input::move_focus(js, effective_focus, &mut self.edited_field);
                        if prev_focused != js.focused_node {
                            if let Some(pid) = prev_focused {
                                js.doc.mark_tree_mutated(pid);
                            }
                            if let Some(fid) = js.focused_node {
                                js.doc.mark_tree_mutated(fid);
                            }
                        }
                        if let Some(fid) = focus_target
                            && ferrum_js::content_editable::is_editing_host(js, fid)
                        {
                            ferrum_js::content_editable::reset_composition(js);
                            if let Some((live_text, off)) = live_editable_caret {
                                ferrum_js::content_editable::place_caret(
                                    js,
                                    fid,
                                    Some((live_text, off)),
                                    mods.shift && was_focused,
                                );
                            }
                            js.doc.mark_tree_mutated(fid);
                        }
                        if let Some(fid) = focus_target
                            && let Some(el) = js.doc.as_element(fid)
                        {
                            if el.is_text_control() {
                                let pos = layout
                                    .as_ref()
                                    .and_then(|l| {
                                        ferrum_layout::text_control_offset(
                                            l,
                                            &mut js.fonts,
                                            mirror_node,
                                            el,
                                            (offset_x, offset_y),
                                            zoom,
                                            was_focused,
                                        )
                                    })
                                    .unwrap_or(el.input_value.len());
                                if let Some(el_mut) = js.doc.as_element_mut(fid) {
                                    if el_mut.select_temporal_segment_at_display_offset(pos, was_focused) {
                                        el_mut.selection = None;
                                    } else {
                                        let sel_start = if mods.shift {
                                            el_mut.selection_ends().0
                                        } else {
                                            pos
                                        };
                                        el_mut.selection = Some((sel_start, pos));
                                    }
                                }
                                js.doc.mark_tree_mutated(fid);
                            } else if el.tag_name == "select"
                                && !ferrum_js::forms::disabled(&js.doc, fid)
                                && el.get_attr("multiple").is_none()
                                && el
                                    .get_attr("size")
                                    .and_then(|s| s.trim().parse::<u32>().ok())
                                    .is_none_or(|n| n <= 1)
                            {
                                open_select_node = Some(fid);
                            }
                        }
                        if let Some(el) = js.doc.as_element(target)
                            && el.is_range_control()
                            && !ferrum_js::forms::disabled(&js.doc, target)
                        {
                            start_range_node = Some((realm, target, el.range_value_string()));
                        }
                        if !is_interactive && captured.is_none() && start_range_node.is_none() {
                            start_text_selection = true;
                        }
                    }
                    js.doc.mark_dirty();
                    js.leave_realm(prev);
                }
                let _ = self.sync_focus_from_js();
                if button == MouseButton::Left {
                    self.set_mirror_active_node(active_target);
                    if start_text_selection {
                        self.begin_mirror_text_selection(realm, page_pt);
                    }
                }
                if let Some((range_realm, range_id, initial_value)) = start_range_node {
                    let thumb_grab = self.js.as_ref().and_then(|js| {
                        let el = js.doc.as_element(range_id).filter(|e| e.is_range_control())?;
                        let (raw_frac, on_thumb) = self.range_hit_in_realm(
                            range_realm,
                            range_id,
                            el,
                            outer_vp,
                            sx,
                            sy,
                        )?;
                        let cur_frac = el.range_spec().fraction(el.range_value());
                        Some((cur_frac - raw_frac, on_thumb))
                    });
                    let (grab_offset_frac, changed) = match thumb_grab {
                        Some((offset, true)) => (offset, false),
                        _ => (
                            0.0,
                            self.update_range_at(range_realm, range_id, outer_vp, sx, sy, 0.0),
                        ),
                    };
                    self.active_range = Some(ActiveRangeDrag {
                        realm: range_realm,
                        node: range_id,
                        initial_value,
                        changed,
                        grab_offset_frac,
                    });
                }
                let opened = open_select_node.is_some_and(|sid| self.open_select_popup(sid));
                self.needs_repaint = true;
                opened
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn child_top_nav_policy(&self, id: NodeId) -> (bool, bool) {
        self.frames.children.get(&id).map_or((true, true), |c| {
            (
                c.spec.allows("allow-top-navigation"),
                c.spec.allows("allow-top-navigation-by-user-activation"),
            )
        })
    }

    pub(super) fn mirror_mouse_up(
        &mut self,
        id: NodeId,
        outer_vp: Rect,
        sx: f32,
        sy: f32,
        vp: Rect,
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Modifiers,
        storage: &mut BrowserStorage,
        menu: Option<u64>,
    ) -> TabAction {
        let press = self.frames.mirror_press.take();
        let press_remote = self.frames.mirror_press_remote.take();
        if button == MouseButton::Left {
            self.end_mirror_selecting();
        }
        let mut finished_range = if button == MouseButton::Left {
            self.active_range.take()
        } else {
            None
        };
        if let Some(mut drag) = finished_range {
            if self.update_range_at(
                drag.realm,
                drag.node,
                outer_vp,
                sx,
                sy,
                drag.grab_offset_frac,
            ) {
                drag.changed = true;
            }
            finished_range = Some(drag);
        }
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, x, y, false));
        let Some(hit) = resolved else {
            if button == MouseButton::Left {
                self.set_mirror_active_node(None);
            }
            if let Some(drag) = finished_range {
                self.finish_range_drag_change(drag);
            }
            if let Some((frame_id, r_vp, rx, ry)) = press_remote
                && self.frames.has_child(frame_id)
            {
                let (action, reply) = self.in_frame(frame_id, |child| {
                    let action = child.release_mouse(r_vp, button, rx, ry, mods, storage, menu);
                    (action, child.context_reply.take())
                });
                if let Some(mut reply) = reply {
                    reply.node = Some(id.0);
                    self.context_reply = Some(reply);
                }
                self.needs_repaint = true;
                return action;
            }
            if let Some(serial) = menu
                && button == MouseButton::Right
            {
                self.context_reply = Some(ContextReply {
                    serial,
                    allowed: false,
                    node: Some(id.0),
                    link: None,
                });
            }
            return TabAction::None;
        };
        match hit {
            MirrorHit::Remote { frame_id, vp, x, y } => {
                if button == MouseButton::Left {
                    self.set_mirror_active_node(None);
                }
                if let Some(drag) = finished_range {
                    self.finish_range_drag_change(drag);
                }
                if self.frames.has_child(frame_id) {
                    let (action, reply) = self.in_frame(frame_id, |child| {
                        let action = child.release_mouse(vp, button, x, y, mods, storage, menu);
                        (action, child.context_reply.take())
                    });
                    if let Some(mut reply) = reply {
                        reply.node = Some(id.0);
                        self.context_reply = Some(reply);
                    }
                    self.needs_repaint = true;
                    return action;
                }
                if let Some(serial) = menu
                    && button == MouseButton::Right
                {
                    self.context_reply = Some(ContextReply {
                        serial,
                        allowed: false,
                        node: Some(id.0),
                        link: None,
                    });
                }
                TabAction::None
            }
            MirrorHit::Live {
                realm,
                live_node,
                client_x,
                client_y,
                offset_x,
                offset_y,
                link_url,
                media_action,
                ..
            } => {
                if button == MouseButton::Left {
                    self.set_mirror_active_node(None);
                }
                if let Some((frame_id, r_vp, rx, ry)) = press_remote
                    && self.frames.has_child(frame_id)
                {
                    if let Some(drag) = finished_range {
                        self.finish_range_drag_change(drag);
                    }
                    let (action, reply) = self.in_frame(frame_id, |child| {
                        let action = child.release_mouse(r_vp, button, rx, ry, mods, storage, menu);
                        (action, child.context_reply.take())
                    });
                    if let Some(mut reply) = reply {
                        reply.node = Some(id.0);
                        self.context_reply = Some(reply);
                    }
                    self.needs_repaint = true;
                    return action;
                }
                let mut tab_action = TabAction::None;
                let bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                };
                let pressed = self.mouse_buttons_mask & bit != 0;
                self.mouse_buttons_mask &= !bit;
                let buttons = self.mouse_buttons_mask;
                let release = buttons == 0;
                let suppress_mouse = self.frames.mirror_pointer.suppress_mouse;
                if release {
                    self.frames.mirror_pointer.suppress_mouse = false;
                }
                let btn_num = match button {
                    MouseButton::Left => 0,
                    MouseButton::Middle => 1,
                    MouseButton::Right => 2,
                };
                let right_click =
                    pressed && button == MouseButton::Right && outer_vp.contains(sx, sy);
                let mut allow_menu = right_click;
                let mut context_link: Option<String> = None;
                let mirror_has_selection = find_mirror_child(&self.frames.children, realm)
                    .is_some_and(|c| !c.tab.selected_text.is_empty());
                if let Some(js) = &mut self.js
                    && let Some(prev) = js.enter_active_realm(realm)
                {
                    let base_init = DomEventInit {
                        button: btn_num,
                        buttons,
                        client_x,
                        client_y,
                        offset_x,
                        offset_y,
                        bubbles: true,
                        cancelable: true,
                        ctrl_key: mods.ctrl,
                        shift_key: mods.shift,
                        alt_key: mods.alt,
                        pointer_id: Some(1),
                        ..Default::default()
                    };
                    let captured = js.process_pending_pointer_capture(1, &base_init);
                    let up_target = captured.unwrap_or(live_node);
                    let up_realm = if captured.is_some() {
                        js.pointer_capture_realm(1).map_or(realm, |(r, _)| r)
                    } else {
                        realm
                    };
                    let (ox, oy) = if let Some(cap) = captured
                        && let Some((l, t, _, _)) = js.client_box(cap)
                    {
                        (client_x - l, client_y - t)
                    } else {
                        (offset_x, offset_y)
                    };
                    if release {
                        js.set_pointer_active(1, true, false);
                    }
                    if let Some(prev_up) = js.enter_active_realm(up_realm) {
                        dispatch_dom_event(
                            js,
                            Some(up_target),
                            DomEventInit {
                                event_type: if release { "pointerup" } else { "pointermove" }
                                    .into(),
                                offset_x: ox,
                                offset_y: oy,
                                ..base_init.clone()
                            },
                        );
                        if !suppress_mouse {
                            dispatch_dom_event(
                                js,
                                Some(up_target),
                                DomEventInit {
                                    event_type: String::from("mouseup"),
                                    offset_x: ox,
                                    offset_y: oy,
                                    ..base_init.clone()
                                },
                            );
                        }
                        js.leave_realm(prev_up);
                    }
                    if release {
                        let release_init = DomEventInit {
                            offset_x: ox,
                            offset_y: oy,
                            ..base_init.clone()
                        };
                        js.implicit_release_pointer_capture(1, &release_init);
                    }
                    if let Some(drag) = finished_range.take() {
                        let connected_match = if drag.realm == 0 {
                            js.doc.as_element(drag.node).is_some()
                        } else {
                            js.active_realm_for_connected_node(drag.node) == Some(drag.realm)
                        };
                        let final_changed = connected_match
                            && (drag.changed
                                || js
                                    .doc
                                    .as_element(drag.node)
                                    .is_some_and(|e| e.range_value_string() != drag.initial_value));
                        if final_changed
                            && let Some(prev_drag) = js.enter_active_realm(drag.realm)
                        {
                            dispatch_dom_event(
                                js,
                                Some(drag.node),
                                DomEventInit {
                                    event_type: String::from("change"),
                                    bubbles: true,
                                    cancelable: false,
                                    ..Default::default()
                                },
                            );
                            js.doc.mark_dirty();
                            js.leave_realm(prev_drag);
                        }
                    }
                    if right_click {
                        let ctx_target = resolve_live_pointer_element(&js.doc, up_target)
                            .or(Some(up_target));
                        allow_menu = !dispatch_dom_event(
                            js,
                            ctx_target,
                            DomEventInit {
                                event_type: String::from("contextmenu"),
                                client_x,
                                client_y,
                                offset_x: ox,
                                offset_y: oy,
                                button: 2,
                                buttons,
                                ctrl_key: mods.ctrl,
                                shift_key: mods.shift,
                                alt_key: mods.alt,
                                bubbles: true,
                                cancelable: true,
                                ..Default::default()
                            },
                        ) && js.pending_navigation.is_none()
                            && js.pending_form.is_none()
                            && !js.has_pending_iframe_nav();
                        let raw_href = resolve_live_anchor(&js.doc, up_target)
                            .map(|(_, h)| h)
                            .or(link_url);
                        context_link = raw_href
                            .and_then(|href| js.document_base_url.join(href.trim()).ok())
                            .map(|u| u.to_string())
                            .filter(|s| s.len() <= 64 * 1024);
                    }
                    if pressed
                        && button == MouseButton::Middle
                        && let Some((aid, href)) = resolve_live_anchor(&js.doc, up_target)
                        && !ferrum_js::forms::disabled(&js.doc, aid)
                        && let Ok(u) = js.document_base_url.join(href.trim())
                        && js.base_url.allows_navigation_to(&u)
                        && matches!(u.scheme.as_str(), "http" | "https")
                    {
                        let ref_pol = js.doc.as_element(aid).and_then(|el| {
                            if el.get_attr("rel").is_some_and(|v| {
                                v.split_ascii_whitespace()
                                    .any(|tok| tok.eq_ignore_ascii_case("noreferrer"))
                            }) {
                                Some(ReferrerPolicy::NoReferrer)
                            } else {
                                el.get_attr("referrerpolicy")
                                    .and_then(ReferrerPolicy::parse)
                            }
                        });
                        let initiator_url = matches!(js.base_url.scheme.as_str(), "http" | "https")
                            .then(|| js.base_url.clone());
                        tab_action = TabAction::OpenNewTab(ferrum_js::OpenTabRequest {
                            url: u,
                            initiator_url,
                            referrer_policy: ref_pol.or(Some(self.http.referrer_policy)),
                            popup_id: None,
                            window_name: None,
                            sandbox: js.realm_inherited_popup_sandbox(realm),
                            allow_create: true,
                            navigate_if_reused: true,
                            creator_base_url: None,
                            creator_origin: None,
                            session_storage_snapshot: None,
                            seq: ferrum_js::alloc_popup_seq(),
                        });
                    }
                    if button == MouseButton::Left
                        && !mirror_has_selection
                        && let Some((press_realm, press_node, MouseButton::Left)) = press
                        && press_realm == realm
                        && let Some(target) = if let Some(cap) = captured {
                            js.doc.as_element(cap).map(|_| cap)
                        } else {
                            Tab::lowest_common_inclusive_ancestor(&js.doc, press_node, live_node)
                        }
                    {
                        let (cx, cy) = if target != live_node
                            && let Some((l, t, _, _)) = js.client_box(target)
                        {
                            (client_x - l, client_y - t)
                        } else {
                            (ox, oy)
                        };
                        let prevented = ferrum_js::forms::click(
                            js,
                            target,
                            DomEventInit {
                                event_type: "click".into(),
                                button: 0,
                                buttons,
                                client_x,
                                client_y,
                                offset_x: cx,
                                offset_y: cy,
                                bubbles: true,
                                cancelable: true,
                                ctrl_key: mods.ctrl,
                                shift_key: mods.shift,
                                alt_key: mods.alt,
                                ..Default::default()
                            },
                        );
                        if !prevented
                            && target == live_node
                            && let Some(media) = media_action
                        {
                            input::move_focus(
                                js,
                                Some(live_node),
                                &mut self.edited_field,
                            );
                            js.media_action(live_node, media);
                        } else if !prevented
                            && let Some((aid, href)) = resolve_live_anchor(&js.doc, target)
                            && !ferrum_js::forms::disabled(&js.doc, aid)
                        {
                            let (link_target, has_noopener, has_explicit_opener, ref_pol) = js
                                .doc
                                .as_element(aid)
                                .map(|el| {
                                    let t = el.get_attr("target").map(str::to_owned);
                                    let mut noopener = false;
                                    let mut opener = false;
                                    if let Some(v) = el.get_attr("rel") {
                                        for tok in v.split_ascii_whitespace() {
                                            if tok.eq_ignore_ascii_case("noopener")
                                                || tok.eq_ignore_ascii_case("noreferrer")
                                            {
                                                noopener = true;
                                            } else if tok.eq_ignore_ascii_case("opener") {
                                                opener = true;
                                            }
                                        }
                                    }
                                    let rp = if el.get_attr("rel").is_some_and(|v| {
                                        v.split_ascii_whitespace()
                                            .any(|tok| tok.eq_ignore_ascii_case("noreferrer"))
                                    }) {
                                        Some(ReferrerPolicy::NoReferrer)
                                    } else {
                                        el.get_attr("referrerpolicy")
                                            .and_then(ReferrerPolicy::parse)
                                    };
                                    (t, noopener, opener, rp)
                                })
                                .unwrap_or((None, false, false, None));
                            let target_str = link_target.as_deref().unwrap_or("").trim();
                            let is_self_name = !has_noopener
                                && !target_str.is_empty()
                                && !target_str.eq_ignore_ascii_case("_blank")
                                && !target_str.eq_ignore_ascii_case("_top")
                                && !target_str.eq_ignore_ascii_case("_parent")
                                && js.window_name_matches(realm, target_str);
                            let is_top_name = !has_noopener
                                && !target_str.is_empty()
                                && !is_self_name
                                && !target_str.eq_ignore_ascii_case("_blank")
                                && !target_str.eq_ignore_ascii_case("_self")
                                && !target_str.eq_ignore_ascii_case("_parent")
                                && js.window_name_matches(0, target_str);
                            let is_named_target = !target_str.is_empty()
                                && !is_self_name
                                && !is_top_name
                                && !target_str.eq_ignore_ascii_case("_blank")
                                && !target_str.eq_ignore_ascii_case("_self")
                                && !target_str.eq_ignore_ascii_case("_top")
                                && !target_str.eq_ignore_ascii_case("_parent");
                            if mods.ctrl {
                                if let Ok(u) = js.document_base_url.join(href.trim())
                                    && js.base_url.allows_navigation_to(&u)
                                    && matches!(u.scheme.as_str(), "http" | "https")
                                {
                                    let initiator_url =
                                        matches!(js.base_url.scheme.as_str(), "http" | "https")
                                            .then(|| js.base_url.clone());
                                    tab_action = TabAction::OpenNewTab(ferrum_js::OpenTabRequest {
                                        url: u,
                                        initiator_url,
                                        referrer_policy: ref_pol.or(Some(self.http.referrer_policy)),
                                        popup_id: None,
                                        window_name: None,
                                        sandbox: js.realm_inherited_popup_sandbox(realm),
                                        allow_create: true,
                                        navigate_if_reused: true,
                                        creator_base_url: None,
                                        creator_origin: None,
                                        session_storage_snapshot: None,
                                        seq: ferrum_js::alloc_popup_seq(),
                                    });
                                }
                            } else if target_str.eq_ignore_ascii_case("_blank") || is_named_target {
                                if let Ok(u) = js.document_base_url.join(href.trim())
                                    && js.base_url.allows_navigation_to(&u)
                                    && matches!(u.scheme.as_str(), "http" | "https")
                                {
                                    let eff_rp = ref_pol.or(Some(self.http.referrer_policy));
                                    if is_named_target
                                        && !has_noopener
                                        && js.navigate_named_iframe(realm, target_str, u.clone(), eff_rp)
                                    {
                                        // Navigated an existing named iframe in-place.
                                    } else if js.realm_allows_popup(realm) {
                                        let initiator_url =
                                            matches!(js.base_url.scheme.as_str(), "http" | "https")
                                                .then(|| js.base_url.clone());
                                        let window_name = (is_named_target && !has_noopener)
                                            .then(|| target_str.to_owned());
                                        let needs_opener = window_name.is_some()
                                            || (has_explicit_opener && !has_noopener);
                                        let popup_id = needs_opener.then(|| {
                                            let id = ferrum_js::alloc_popup_id();
                                            js.register_anchor_popup(id, realm);
                                            id
                                        });
                                        if let Some(id) = popup_id
                                            && !self.owned_popup_ids.contains(&id)
                                            && self.owned_popup_ids.len() < 32
                                        {
                                            self.owned_popup_ids.push(id);
                                        }
                                        let creator_origin = js.realm_effective_origin(realm);
                                        tab_action = TabAction::OpenNewTab(ferrum_js::OpenTabRequest {
                                            url: u,
                                            initiator_url,
                                            referrer_policy: eff_rp,
                                            popup_id,
                                            window_name,
                                            sandbox: js.realm_inherited_popup_sandbox(realm),
                                            allow_create: true,
                                            navigate_if_reused: true,
                                            creator_base_url: None,
                                            creator_origin,
                                            session_storage_snapshot: None,
                                            seq: ferrum_js::alloc_popup_seq(),
                                        });
                                    }
                                }
                            } else if target_str.eq_ignore_ascii_case("_top") || is_top_name {
                                if js.realm_sandbox_allows_top_nav(realm, true) {
                                    let resolved = js
                                        .document_base_url
                                        .join(href.trim())
                                        .map(|u| u.to_string())
                                        .unwrap_or(href);
                                    js.navigate_child_realm_with_referrer(0, resolved, ref_pol);
                                }
                            } else if target_str.eq_ignore_ascii_case("_parent") {
                                match js.realm_parent(realm) {
                                    Some(0) => {
                                        if js.realm_sandbox_allows_top_nav(realm, true) {
                                            let resolved = js
                                                .document_base_url
                                                .join(href.trim())
                                                .map(|u| u.to_string())
                                                .unwrap_or(href);
                                            js.navigate_child_realm_with_referrer(
                                                0, resolved, ref_pol,
                                            );
                                        }
                                    }
                                    Some(pr) => {
                                        let resolved = js
                                            .document_base_url
                                            .join(href.trim())
                                            .map(|u| u.to_string())
                                            .unwrap_or(href);
                                        js.navigate_child_realm_with_referrer(
                                            pr, resolved, ref_pol,
                                        );
                                    }
                                    None => {}
                                }
                            } else {
                                js.navigate_child_realm_with_referrer(realm, href, ref_pol);
                            }
                        }
                        if matches!(tab_action, TabAction::None)
                            && let Some((mut open_req, _)) = js.pending_open_tabs.pop_front()
                            && (matches!(open_req.url.scheme.as_str(), "http" | "https")
                                || (open_req.url.scheme == "about"
                                    && open_req.url.opaque.as_deref() == Some("blank")))
                        {
                            open_req.referrer_policy.get_or_insert(self.http.referrer_policy);
                            tab_action = TabAction::OpenNewTab(open_req);
                        }
                    }
                    js.doc.mark_dirty();
                    js.leave_realm(prev);
                }
                if let Some(serial) = menu
                    && button == MouseButton::Right
                {
                    self.context_reply = Some(ContextReply {
                        serial,
                        allowed: allow_menu,
                        node: Some(id.0),
                        link: context_link,
                    });
                }
                self.needs_repaint = true;
                tab_action
            }
        }
    }
}

struct PreservedMirrorTree {
    realm: u16,
    scroll_notified: (f32, f32),
    selection: (bool, Option<(f32, f32)>, Vec<Rect>, String),
    css: Option<ferrum_js::PreservedMirrorCssState>,
    stylesheets: HashMap<String, Rc<Stylesheet>>,
    font_set: fonts::FontSet,
    fonts: Option<FontSystem>,
    children: HashMap<NodeId, PreservedMirrorTree>,
}

fn snapshot_mirror_css_tree(child: &mut Child) -> PreservedMirrorTree {
    let realm = child.mirror_realm;
    let scroll_notified = child.mirror_scroll_notified;
    let selection = (
        child.tab.selecting_text,
        child.tab.sel_anchor_page,
        std::mem::take(&mut child.tab.sel_rects),
        std::mem::take(&mut child.tab.selected_text),
    );
    let css = child
        .tab
        .js
        .as_ref()
        .map(|js| js.snapshot_mirror_css_animations(&child.mirror_to_live));
    let mut stylesheets = HashMap::new();
    for (_, sheet) in &child.tab.external_stylesheets {
        if let Some((_, href)) = &sheet.owner
            && let Ok(resolved) = child.tab.resolve_base_url.join_subresource(href)
        {
            stylesheets.insert(resolved.to_string(), Rc::clone(sheet));
        }
    }
    let mut font_set = std::mem::take(&mut child.tab.font_set);
    font_set.retain_ready();
    let fonts = child
        .tab
        .js
        .as_mut()
        .map(|js| std::mem::replace(&mut js.fonts, FontSystem::new()));
    let mut children = HashMap::new();
    for (&dst_f, nested) in &mut child.tab.frames.children {
        if nested.is_visual_mirror()
            && let Some(&live_f) = child.mirror_to_live.get(&dst_f)
        {
            children.insert(live_f, snapshot_mirror_css_tree(nested));
        }
    }
    PreservedMirrorTree {
        realm,
        scroll_notified,
        selection,
        css,
        stylesheets,
        font_set,
        fonts,
        children,
    }
}

fn sync_mirror_focus_recursive(js: &JsRuntime, child: &mut Child) -> bool {
    let mut changed = false;
    let target_focused = js
        .realm_doc_root(child.mirror_realm)
        .and_then(|sub_doc| js.focused_node_for_root_unretargeted(sub_doc))
        .and_then(|live_id| {
            child
                .mirror_to_live
                .iter()
                .find_map(|(&m, &l)| (l == live_id).then_some(m))
        });
    if child.tab.interaction.focused != target_focused {
        child.tab.interaction.focused = target_focused;
        child.tab.needs_style_and_layout = true;
        child.tab.needs_repaint = true;
        changed = true;
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() && sync_mirror_focus_recursive(js, nested) {
            child.tab.needs_repaint = true;
            changed = true;
        }
    }
    changed
}

fn install_mirror_doc(
    tab: &mut Tab,
    mirror: ferrum_js::MirrorDoc,
    fallback_csp: Option<&CspPolicy>,
    storage: &mut BrowserStorage,
    preserved: Option<PreservedMirrorTree>,
) -> (u16, u64, (f32, f32), HashMap<NodeId, NodeId>, Vec<(NodeId, NodeId)>) {
    let (
        scroll_notified,
        preserved_selection,
        preserved_css,
        preserved_sheets,
        preserved_font_set,
        preserved_fonts,
        mut preserved_children,
    ) = match preserved {
        Some(p) => (
            if p.realm == mirror.realm {
                p.scroll_notified
            } else {
                (0.0, 0.0)
            },
            if p.realm == mirror.realm {
                Some(p.selection)
            } else {
                None
            },
            p.css,
            p.stylesheets,
            Some(p.font_set),
            p.fonts,
            p.children,
        ),
        None => (
            (0.0, 0.0),
            None,
            None,
            HashMap::new(),
            None,
            None,
            HashMap::new(),
        ),
    };
    let csp = mirror.csp.or_else(|| fallback_csp.cloned());
    let mirror_url = mirror.base_url;
    tab.frames.is_visual_mirror = true;
    tab.preserved_mirror_css = preserved_sheets;
    tab.install_document(
        mirror_url.clone(),
        String::new(),
        mirror.doc,
        None,
        csp.clone(),
        storage,
    );
    tab.preserved_mirror_css.clear();
    if let Some((selecting, anchor, rects, text)) = preserved_selection {
        tab.selecting_text = selecting;
        tab.sel_anchor_page = anchor;
        tab.sel_rects = rects;
        tab.selected_text = text;
    }
    if let Some(fs) = preserved_font_set {
        tab.font_set = fs;
    }
    tab.interaction.focused = mirror.focused;
    if let Some(js) = tab.js.as_mut() {
        if let Some(fonts) = preserved_fonts {
            js.fonts = fonts;
        }
        if let Some(css_state) = preserved_css {
            js.restore_mirror_css_animations(css_state, &mirror.mirror_to_live);
        }
        js.set_mirrored_animations(mirror.animations);
    }
    let zoom = tab.zoom.max(0.1);
    tab.scroll_x = (mirror.scroll_pos.0 * zoom).max(0.0);
    tab.scroll_y = (mirror.scroll_pos.1 * zoom).max(0.0);
    tab.elem_scroll_x = mirror.elem_scroll_x;
    tab.elem_scroll_y = mirror.elem_scroll_y;
    for (dst_f, src_f, nested_mirror) in mirror.nested_mirrors {
        let nested_preserved = preserved_children.remove(&src_f);
        let mut nested_tab = Box::new(Tab::empty(
            tab.id,
            nested_mirror.base_url.clone(),
            tab.http.clone(),
            storage,
            300.,
            150.,
        ));
        nested_tab.resource_cache_scope = tab.resource_cache_scope;
        nested_tab.ephemeral_owner = tab.ephemeral_owner;
        nested_tab.ephemeral_scope_base = tab.ephemeral_scope_base;
        nested_tab.js_enabled = false;
        nested_tab.frames.is_visual_mirror = true;
        nested_tab.frames.tree = tab.frames.tree.clone();
        nested_tab.zoom = tab.zoom;
        nested_tab.dark_mode = tab.dark_mode;
        nested_tab.reduced_motion = tab.reduced_motion;
        nested_tab.preserve_net_log = tab.preserve_net_log;
        nested_tab.language = tab.language;
        let (n_realm, n_doc_gen, n_scroll_notified, n_to_live, n_remote_slots) = install_mirror_doc(
            &mut nested_tab,
            nested_mirror,
            csp.as_ref(),
            storage,
            nested_preserved,
        );
        let loaded = Some(nested_tab.nav_generation);
        let doc_exposed = Some(nested_tab.nav_generation);
        tab.frames.children.insert(
            dst_f,
            Child {
                spec: Spec {
                    source: Source::VisualMirror(dst_f, 0),
                    sandbox: None,
                    referrer: None,
                },
                inherit: InheritPolicy::default(),
                tab: nested_tab,
                loaded,
                doc_exposed,
                caret: false,
                parent_realm: 0,
                mirror_host: None,
                mirror_realm: n_realm,
                mirror_doc_gen: n_doc_gen,
                mirror_scroll_notified: n_scroll_notified,
                mirror_to_live: n_to_live,
                mirror_remote_slots: n_remote_slots,
            },
        );
    }
    if let Some(js) = &tab.js {
        tab.frames.scanned = Some(js.doc.dirty_generation);
    }
    (
        mirror.realm,
        mirror.doc_gen,
        scroll_notified,
        mirror.mirror_to_live,
        mirror.remote_slots,
    )
}

fn apply_mirror_pending_scrolls(js: &mut JsRuntime, child: &mut Child) -> bool {
    let mut changed = false;
    if let Some((sx, sy)) = js.take_child_pending_scroll(child.mirror_realm) {
        let zoom = child.tab.zoom.max(0.1);
        child.tab.scroll_x = (sx * zoom).max(0.0);
        child.tab.scroll_y = (sy * zoom).max(0.0);
        if child.tab.layout.is_some() {
            child.tab.clamp_scroll();
            let actual = (child.tab.scroll_x / zoom, child.tab.scroll_y / zoom);
            js.set_child_scroll_pos(child.mirror_realm, actual);
            if (actual.0 - child.mirror_scroll_notified.0).abs() > 0.01
                || (actual.1 - child.mirror_scroll_notified.1).abs() > 0.01
            {
                child.mirror_scroll_notified = actual;
                if let Some(prev) = js.enter_active_realm(child.mirror_realm) {
                    view::notify(js, None);
                    js.leave_realm(prev);
                }
            }
        }
        child.tab.needs_repaint = true;
        changed = true;
    }
    if !js.view.pending_elements.is_empty() {
        let matched: Vec<(NodeId, NodeId)> = child
            .mirror_to_live
            .iter()
            .filter_map(|(&mirror_id, &live_id)| {
                js.view
                    .pending_elements
                    .contains(&live_id)
                    .then_some((mirror_id, live_id))
            })
            .collect();
        for (mirror_id, live_id) in matched {
            js.view.pending_elements.remove(&live_id);
            let moved_x = copy_remapped_scroll(
                &mut child.tab.elem_scroll_x,
                mirror_id,
                js.view.offsets_x.get(&live_id).copied(),
            );
            let moved_y = copy_remapped_scroll(
                &mut child.tab.elem_scroll_y,
                mirror_id,
                js.view.offsets.get(&live_id).copied(),
            );
            if moved_x || moved_y {
                child.tab.needs_repaint = true;
                changed = true;
                if let Some(prev) = js.enter_active_realm(child.mirror_realm) {
                    let _ = dispatch_dom_event(
                        js,
                        Some(live_id),
                        DomEventInit {
                            event_type: "scroll".into(),
                            ..Default::default()
                        },
                    );
                    js.leave_realm(prev);
                }
            }
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() && apply_mirror_pending_scrolls(js, nested) {
            child.tab.needs_repaint = true;
            changed = true;
        }
    }
    changed
}

fn copy_remapped_scroll(
    dst: &mut HashMap<NodeId, f32>,
    dst_id: NodeId,
    val: Option<f32>,
) -> bool {
    let next = val.unwrap_or(0.0);
    let prev = dst.get(&dst_id).copied().unwrap_or(0.0);
    if (next - prev).abs() <= 0.01 {
        return false;
    }
    if next.abs() > 0.01 {
        dst.insert(dst_id, next);
    } else {
        dst.remove(&dst_id);
    }
    true
}

fn sync_mirror_scroll_recursive(js: &mut JsRuntime, child: &mut Child) {
    let zoom = child.tab.zoom.max(0.1);
    let next_pos = (child.tab.scroll_x / zoom, child.tab.scroll_y / zoom);
    js.set_child_scroll_pos(child.mirror_realm, next_pos);
    let vp_moved = child.tab.layout.is_some()
        && ((child.mirror_scroll_notified.0 - next_pos.0).abs() > 0.01
            || (child.mirror_scroll_notified.1 - next_pos.1).abs() > 0.01);
    if vp_moved {
        child.mirror_scroll_notified = next_pos;
    }
    let mut moved_elems = Vec::new();
    for (&mirror_id, &live_id) in &child.mirror_to_live {
        let mx = copy_remapped_scroll(
            &mut js.view.offsets_x,
            live_id,
            child.tab.elem_scroll_x.get(&mirror_id).copied(),
        );
        let my = copy_remapped_scroll(
            &mut js.view.offsets,
            live_id,
            child.tab.elem_scroll_y.get(&mirror_id).copied(),
        );
        if mx || my {
            moved_elems.push(live_id);
        }
    }
    if vp_moved || !moved_elems.is_empty() {
        js.view_changed();
        if let Some(prev) = js.enter_active_realm(child.mirror_realm) {
            if vp_moved {
                view::notify(js, None);
            }
            for live_id in moved_elems {
                view::notify(js, Some(live_id));
            }
            js.leave_realm(prev);
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            sync_mirror_scroll_recursive(js, nested);
        }
    }
}

fn tick_visual_mirror_recursive(child: &mut Child, storage: &mut BrowserStorage) {
    child.tab.tick(storage);
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            tick_visual_mirror_recursive(nested, storage);
        }
    }
}

fn visual_mirror_needs_repaint(child: &Child) -> bool {
    if child.tab.needs_repaint || child.tab.needs_style_and_layout {
        return true;
    }
    child
        .tab
        .frames
        .children
        .values()
        .any(|n| n.is_visual_mirror() && visual_mirror_needs_repaint(n))
}

fn collect_mirror_css_animation_notices_recursive(
    child: &mut Child,
    out: &mut Vec<(u16, NodeId, ferrum_js::CssAnimationNotice)>,
) {
    if let Some(mirror_js) = child.tab.js.as_mut() {
        for notice in mirror_js.take_mirror_css_animation_notices() {
            if let Some(&live_id) = child.mirror_to_live.get(&notice.node) {
                out.push((child.mirror_realm, live_id, notice));
            }
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            collect_mirror_css_animation_notices_recursive(nested, out);
        }
    }
}

fn collect_loading_mirror_realms_recursive(
    child: &Child,
    loading: &mut HashSet<u16>,
    loading_css: &mut HashSet<u16>,
    installed_gens: &mut HashMap<u16, u64>,
) {
    if child.mirror_realm != 0 {
        installed_gens.insert(child.mirror_realm, child.mirror_doc_gen);
        if child.tab.pending_requests > 0 {
            loading.insert(child.mirror_realm);
        }
        if child.tab.pending_css_requests > 0 {
            loading_css.insert(child.mirror_realm);
        }
    }
    for nested in child.tab.frames.children.values() {
        if nested.is_visual_mirror() {
            collect_loading_mirror_realms_recursive(nested, loading, loading_css, installed_gens);
        }
    }
}

fn sync_mirror_stylesheets_recursive(
    js: &mut JsRuntime,
    child: &mut Child,
    link_events: &mut Vec<(u16, NodeId, &'static str)>,
) -> bool {
    let mut changed = false;
    let mirror_loading = child.tab.pending_css_requests > 0;
    if let Some(mirror_js) = child.tab.js.as_ref() {
        changed |= js.sync_mirror_stylesheets(
            child.mirror_realm,
            &child.mirror_to_live,
            mirror_js.view.sources.external(),
            mirror_loading,
        );
    }
    if !child.tab.pending_link_events.is_empty() {
        let events = std::mem::take(&mut child.tab.pending_link_events);
        for (mirror_nid, event_type, expected_key) in events {
            if expected_key.is_some() {
                continue;
            }
            if let Some(&live_nid) = child.mirror_to_live.get(&mirror_nid) {
                link_events.push((child.mirror_realm, live_nid, event_type));
            }
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            changed |= sync_mirror_stylesheets_recursive(js, nested, link_events);
        }
    }
    changed
}

fn media_surface_changed(
    live: &ferrum_html::dom::MediaSurface,
    mirror: Option<&ferrum_html::dom::MediaSurface>,
) -> bool {
    let Some(m) = mirror else {
        return true;
    };
    if live.width != m.width
        || live.height != m.height
        || live.playing != m.playing
        || live.muted != m.muted
        || live.failed != m.failed
        || live.tainted != m.tainted
        || live.time.to_bits() != m.time.to_bits()
        || live.duration.to_bits() != m.duration.to_bits()
        || live.buffered.to_bits() != m.buffered.to_bits()
    {
        return true;
    }
    match (&live.rgba, &m.rgba) {
        (None, None) => false,
        (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
        _ => true,
    }
}

fn sync_mirror_media_recursive(js: &JsRuntime, child: &mut Child) -> bool {
    let mut changed = false;
    if let Some(mirror_js) = child.tab.js.as_mut() {
        let mut size_changed = false;
        let mut present = HashSet::new();
        for (&mirror_id, &live_id) in &child.mirror_to_live {
            if let Some(live_surf) = js.doc.media_surfaces.get(&live_id) {
                present.insert(mirror_id);
                let prev = mirror_js.doc.media_surfaces.get(&mirror_id);
                if media_surface_changed(live_surf, prev) {
                    if prev.is_none_or(|p| p.width != live_surf.width || p.height != live_surf.height)
                    {
                        size_changed = true;
                    }
                    let mut copy = live_surf.clone();
                    copy.gpu_overlay = false;
                    mirror_js.doc.media_surfaces.insert(mirror_id, copy);
                    changed = true;
                }
            }
        }
        let before = mirror_js.doc.media_surfaces.len();
        mirror_js.doc.media_surfaces.retain(|id, _| present.contains(id));
        if mirror_js.doc.media_surfaces.len() != before {
            size_changed = true;
            changed = true;
        }
        // Mirror surfaces change intrinsic geometry without DOM stamps in
        // the mirror document; its incremental fingerprint tracks this.
        if changed {
            mirror_js.doc.media_generation =
                mirror_js.doc.media_generation.wrapping_add(1);
        }
        if size_changed {
            child.tab.needs_style_and_layout = true;
        }
        if changed {
            child.tab.needs_repaint = true;
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() && sync_mirror_media_recursive(js, nested) {
            child.tab.needs_repaint = true;
            changed = true;
        }
    }
    changed
}

fn sync_mirror_images_recursive(js: &mut JsRuntime, child: &Child) {
    if let Some(mirror_js) = child.tab.js.as_ref() {
        js.sync_mirror_images(
            child.mirror_realm,
            &child.mirror_to_live,
            &mirror_js.doc.image_sources,
            mirror_js.image_done_map(),
            &mirror_js.images,
        );
    }
    for nested in child.tab.frames.children.values() {
        if nested.is_visual_mirror() {
            sync_mirror_images_recursive(js, nested);
        }
    }
}

fn publish_mirror_layouts_recursive(js: &mut JsRuntime, child: &mut Child) -> bool {
    let mut notified = false;
    sync_mirror_images_recursive(js, child);
    if let Some(mirror_js) = child.tab.js.as_ref() {
        js.sync_mirror_fonts(child.mirror_realm, &mirror_js.fonts);
    }
    if let Some(layout) = child.tab.layout.clone() {
        let zoom = child.tab.zoom.max(0.1);
        let mirror_loading = child.tab.pending_css_requests > 0;
        if child.tab.pending_css_requests == 0
            && let Some(mirror_js) = child.tab.js.as_ref()
        {
            js.publish_mirror_layout(
                child.mirror_realm,
                &mirror_js.doc,
                &child.mirror_to_live,
                layout,
                Rc::clone(&child.tab.styles),
                Rc::clone(&child.tab.svg_sprites),
                mirror_js.view.sources.external(),
                mirror_loading,
            );
        }
        child.tab.clamp_scroll();
        let actual = (child.tab.scroll_x / zoom, child.tab.scroll_y / zoom);
        js.set_child_scroll_pos(child.mirror_realm, actual);
        if (actual.0 - child.mirror_scroll_notified.0).abs() > 0.01
            || (actual.1 - child.mirror_scroll_notified.1).abs() > 0.01
        {
            child.mirror_scroll_notified = actual;
            if let Some(prev) = js.enter_active_realm(child.mirror_realm) {
                view::notify(js, None);
                js.leave_realm(prev);
                notified = true;
            }
        }
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            notified |= publish_mirror_layouts_recursive(js, nested);
        }
    }
    notified
}

fn collect_mirror_remote_rects(
    mirror_tab: &Tab,
    remote_slots: &[(NodeId, NodeId)],
    out: &mut HashMap<NodeId, Rect>,
) {
    for &(dst_f, src_f) in remote_slots {
        let rect = mirror_tab
            .layout
            .as_ref()
            .and_then(|l| l.node_bounds.get(&dst_f).copied())
            .unwrap_or(Rect {
                x: 0.,
                y: 0.,
                width: 300.,
                height: 150.,
            });
        out.insert(src_f, rect);
    }
    for child in mirror_tab.frames.children.values() {
        if child.is_visual_mirror() {
            collect_mirror_remote_rects(&child.tab, &child.mirror_remote_slots, out);
        }
    }
}

fn inject_mirror_remote_surfaces(
    mirror_tab: &mut Tab,
    remote_slots: &[(NodeId, NodeId)],
    surfaces: &HashMap<NodeId, RgbaImage>,
) -> bool {
    let mut changed = false;
    for &(dst_f, src_f) in remote_slots {
        if let Some(surface) = surfaces.get(&src_f) {
            let differs = mirror_tab.frames.surfaces.get(&dst_f).is_none_or(|prev| {
                prev.width != surface.width
                    || prev.height != surface.height
                    || prev.data != surface.data
            });
            if differs {
                mirror_tab.frames.surfaces.insert(dst_f, surface.clone());
                changed = true;
            }
        } else if mirror_tab.frames.surfaces.remove(&dst_f).is_some() {
            changed = true;
        }
    }
    for child in mirror_tab.frames.children.values_mut() {
        if child.is_visual_mirror()
            && inject_mirror_remote_surfaces(&mut child.tab, &child.mirror_remote_slots, surfaces)
        {
            child.tab.needs_repaint = true;
            changed = true;
        }
    }
    changed
}

enum MirrorHit {
    Live {
        realm: u16,
        live_node: NodeId,
        mirror_node: NodeId,
        client_x: f32,
        client_y: f32,
        offset_x: f32,
        offset_y: f32,
        page_pt: (f32, f32),
        is_interactive: bool,
        cursor: CursorIcon,
        link_url: Option<String>,
        media_action: Option<ferrum_layout::MediaAction>,
        layout: Option<Rc<LayoutTree>>,
        zoom: f32,
    },
    Remote {
        frame_id: NodeId,
        vp: Rect,
        x: f32,
        y: f32,
    },
}

fn resolve_mirror_hit(
    child: &mut Child,
    vp: Rect,
    x: f32,
    y: f32,
    update_hover: bool,
) -> Option<MirrorHit> {
    let hit = child.tab.hit_test(vp, x, y);
    if let Some(ref h) = hit {
        if child.tab.frames.children.contains_key(&h.node)
            && let Some(rect) = child.tab.layout.as_ref().and_then(|l| l.node_bounds.get(&h.node)).copied()
        {
            let nested_vp = Rect {
                x: 0.,
                y: 0.,
                width: rect.width * child.tab.zoom,
                height: rect.height * child.tab.zoom,
            };
            let nx = h.offset_x * child.tab.zoom;
            let ny = h.offset_y * child.tab.zoom;
            if let Some(nested) = child.tab.frames.children.get_mut(&h.node) {
                return resolve_mirror_hit(nested, nested_vp, nx, ny, update_hover);
            }
        }
        if let Some(&(_, src_f)) = child
            .mirror_remote_slots
            .iter()
            .find(|&&(dst_f, _)| dst_f == h.node)
            && let Some(rect) = child.tab.layout.as_ref().and_then(|l| l.node_bounds.get(&h.node)).copied()
        {
            let remote_vp = Rect {
                x: 0.,
                y: 0.,
                width: rect.width * child.tab.zoom,
                height: rect.height * child.tab.zoom,
            };
            return Some(MirrorHit::Remote {
                frame_id: src_f,
                vp: remote_vp,
                x: h.offset_x * child.tab.zoom,
                y: h.offset_y * child.tab.zoom,
            });
        }
    }
    if update_hover {
        for nested in child.tab.frames.children.values_mut() {
            if nested.is_visual_mirror() {
                clear_mirror_hover_recursive(nested);
            }
        }
        let mut next_hovered = HashSet::new();
        if let Some(h) = hit.as_ref()
            && let Some(js) = &child.tab.js
        {
            let mut cur = Some(h.node);
            while let Some(nid) = cur {
                next_hovered.insert(nid);
                cur = js
                    .doc
                    .assigned_slot(nid)
                    .or_else(|| js.doc.nodes.get(nid.0).and_then(|n| n.parent))
                    .or_else(|| js.doc.shadow(nid).map(|s| s.host));
            }
        }
        if child.tab.interaction.hovered != next_hovered {
            child.tab.interaction.hovered = next_hovered;
            child.tab.needs_style_and_layout = true;
            child.tab.needs_repaint = true;
        }
    }
    let mirror_node = hit.as_ref().map_or(NodeId(0), |h| h.node);
    let live_node = child
        .mirror_to_live
        .get(&mirror_node)
        .copied()
        .or_else(|| child.mirror_to_live.get(&NodeId(0)).copied())?;
    let mut cursor = CursorIcon::Default;
    if let Some(ref h) = hit {
        if h.cursor_pointer {
            cursor = CursorIcon::Pointer;
        } else if let Some(fid) = h.form_input
            && let Some(el) = child.tab.js.as_ref().and_then(|js| js.doc.as_element(fid))
        {
            let it = el.get_attr("type").unwrap_or("text");
            if el.tag_name == "textarea"
                || (el.tag_name == "input"
                    && !matches!(
                        it,
                        "submit" | "button" | "reset" | "checkbox" | "radio" | "range"
                    ))
            {
                cursor = CursorIcon::Text;
            }
        }
    }
    let zoom = child.tab.zoom.max(0.1);
    let client_x = (x - vp.x) / zoom;
    let client_y = (y - vp.y) / zoom;
    let page_pt = (
        (x - vp.x + child.tab.scroll_x) / zoom,
        (y - vp.y + child.tab.scroll_y) / zoom,
    );
    let is_canvas = hit
        .as_ref()
        .and_then(|h| child.tab.js.as_ref()?.doc.as_element(h.node))
        .is_some_and(|e| e.tag_name == "canvas");
    let is_editable = hit.as_ref().is_some_and(|h| {
        child
            .tab
            .js
            .as_ref()
            .is_some_and(|js| ferrum_js::content_editable::editing_host(js, h.node).is_some())
    });
    let media_action = hit.as_ref().and_then(|h| h.media_action);
    let is_interactive = hit.as_ref().is_some_and(|h| {
        h.form_input.is_some()
            || h.link_href.is_some()
            || is_canvas
            || h.media_action.is_some()
    }) || is_editable;
    if is_editable && cursor == CursorIcon::Default {
        cursor = CursorIcon::Text;
    }
    Some(MirrorHit::Live {
        realm: child.mirror_realm,
        live_node,
        mirror_node,
        client_x,
        client_y,
        offset_x: hit.as_ref().map_or(client_x, |h| h.offset_x),
        offset_y: hit.as_ref().map_or(client_y, |h| h.offset_y),
        page_pt,
        is_interactive,
        cursor,
        link_url: hit.and_then(|h| h.link_href),
        media_action,
        layout: child.tab.layout.clone(),
        zoom: child.tab.zoom,
    })
}

fn find_mirror_child<'a>(children: &'a HashMap<NodeId, Child>, realm: u16) -> Option<&'a Child> {
    for child in children.values() {
        if !child.is_visual_mirror() {
            continue;
        }
        if child.mirror_realm == realm {
            return Some(child);
        }
        if let Some(found) = find_mirror_child(&child.tab.frames.children, realm) {
            return Some(found);
        }
    }
    None
}

fn find_mirror_child_mut(
    children: &mut HashMap<NodeId, Child>,
    realm: u16,
) -> Option<&mut Child> {
    for child in children.values_mut() {
        if !child.is_visual_mirror() {
            continue;
        }
        if child.mirror_realm == realm {
            return Some(child);
        }
        if let Some(found) = find_mirror_child_mut(&mut child.tab.frames.children, realm) {
            return Some(found);
        }
    }
    None
}

fn with_mirror_child_mut(
    children: &mut HashMap<NodeId, Child>,
    realm: u16,
    f: &mut impl FnMut(&mut Child) -> bool,
) -> bool {
    for child in children.values_mut() {
        if !child.is_visual_mirror() {
            continue;
        }
        if child.mirror_realm == realm {
            return f(child);
        }
        if with_mirror_child_mut(&mut child.tab.frames.children, realm, f) {
            child.tab.needs_repaint = true;
            return true;
        }
    }
    false
}

fn clear_mirror_selection_recursive(child: &mut Child) -> bool {
    let mut cleared = false;
    child.tab.selecting_text = false;
    child.tab.sel_anchor_page = None;
    if !child.tab.sel_rects.is_empty() || !child.tab.selected_text.is_empty() {
        child.tab.sel_rects.clear();
        child.tab.selected_text.clear();
        child.tab.needs_repaint = true;
        cleared = true;
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() && clear_mirror_selection_recursive(nested) {
            child.tab.needs_repaint = true;
            cleared = true;
        }
    }
    cleared
}

fn end_mirror_selecting_recursive(child: &mut Child) {
    child.tab.selecting_text = false;
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            end_mirror_selecting_recursive(nested);
        }
    }
}

fn find_mirror_selected_text_recursive(child: &Child) -> Option<&str> {
    if !child.tab.selected_text.is_empty() {
        return Some(child.tab.selected_text.as_str());
    }
    for nested in child.tab.frames.children.values() {
        if nested.is_visual_mirror()
            && let Some(text) = find_mirror_selected_text_recursive(nested)
        {
            return Some(text);
        }
    }
    None
}

fn mirror_is_selecting_recursive(child: &Child) -> bool {
    if child.tab.selecting_text {
        return true;
    }
    child
        .tab
        .frames
        .children
        .values()
        .any(|nested| nested.is_visual_mirror() && mirror_is_selecting_recursive(nested))
}

impl Tab {
    fn begin_mirror_text_selection(&mut self, realm: u16, page_pt: (f32, f32)) {
        with_mirror_child_mut(&mut self.frames.children, realm, &mut |child| {
            child.tab.selecting_text = true;
            child.tab.sel_anchor_page = Some(page_pt);
            false
        });
    }

    fn update_mirror_text_selection(&mut self, realm: u16, page_pt: (f32, f32)) -> bool {
        with_mirror_child_mut(&mut self.frames.children, realm, &mut |child| {
            if !child.tab.selecting_text {
                return false;
            }
            if let (Some(anchor), Some(lt)) = (child.tab.sel_anchor_page, &child.tab.layout) {
                let dist = ((page_pt.0 - anchor.0).powi(2) + (page_pt.1 - anchor.1).powi(2)).sqrt();
                if dist > 6.0 {
                    let (txt, rects) = lt.extract_selected_text(anchor, page_pt);
                    child.tab.selected_text = txt;
                    child.tab.sel_rects = rects;
                    child.tab.needs_repaint = true;
                }
            }
            true
        })
    }

    pub(super) fn mirror_is_selecting(&self) -> bool {
        self.frames
            .children
            .values()
            .any(|c| c.is_visual_mirror() && mirror_is_selecting_recursive(c))
    }

    pub(super) fn mirror_drag_select(&mut self, id: NodeId, vp: Rect, x: f32, y: f32) -> bool {
        let clamped_x = x.clamp(vp.x, vp.x + vp.width.max(1.0) - 1.0);
        let clamped_y = y.clamp(vp.y, vp.y + vp.height.max(1.0) - 1.0);
        let resolved = self
            .frames
            .children
            .get_mut(&id)
            .and_then(|c| resolve_mirror_hit(c, vp, clamped_x, clamped_y, false));
        if let Some(MirrorHit::Live { realm, page_pt, .. }) = resolved {
            if self.update_mirror_text_selection(realm, page_pt) {
                self.needs_repaint = true;
                return true;
            }
        }
        false
    }

    pub(super) fn clear_mirror_selections(&mut self) -> bool {
        let mut cleared = false;
        for child in self.frames.children.values_mut() {
            if child.is_visual_mirror() && clear_mirror_selection_recursive(child) {
                cleared = true;
            }
        }
        if cleared {
            self.needs_repaint = true;
        }
        cleared
    }

    pub(super) fn end_mirror_selecting(&mut self) {
        for child in self.frames.children.values_mut() {
            if child.is_visual_mirror() {
                end_mirror_selecting_recursive(child);
            }
        }
    }

    pub(super) fn mirror_selected_text(&self) -> Option<&str> {
        for child in self.frames.children.values() {
            if child.is_visual_mirror()
                && let Some(text) = find_mirror_selected_text_recursive(child)
            {
                return Some(text);
            }
        }
        if let Some(id) = self.frames.focus
            && let Some(child) = self.frames.children.get(&id)
            && !child.is_visual_mirror()
            && !child.tab.selected_text.is_empty()
        {
            return Some(child.tab.selected_text.as_str());
        }
        None
    }

    pub(super) fn mirror_selection_rect_count(&self) -> usize {
        fn count_recursive(child: &Child) -> usize {
            if !child.tab.sel_rects.is_empty() {
                return child.tab.sel_rects.len();
            }
            for nested in child.tab.frames.children.values() {
                if nested.is_visual_mirror() {
                    let n = count_recursive(nested);
                    if n > 0 {
                        return n;
                    }
                }
            }
            0
        }
        for child in self.frames.children.values() {
            if child.is_visual_mirror() {
                let n = count_recursive(child);
                if n > 0 {
                    return n;
                }
            }
        }
        0
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn mirror_range_hit_parts(
    js: &JsRuntime,
    layout: &LayoutTree,
    frames: &Host,
    elem_scroll_x: &HashMap<NodeId, f32>,
    elem_scroll_y: &HashMap<NodeId, f32>,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    realm: u16,
    live_node: NodeId,
    el: &ferrum_html::ElementData,
    vp_rect: Rect,
    sx: f32,
    sy: f32,
) -> Option<(f32, bool)> {
    let mut chain = Vec::new();
    let mut cur = realm;
    for _ in 0..=16 {
        if cur == 0 {
            break;
        }
        let frame = js.realm_frame_node(cur)?;
        chain.push((cur, frame));
        match js.realm_parent(cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    chain.reverse();
    let &(_, top_frame) = chain.first()?;
    let scale = zoom.max(0.1);
    let vx = (sx - vp_rect.x) / scale;
    let vy = (sy - vp_rect.y) / scale;
    let main_offsets = ScrollAxes {
        x: elem_scroll_x,
        y: elem_scroll_y,
    };
    let (mut cx, mut cy) = layout.viewport_point_to_node_offset(
        top_frame,
        vx,
        vy,
        scroll_x / scale,
        scroll_y / scale,
        Some(&main_offsets),
    )?;
    let mut cur_child = frames.children.get(&top_frame)?;
    for &(_, nested_live_frame) in chain.iter().skip(1) {
        let (&dst_f, _) = cur_child
            .mirror_to_live
            .iter()
            .find(|(_, l)| **l == nested_live_frame)?;
        let cz = cur_child.tab.zoom.max(0.1);
        let c_offsets = ScrollAxes {
            x: &cur_child.tab.elem_scroll_x,
            y: &cur_child.tab.elem_scroll_y,
        };
        (cx, cy) = cur_child.tab.layout.as_ref()?.viewport_point_to_node_offset(
            dst_f,
            cx,
            cy,
            cur_child.tab.scroll_x / cz,
            cur_child.tab.scroll_y / cz,
            Some(&c_offsets),
        )?;
        cur_child = cur_child.tab.frames.children.get(&dst_f)?;
    }
    let (&mirror_node, _) = cur_child
        .mirror_to_live
        .iter()
        .find(|(_, l)| **l == live_node)?;
    let leaf_layout = cur_child.tab.layout.as_ref()?;
    let lz = cur_child.tab.zoom.max(0.1);
    let l_offsets = ScrollAxes {
        x: &cur_child.tab.elem_scroll_x,
        y: &cur_child.tab.elem_scroll_y,
    };
    let leaf_vp = Rect {
        x: 0.0,
        y: 0.0,
        width: leaf_layout.viewport_width * lz,
        height: leaf_layout.viewport_height * lz,
    };
    range_hit_at_point(
        leaf_layout,
        mirror_node,
        el,
        leaf_vp,
        cx * lz,
        cy * lz,
        cur_child.tab.scroll_x,
        cur_child.tab.scroll_y,
        cur_child.tab.zoom,
        Some(&l_offsets),
    )
}

fn sync_mirror_active_recursive(active: Option<(u16, NodeId)>, child: &mut Child) -> bool {
    let mut changed = false;
    let target_active = active.and_then(|(realm, live_id)| {
        (child.mirror_realm == realm).then(|| {
            child
                .mirror_to_live
                .iter()
                .find_map(|(&m, &l)| (l == live_id).then_some(m))
        })?
    });
    if child.tab.interaction.active != target_active {
        child.tab.interaction.active = target_active;
        child.tab.needs_style_and_layout = true;
        child.tab.needs_repaint = true;
        changed = true;
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() && sync_mirror_active_recursive(active, nested) {
            child.tab.needs_repaint = true;
            changed = true;
        }
    }
    changed
}

fn resolve_live_anchor(doc: &Document, start: NodeId) -> Option<(NodeId, String)> {
    let mut cur = Some(start);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if let Some(el) = doc.as_element(id)
            && el.tag_name == "a"
            && let Some(href) = el.get_attr("href").or_else(|| el.get_attr("xlink:href"))
        {
            return Some((id, href.to_owned()));
        }
        hops += 1;
        if hops > doc.nodes.len() {
            break;
        }
        cur = doc
            .assigned_slot(id)
            .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(id).map(|s| s.host));
    }
    None
}

fn clear_mirror_hover_recursive(child: &mut Child) {
    if !child.tab.interaction.hovered.is_empty() {
        child.tab.interaction.hovered.clear();
        child.tab.needs_style_and_layout = true;
        child.tab.needs_repaint = true;
    }
    for nested in child.tab.frames.children.values_mut() {
        if nested.is_visual_mirror() {
            clear_mirror_hover_recursive(nested);
        }
    }
}

fn resolve_live_pointer_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.as_element(node).is_some() {
        return Some(node);
    }
    let mut cur = doc.nodes.get(node.0).and_then(|n| n.parent);
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            return Some(id);
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    doc.child_ids(node).find(|&c| doc.as_element(c).is_some())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn mirror_select_popup_anchor_parts(
    js: &JsRuntime,
    layout: &LayoutTree,
    frames: &Host,
    elem_scroll_x: &HashMap<NodeId, f32>,
    elem_scroll_y: &HashMap<NodeId, f32>,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    realm: u16,
    live_node: NodeId,
    vp_rect: Rect,
) -> Option<Rect> {
    let mut chain = Vec::new();
    let mut cur = realm;
    for _ in 0..=16 {
        if cur == 0 {
            break;
        }
        let frame = js.realm_frame_node(cur)?;
        chain.push((cur, frame));
        match js.realm_parent(cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    chain.reverse();
    let &(_, top_frame) = chain.first()?;
    let scale = zoom.max(0.1);
    let main_offsets = ScrollAxes {
        x: elem_scroll_x,
        y: elem_scroll_y,
    };
    let top_box = layout.node_border_box_in_viewport(
        top_frame,
        scroll_x / scale,
        scroll_y / scale,
        Some(&main_offsets),
    )?;
    let (mut ox, mut oy) = (top_box.x, top_box.y);
    let mut cur_child = frames.children.get(&top_frame)?;
    for &(_, nested_live_frame) in chain.iter().skip(1) {
        let (&dst_f, _) = cur_child
            .mirror_to_live
            .iter()
            .find(|(_, l)| **l == nested_live_frame)?;
        let cz = cur_child.tab.zoom.max(0.1);
        let c_offsets = ScrollAxes {
            x: &cur_child.tab.elem_scroll_x,
            y: &cur_child.tab.elem_scroll_y,
        };
        let nested_box = cur_child.tab.layout.as_ref()?.node_border_box_in_viewport(
            dst_f,
            cur_child.tab.scroll_x / cz,
            cur_child.tab.scroll_y / cz,
            Some(&c_offsets),
        )?;
        ox += nested_box.x;
        oy += nested_box.y;
        cur_child = cur_child.tab.frames.children.get(&dst_f)?;
    }
    let (&mirror_node, _) = cur_child
        .mirror_to_live
        .iter()
        .find(|(_, l)| **l == live_node)?;
    let lz = cur_child.tab.zoom.max(0.1);
    let l_offsets = ScrollAxes {
        x: &cur_child.tab.elem_scroll_x,
        y: &cur_child.tab.elem_scroll_y,
    };
    let leaf_box = cur_child.tab.layout.as_ref()?.node_border_box_in_viewport(
        mirror_node,
        cur_child.tab.scroll_x / lz,
        cur_child.tab.scroll_y / lz,
        Some(&l_offsets),
    )?;
    Some(Rect {
        x: vp_rect.x + (ox + leaf_box.x) * scale,
        y: vp_rect.y + (oy + leaf_box.y) * scale,
        width: leaf_box.width * scale,
        height: leaf_box.height * scale,
    })
}

fn scroll_mirror_chain(
    child: &mut Child,
    remaining: &[(u16, NodeId)],
    key: Key,
    mods: Modifiers,
) -> bool {
    if let Some(&(_, nested_live_frame)) = remaining.first() {
        let dst_f = child
            .mirror_to_live
            .iter()
            .find_map(|(&m, &l)| (l == nested_live_frame).then_some(m));
        if let Some(dst_f) = dst_f
            && let Some(next) = child.tab.frames.children.get_mut(&dst_f)
            && scroll_mirror_chain(next, &remaining[1..], key, mods)
        {
            child.tab.needs_repaint = true;
            return true;
        }
        return false;
    }
    let zoom = child.tab.zoom.max(0.1);
    let vp_w = if child.tab.viewport_w > 0.0 {
        child.tab.viewport_w
    } else {
        child
            .tab
            .layout
            .as_ref()
            .map_or(300.0 * zoom, |l| l.viewport_width * zoom)
    };
    let vp_h = if child.tab.viewport_h > 0.0 {
        child.tab.viewport_h
    } else {
        child
            .tab
            .layout
            .as_ref()
            .map_or(150.0 * zoom, |l| l.viewport_height * zoom)
    };
    let (dx, dy) = match key {
        Key::Down => (0.0, 56.0),
        Key::Up => (0.0, -56.0),
        Key::Right => (56.0, 0.0),
        Key::Left => (-56.0, 0.0),
        Key::PageDown => (0.0, vp_h * 0.85),
        Key::PageUp => (0.0, -vp_h * 0.85),
        Key::Space => (0.0, (if mods.shift { -1.0 } else { 1.0 }) * vp_h * 0.85),
        Key::Home => (0.0, -1.0e8),
        Key::End => (0.0, 1.0e8),
        _ => return false,
    };
    let vp = Rect {
        x: 0.0,
        y: 0.0,
        width: vp_w,
        height: vp_h,
    };
    child.tab.scroll_at_local(
        vp,
        vp_w * 0.5,
        vp_h * 0.5,
        dx,
        dy,
        Modifiers::default(),
        false,
    ) == ScrollOutcome::Moved
}

fn resolve_live_focus_target(js: &JsRuntime, start: NodeId) -> Option<NodeId> {
    let doc = &js.doc;
    let editing_host = ferrum_js::content_editable::editing_host(js, start)
        .or_else(|| ferrum_js::content_editable::enclosing_editing_host(js, start));
    let mut cur = Some(start);
    while let Some(id) = cur {
        if editing_host == Some(id) {
            // Inside an editing host the host wins over wrapper ancestors with
            // tabindex (and its own tabindex): clicking editable content or a
            // non-editable island must focus the editing host, not the wrapper.
            return Some(id);
        }
        if let Some(el) = doc.as_element(id) {
            let focusable = matches!(
                el.tag_name.as_str(),
                "input" | "textarea" | "button" | "select" | "summary"
            ) || (el.tag_name == "a" && el.get_attr("href").is_some())
                || el.get_attr("tabindex").is_some();
            if focusable && !ferrum_js::forms::disabled(doc, id) {
                return Some(id);
            }
            if el.tag_name == "label" {
                let target = if let Some(for_id) = el.get_attr("for") {
                    let tree_root = doc.tree_root(id);
                    if matches!(doc.nodes[tree_root.0].kind, ferrum_html::NodeKind::Document)
                        || doc.shadow(tree_root).is_some()
                    {
                        let scope = if tree_root == doc.root() {
                            doc.root()
                        } else {
                            tree_root
                        };
                        doc.descendant_ids(scope).find(|&nid| {
                            doc.as_element(nid)
                                .and_then(|e| e.get_attr("id"))
                                == Some(for_id)
                        })
                    } else {
                        None
                    }
                } else {
                    doc.descendant_ids(id).find(|&nid| {
                        doc.as_element(nid).is_some_and(|e| {
                            matches!(e.tag_name.as_str(), "input" | "textarea" | "select" | "button")
                        })
                    })
                };
                if let Some(t) = target
                    && !ferrum_js::forms::disabled(doc, t)
                {
                    return Some(t);
                }
            }
        }
        // Activation/focus targets follow the composed tree: a slotted node
        // reaches the shadow-tree wrapper, and a shadow node reaches its host.
        cur = doc
            .assigned_slot(id)
            .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(id).map(|s| s.host));
    }
    editing_host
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

#[cfg(test)]
mod resource_cache_scope_tests {
    use super::*;

    fn seed_scope(scope: u64, url: &str) {
        let body = b"scope-image";
        let digest = crate::resource_cache::content_digest(body);
        let image = ferrum_image::ImageResource::from(ferrum_image::RgbaImage::new(1, 1));
        crate::resource_cache::store_image(
            scope,
            crate::resource_cache::scope_generation(scope),
            url,
            crate::resource_cache::variant_tag(&digest, body.len()),
            digest,
            body.len(),
            &image,
        );
    }

    fn settle(tab: &mut Tab, storage: &mut BrowserStorage, expected: usize) {
        for _ in 0..20 {
            tab.tick(storage);
            if !tab.is_loading() && tab.frames.children.len() == expected {
                break;
            }
        }
    }

    #[test]
    fn sandboxed_frame_gets_an_isolated_scope_but_same_origin_frame_shares_it() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let parent_scope = storage.resource_cache_scope();
        // about:blank parent: no top-level http(s) favicon/network request is
        // attempted in this unit test.
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url,
            r#"<!doctype html><body>
                <iframe id="sand" sandbox="" srcdoc="<p>sand</p>"></iframe>
                <iframe id="plain" srcdoc="<p>plain</p>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        settle(&mut tab, &mut storage, 2);
        assert_eq!(tab.frames.children.len(), 2);
        let sand_id = tab.doc().unwrap().get_element_by_id("sand").unwrap();
        let plain_id = tab.doc().unwrap().get_element_by_id("plain").unwrap();
        let sand = tab.frames.children.get(&sand_id).unwrap().tab.as_ref();
        let plain = tab.frames.children.get(&plain_id).unwrap().tab.as_ref();
        assert_eq!(plain.cache_scope(), parent_scope);
        assert_ne!(sand.cache_scope(), parent_scope);
        assert_eq!(sand.cache_scope() >> 63, 1);
        crate::resource_cache::clear_scope(sand.cache_scope());
    }

    #[test]
    fn removing_an_opaque_iframe_clears_its_ephemeral_scope() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url.clone(),
            r#"<!doctype html><body>
                <iframe id="sand" sandbox="" srcdoc="<p>sand</p>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        settle(&mut tab, &mut storage, 1);
        let sand_id = tab.doc().unwrap().get_element_by_id("sand").unwrap();
        let sand_scope = tab.frames.children.get(&sand_id).unwrap().tab.cache_scope();
        assert_ne!(sand_scope, storage.resource_cache_scope());
        seed_scope(sand_scope, "https://ephemeral.example/x.png");
        assert_eq!(crate::resource_cache::stats_for_scope(sand_scope).entries, 1);
        // Detach the iframe from the DOM: the next frame scan retires the
        // child and must release its ephemeral scope.
        tab.js.as_mut().unwrap().doc.detach(sand_id);
        settle(&mut tab, &mut storage, 0);
        assert!(tab.frames.children.is_empty());
        assert_eq!(
            crate::resource_cache::stats_for_scope(sand_scope).entries,
            0,
            "a retired opaque iframe must not leave its ephemeral cache behind"
        );
    }

    #[test]
    fn navigation_reset_clears_ephemeral_child_scopes_but_keeps_profile_scope() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let parent_scope = storage.resource_cache_scope();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url.clone(),
            r#"<!doctype html><body>
                <iframe id="sand" sandbox="" srcdoc="<p>sand</p>"></iframe>
                <iframe id="plain" srcdoc="<p>plain</p>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        settle(&mut tab, &mut storage, 2);
        let sand_id = tab.doc().unwrap().get_element_by_id("sand").unwrap();
        let sand_scope = tab.frames.children.get(&sand_id).unwrap().tab.cache_scope();
        seed_scope(sand_scope, "https://ephemeral.example/x.png");
        seed_scope(parent_scope, "https://profile.example/x.png");
        tab.frames.reset(parent_scope);
        assert!(tab.frames.children.is_empty());
        assert_eq!(
            crate::resource_cache::stats_for_scope(sand_scope).entries,
            0,
            "frame reset releases embedded ephemeral scopes"
        );
        assert_eq!(
            crate::resource_cache::stats_for_scope(parent_scope).entries,
            1,
            "the parent profile scope survives a frame reset"
        );
        crate::resource_cache::clear_scope(parent_scope);
    }

    #[test]
    fn collecting_tab_cache_scopes_walks_nested_children() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let parent_scope = storage.resource_cache_scope();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url.clone(),
            r#"<!doctype html><body>
                <iframe id="sand" sandbox="" srcdoc="<iframe id='inner' srcdoc='<p>nested</p>'></iframe>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        settle(&mut tab, &mut storage, 1);
        let sand_id = tab.doc().unwrap().get_element_by_id("sand").unwrap();
        let sand_child = tab.frames.children.get_mut(&sand_id).unwrap();
        let sand_scope = sand_child.tab.cache_scope();
        let nested_scope = wait_for_nested_child_scope(&mut sand_child.tab, &mut storage);
        // An opaque frame's own child is opaque too and gets its own
        // ephemeral scope; neither is the profile scope.
        assert_ne!(nested_scope, sand_scope);
        assert_ne!(nested_scope, parent_scope);
        assert_ne!(sand_scope, parent_scope);
        let mut scopes = Vec::new();
        tab.collect_cache_scopes(&mut scopes);
        assert!(scopes.contains(&parent_scope));
        assert!(scopes.contains(&sand_scope));
        assert!(
            scopes.contains(&nested_scope),
            "collect_cache_scopes must walk nested frame children"
        );
        assert!(
            scopes
                .iter()
                .all(|&s| s == parent_scope || s == sand_scope || s == nested_scope)
        );
        // Closing the window (shutdown/close_tab path) releases every
        // ephemeral scope collected from the tab tree, while the profile
        // scope is handled separately.
        seed_scope(sand_scope, "https://ephemeral.example/tree.png");
        seed_scope(nested_scope, "https://ephemeral.example/nested.png");
        crate::resource_cache::release_ephemeral_scopes(&scopes, &[parent_scope]);
        assert_eq!(
            crate::resource_cache::stats_for_scope(sand_scope).entries,
            0,
            "ephemeral scopes collected from the tab tree are released on shutdown"
        );
        assert_eq!(
            crate::resource_cache::stats_for_scope(nested_scope).entries,
            0,
            "nested ephemeral scopes are released on shutdown too"
        );
        crate::resource_cache::clear_scope(parent_scope);
    }

    fn wait_for_nested_child_scope(tab: &mut Tab, storage: &mut BrowserStorage) -> u64 {
        for _ in 0..20 {
            tab.tick(storage);
            if let Some(child) = tab.frames.children.values().next() {
                return child.tab.cache_scope();
            }
        }
        tab.cache_scope()
    }
}

/// Propagates `allow` denials from an intermediate in-heap iframe ancestor
/// chain into the parent permissions policy used to embed a child Tab. Only
/// denials propagate; clipboard API stays top-level-only regardless.
fn deny_in_heap_feature_restrictions(
    parent_permissions: &mut ferrum_js::fullscreen::PermissionsPolicy,
    js: Option<&JsRuntime>,
    parent_realm: u16,
) {
    if parent_realm == 0 {
        return;
    }
    let Some(js) = js else {
        return;
    };
    for feature in ["fullscreen", "clipboard-read", "clipboard-write"] {
        if !js.realm_allows_feature(parent_realm, feature) {
            parent_permissions.deny_feature(feature);
        }
    }
}

#[cfg(test)]
mod clipboard_policy_tests {
    use super::*;
    use ferrum_platform::ipc::{Peer, Service};

    #[test]
    fn nested_in_heap_allow_denial_propagates_to_child_policy() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body>
                <iframe id="outer" allow="clipboard-read 'none'; clipboard-write 'none'"></iframe>
                </body>"#,
            ),
            Url::parse("https://example.test/parent.html").unwrap(),
            HttpClient::new(),
        );
        rt.connect_initial_blank_iframes();
        let outer = rt.doc.get_element_by_id("outer").unwrap();
        let outer_realm = rt.realm_for_frame(outer).expect("outer iframe realm");
        rt.eval_script(
            r#"
            const outer = document.getElementById('outer');
            const doc = outer.contentDocument;
            const f = doc.createElement('iframe');
            f.id = 'inner';
            f.setAttribute('allow', 'clipboard-read; clipboard-write');
            f.setAttribute('srcdoc', '<!doctype html><p>inner</p>');
            doc.body.appendChild(f);
            "#,
        )
        .unwrap();
        let inner = {
            let root = rt.realm_doc_root(outer_realm).unwrap();
            rt.doc
                .descendant_ids(root)
                .find(|&n| rt.doc.get_attribute(n, "id").as_deref() == Some("inner"))
                .expect("nested iframe node")
        };
        let inner_realm = rt.realm_for_frame(inner).expect("nested in-heap realm");
        assert_ne!(inner_realm, outer_realm);
        assert!(!rt.realm_allows_feature(inner_realm, "clipboard-read"));
        assert!(!rt.realm_allows_feature(inner_realm, "clipboard-write"));
        assert!(rt.realm_allows_feature(inner_realm, "fullscreen"));

        let mut parent = ferrum_js::fullscreen::PermissionsPolicy::default();
        deny_in_heap_feature_restrictions(&mut parent, Some(&rt), outer_realm);
        assert!(!parent.allows_self("clipboard-read", "https://example.test"));
        assert!(!parent.allows_self("clipboard-write", "https://example.test"));
        assert!(parent.allows_self("fullscreen", "https://example.test"));
        // A permissive container grant on the embedded child must not restore
        // a feature denied by an intermediate in-heap `allow` attribute.
        let child = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &parent,
            "https://example.test",
            Some("clipboard-read *; clipboard-write *"),
            false,
            None,
            "https://example.test",
            false,
        );
        assert!(!child.allows_self("clipboard-read", "https://example.test"));
        assert!(!child.allows_self("clipboard-write", "https://example.test"));
        // Source::Blank and srcdoc children without a container allow attribute
        // still inherit the intermediate denial (same policy branch as embed).
        let blank_child = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &parent,
            "https://example.test",
            None,
            false,
            None,
            "https://example.test",
            false,
        );
        assert!(!blank_child.allows_self("clipboard-read", "https://example.test"));
        assert!(!blank_child.allows_self("clipboard-write", "https://example.test"));
        // Control: allowed parent + explicit container allow grants read.
        let allowed = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &ferrum_js::fullscreen::PermissionsPolicy::default(),
            "https://example.test",
            Some("clipboard-read *"),
            false,
            None,
            "https://example.test",
            false,
        );
        assert!(allowed.allows_self("clipboard-read", "https://example.test"));
        // Explicit container `'none'` denies even when the parent allows.
        let container_denied = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &ferrum_js::fullscreen::PermissionsPolicy::default(),
            "https://example.test",
            Some("clipboard-read 'none'"),
            false,
            None,
            "https://example.test",
            false,
        );
        assert!(!container_denied.allows_self("clipboard-read", "https://example.test"));
    }

    #[test]
    fn intermediate_in_heap_fullscreen_denial_propagates_to_child_policy() {
        let mut rt = JsRuntime::new(
            ferrum_html::parse_html(
                r#"<!doctype html><body>
                <iframe id="outer" allow="fullscreen 'none'"></iframe>
                </body>"#,
            ),
            Url::parse("https://example.test/parent.html").unwrap(),
            HttpClient::new(),
        );
        rt.connect_initial_blank_iframes();
        let outer = rt.doc.get_element_by_id("outer").unwrap();
        let outer_realm = rt.realm_for_frame(outer).expect("outer iframe realm");
        assert!(!rt.realm_allows_fullscreen(outer_realm));
        rt.eval_script(
            r#"
            const outer = document.getElementById('outer');
            const doc = outer.contentDocument;
            const f = doc.createElement('iframe');
            f.id = 'inner';
            f.setAttribute('allow', 'fullscreen *');
            f.setAttribute('srcdoc', '<!doctype html><p>inner</p>');
            doc.body.appendChild(f);
            "#,
        )
        .unwrap();
        let inner = {
            let root = rt.realm_doc_root(outer_realm).unwrap();
            rt.doc
                .descendant_ids(root)
                .find(|&n| rt.doc.get_attribute(n, "id").as_deref() == Some("inner"))
                .expect("nested iframe node")
        };
        let inner_realm = rt.realm_for_frame(inner).expect("nested in-heap realm");
        assert_ne!(inner_realm, outer_realm);
        assert!(!rt.realm_allows_fullscreen(outer_realm));
        assert!(!rt.realm_allows_fullscreen(inner_realm));
        assert!(!rt.realm_allows_feature(inner_realm, "fullscreen"));
        assert!(rt.realm_allows_feature(inner_realm, "clipboard-read"));

        let mut parent = ferrum_js::fullscreen::PermissionsPolicy::default();
        deny_in_heap_feature_restrictions(&mut parent, Some(&rt), inner_realm);
        assert!(!parent.allows_self("fullscreen", "https://example.test"));
        // A permissive container grant on the embedded child Tab must not
        // restore fullscreen denied by the intermediate in-heap `allow`.
        let child = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &parent,
            "https://example.test",
            Some("fullscreen *"),
            true,
            None,
            "https://example.test",
            false,
        );
        assert!(!child.allows_self("fullscreen", "https://example.test"));
        // Control: without the intermediate denial a permissive allow and
        // `allowfullscreen` do permit fullscreen.
        let allowed = ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
            &ferrum_js::fullscreen::PermissionsPolicy::default(),
            "https://example.test",
            Some("fullscreen *"),
            true,
            None,
            "https://example.test",
            false,
        );
        assert!(allowed.allows_self("fullscreen", "https://example.test"));
    }

    #[test]
    fn iframe_clipboard_api_fails_closed_in_host_managed_child_tab() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/parent.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url,
            r#"<!doctype html><body>
                <iframe id="child" allow="clipboard-read; clipboard-write" srcdoc="<!doctype html><body><input id='field' value='abcdef'></body>"></iframe>
            </body>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        let child = tab.doc().unwrap().get_element_by_id("child").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            tab.tick(&mut storage);
            if !tab.is_loading() && tab.embedded_tabs().count() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(tab.embedded_tabs().count(), 1);
        let entry = tab.frames.children.get_mut(&child).expect("child tab");
        let child_tab = &mut *entry.tab;
        assert!(child_tab
            .permissions_policy
            .allows_self("clipboard-read", "https://example.test"));
        assert!(child_tab
            .permissions_policy
            .allows_self("clipboard-write", "https://example.test"));
        let cjs = child_tab.js.as_mut().expect("child runtime");
        // Give the child a working renderer peer so only the iframe gate can
        // refuse; any clipboard IPC attempt would panic.
        let mut client = HttpClient::for_renderer(Peer::new(|kind, _| {
            assert!(matches!(kind, Service::Clipboard));
            panic!("iframe clipboard API must not call the clipboard IPC")
        }));
        client.renderer.as_mut().unwrap().document = 71;
        cjs.http_client.renderer = client.renderer.take();
        // Simulate transient user activation inside the frame; even then the
        // page-visible clipboard commands and navigator.clipboard fail closed.
        cjs.note_user_input();
        let out = cjs
            .eval_script(
                r#"
                const field = document.getElementById('field');
                field.focus();
                field.setSelectionRange(0, 2);
                document.execCommand('copy') + '|' + document.execCommand('cut') + '|' + document.execCommand('paste');
                "#,
            )
            .unwrap();
        assert_eq!(cjs.val_to_string(&out), "false|false|false");
        let _ = cjs
            .eval_script(
                "window.st='pending'; navigator.clipboard.readText().then(() => window.st='ok', e => window.st=e.name);",
            )
            .unwrap();
        let st = cjs.eval_script("window.st").unwrap();
        assert_eq!(cjs.val_to_string(&st), "NotAllowedError");
    }
}
