//! In-heap same-origin ECMAScript Realms for connected blank and `srcdoc` iframes.
//!
//! Each realm owns a fresh `Window` global object, global lexical environment,
//! ECMAScript intrinsics (`Object`, `Array`, `Function`, `Error`, `Promise`,
//! `TypedArray`, `RegExp`, `Map`, `Set`, ...), Web IDL interface prototypes
//! (`Document`, `Element`, `Response`, `Blob`, `Event`, `DOMException`, ...),
//! `Document`, `Location`, `Navigator`, `Performance`, `History`, `Storage`,
//! and `TrustedTypes` factory, all sharing the single VM heap.
//!
//! GC & memory safety:
//! - Active (connected) child realms are GC roots.
//! - Detached child realms are NOT top-level GC roots; they are traced lazily
//!   only if at least one live object on the heap belongs to that realm
//!   (`obj.realm == r`) or an active body-stream consumer targets that realm.
//! - Unmarked detached realms are swept and their `RealmId` slots recycled.

use crate::{
    JsRuntime, JsVal, ObjId,
    frames::FrameNav,
    value::{EnvId, FxHashMap, JsString, fx_hash_map},
    web_apis::{
        DomEventInit, create_blank_html_subdoc, dispatch_dom_event, wrap_dom_node,
    },
};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_net::{CspPolicy, HttpRequest, ResourceKind, Url};
use std::collections::{HashMap, HashSet, VecDeque};

pub(crate) type RealmId = u16;

/// Maximum nested in-heap iframe depth (total depth including any outer child Tab).
pub const MAX_REALM_DEPTH: u8 = 8;

/// Maximum number of simultaneously active in-heap child realms per runtime.
pub const MAX_ACTIVE_REALMS: usize = 32;

const MAX_IN_HEAP_MESSAGES: usize = 128;

/// Swapped-out intrinsic and per-realm singleton state for an inactive realm.
pub(crate) struct RealmIntrinsics {
    pub global_obj: ObjId,
    pub global_env: EnvId,
    pub object_proto: ObjId,
    pub function_proto: ObjId,
    pub array_proto: ObjId,
    pub string_proto: ObjId,
    pub number_proto: ObjId,
    pub bigint_proto: ObjId,
    pub promise_proto: ObjId,
    pub promise_ctor: ObjId,
    pub error_prototypes: [ObjId; 12],
    pub typed_array_proto: ObjId,
    pub dataview_proto: ObjId,
    pub map_proto: ObjId,
    pub set_proto: ObjId,
    pub dom_proto: ObjId,
    pub dom_interfaces: FxHashMap<&'static str, ObjId>,
    pub canvas2d_proto: ObjId,
    pub webgl_proto: ObjId,
    pub location: ObjId,
    pub boolean_proto: ObjId,
    pub regexp_ctor: ObjId,
    pub regexp_proto: ObjId,
    pub regexp_exec: ObjId,
    pub regexp_iterator: ObjId,
    pub symbol_proto: ObjId,
    pub string_iterator_proto: ObjId,
    pub array_iterator_proto: ObjId,
    pub array_next: ObjId,
    pub array_values: ObjId,
    pub visual_viewport: Option<ObjId>,
    pub navigator_languages_obj: Option<ObjId>,
    pub viewport_size: (f32, f32),
    pub scroll_pos: (f32, f32),
    pub pending_scroll: Option<(f32, f32)>,
    pub document_base_url: Url,
    pub csp: Option<CspPolicy>,
    pub streams_sizes: Option<(ObjId, ObjId)>,
    pub trusted_factory: Option<ObjId>,
    pub trusted_default: Option<ObjId>,
    pub trusted_empty: [Option<ObjId>; 2],
    pub trusted_names: HashSet<JsString>,
    pub indexed_factory: Option<ObjId>,
    pub indexed_buckets_handles: [Option<ObjId>; 3],
    pub indexed_cache_global: Option<ObjId>,
    pub storage_objects: Option<[ObjId; 2]>,
    pub history: crate::history::Session,
    pub custom_registry: crate::components::RealmRegistry,
    pub animations_timeline: Option<ObjId>,
    pub queries_orientation: Option<ObjId>,
    pub queries_landscape: Option<bool>,
    pub timeline: crate::performance::Timeline,
    pub web_faces: HashMap<String, Vec<ferrum_render::text::WebFace>>,
}

impl RealmIntrinsics {
    pub(crate) fn empty(
        document_base_url: Url,
        viewport_size: (f32, f32),
        csp: Option<CspPolicy>,
    ) -> Self {
        let z = ObjId::new(0);
        Self {
            global_obj: z,
            global_env: EnvId(0),
            object_proto: z,
            function_proto: z,
            array_proto: z,
            string_proto: z,
            number_proto: z,
            bigint_proto: z,
            promise_proto: z,
            promise_ctor: z,
            error_prototypes: [z; 12],
            typed_array_proto: z,
            dataview_proto: z,
            map_proto: z,
            set_proto: z,
            dom_proto: z,
            dom_interfaces: fx_hash_map(),
            canvas2d_proto: z,
            webgl_proto: z,
            location: z,
            boolean_proto: z,
            regexp_ctor: z,
            regexp_proto: z,
            regexp_exec: z,
            regexp_iterator: z,
            symbol_proto: z,
            string_iterator_proto: z,
            array_iterator_proto: z,
            array_next: z,
            array_values: z,
            visual_viewport: None,
            navigator_languages_obj: None,
            viewport_size,
            scroll_pos: (0.0, 0.0),
            pending_scroll: None,
            document_base_url,
            csp,
            streams_sizes: None,
            trusted_factory: None,
            trusted_default: None,
            trusted_empty: [None; 2],
            trusted_names: HashSet::new(),
            indexed_factory: None,
            indexed_buckets_handles: [None; 3],
            indexed_cache_global: None,
            storage_objects: None,
            history: Default::default(),
            custom_registry: Default::default(),
            animations_timeline: None,
            queries_orientation: None,
            queries_landscape: None,
            timeline: Default::default(),
            web_faces: HashMap::new(),
        }
    }

    pub(crate) fn trace(
        &self,
        mut mark_obj: impl FnMut(ObjId),
        mut mark_env: impl FnMut(EnvId),
    ) {
        for id in [
            self.global_obj,
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.boolean_proto,
            self.regexp_ctor,
            self.regexp_proto,
            self.regexp_exec,
            self.regexp_iterator,
            self.symbol_proto,
            self.string_iterator_proto,
            self.array_iterator_proto,
            self.array_next,
            self.array_values,
            self.location,
            self.number_proto,
            self.bigint_proto,
            self.promise_proto,
            self.promise_ctor,
            self.typed_array_proto,
            self.dataview_proto,
            self.map_proto,
            self.set_proto,
            self.dom_proto,
            self.canvas2d_proto,
            self.webgl_proto,
        ] {
            if id.0 != 0 {
                mark_obj(id);
            }
        }
        for &id in &self.error_prototypes {
            if id.0 != 0 {
                mark_obj(id);
            }
        }
        for &id in self.dom_interfaces.values() {
            if id.0 != 0 {
                mark_obj(id);
            }
        }
        for id in [
            self.visual_viewport,
            self.navigator_languages_obj,
            self.trusted_factory,
            self.trusted_default,
            self.trusted_empty[0],
            self.trusted_empty[1],
            self.indexed_factory,
            self.indexed_buckets_handles[0],
            self.indexed_buckets_handles[1],
            self.indexed_buckets_handles[2],
            self.indexed_cache_global,
            self.history.object,
            self.animations_timeline,
            self.queries_orientation,
        ]
        .into_iter()
        .flatten()
        {
            mark_obj(id);
        }
        for id in self.timeline.roots().chain(self.custom_registry.roots()) {
            mark_obj(id);
        }
        if let Some((a, b)) = self.streams_sizes {
            mark_obj(a);
            mark_obj(b);
        }
        if let Some([a, b]) = self.storage_objects {
            mark_obj(a);
            mark_obj(b);
        }
        mark_env(self.global_env);
    }
}

pub(crate) enum ChildParserScript {
    Inline(NodeId),
    External(NodeId),
    Module(NodeId),
    WaitForStyles(Vec<NodeId>),
}

/// Recursive visual-mirror snapshot of an active in-heap child document,
/// retaining exact `mirror_node -> live_node` mappings, copied canvas surfaces,
/// nested in-heap mirror subtrees, and nested host-backed iframe slot pairs.
pub struct MirrorDoc {
    pub realm: u16,
    pub doc_gen: u64,
    pub doc: Document,
    pub base_url: Url,
    pub csp: Option<CspPolicy>,
    pub focused: Option<NodeId>,
    pub scroll_pos: (f32, f32),
    pub elem_scroll_x: HashMap<NodeId, f32>,
    pub elem_scroll_y: HashMap<NodeId, f32>,
    pub animations: Vec<crate::animations::MirroredAnimation>,
    pub mirror_to_live: HashMap<NodeId, NodeId>,
    pub nested_mirrors: Vec<(NodeId, NodeId, MirrorDoc)>,
    pub remote_slots: Vec<(NodeId, NodeId)>,
}

/// Host-backed (non-in-heap) `<iframe>` descendant embedded inside an active
/// in-heap child realm, with effective inherited sandbox/base-URL/CSP policy.
pub struct InHeapRemoteFrame {
    pub frame: NodeId,
    pub parent_realm: u16,
    pub base_url: Url,
    pub csp: Option<CspPolicy>,
    pub depth: u8,
    pub scripts_allowed: bool,
    pub opaque: bool,
    pub no_forms: bool,
    pub root_in_heap_frame: NodeId,
}

/// Metadata always readable for a realm even while it is currently active.
pub(crate) struct RealmMeta {
    pub global_obj: ObjId,
    pub global_env: EnvId,
    pub location: ObjId,
    pub document_root: NodeId,
    pub document_obj: ObjId,
    pub frame_node: Option<NodeId>,
    pub parent_realm: Option<RealmId>,
    pub depth: u8,
    pub generation: u64,
    pub active: bool,
    pub scripts_allowed: bool,
    pub dcl_completed: bool,
    pub load_completed: bool,
    pub initial_doc_gen: u64,
    pub viewport_size: (f32, f32),
    pub content_size: (f32, f32),
    pub layout_version: Option<u64>,
    pub layout_nodes: Vec<NodeId>,
    pub layout_tree: Option<std::rc::Rc<ferrum_layout::LayoutTree>>,
    pub live_to_mirror: HashMap<NodeId, NodeId>,
    pub mirror_to_live: HashMap<NodeId, NodeId>,
    pub mirror_doc: Option<std::rc::Rc<Document>>,
    pub mirror_styles: Option<std::rc::Rc<HashMap<NodeId, ferrum_css::ComputedStyle>>>,
    pub mirror_svg_sprites: Option<std::rc::Rc<ferrum_image::svg::SvgSprites>>,
    pub external_stylesheets: Vec<(usize, std::rc::Rc<ferrum_css::Stylesheet>)>,
    pub doc_url: String,
    pub pending_parser_scripts: VecDeque<ChildParserScript>,
    pub written_insert_pos: usize,
    pub awaiting_script: Option<NodeId>,
    pub executing_awaited_script: bool,
    pub pending_async_scripts: HashSet<NodeId>,
    pub pending_remote_frames: HashSet<NodeId>,
    pub pending_in_heap_children: HashSet<NodeId>,
    pub awaiting_mirror_resources: bool,
    pub mirror_resources_checked: bool,
    pub awaiting_mirror_styles: bool,
    pub mirror_styles_settled: bool,
    pub style_barrier_gen: u64,
    pub settled_mirror_styles: HashSet<NodeId>,
    /// Registered on connection, drained once after synchronous scripts.
    pub autofocus_candidates: Option<HashSet<NodeId>>,
    pub fired_mirror_links: HashMap<NodeId, String>,
    pub defer_finish_frame: Option<(NodeId, RealmId)>,
}

pub(crate) struct RealmSlot {
    pub meta: RealmMeta,
    /// `None` while this realm is currently active on `JsRuntime`.
    pub saved: Option<Box<RealmIntrinsics>>,
}

enum PendingNav {
    BlankLoad,
    ResetToBlank(String),
    Srcdoc(String),
}

pub(crate) struct InHeapMessage {
    pub from_realm: RealmId,
    pub to_realm: RealmId,
    pub data: crate::structured::Snapshot,
    pub ports: Vec<crate::channels::TransferredPort>,
    pub origin: String,
    pub destination: crate::frames::TargetOrigin,
}

pub(crate) struct RealmTable {
    pub current: RealmId,
    pub caller: RealmId,
    slots: Vec<Option<RealmSlot>>,
    free_ids: Vec<RealmId>,
    by_frame: HashMap<NodeId, RealmId>,
    by_doc: HashMap<NodeId, RealmId>,
    global_by_obj: HashMap<ObjId, RealmId>,
    location_by_obj: HashMap<ObjId, RealmId>,
    pending_navs: VecDeque<(NodeId, u64, PendingNav)>,
    pending_nav_seq: HashMap<NodeId, u64>,
    next_nav_seq: u64,
    pending_messages: VecDeque<InHeapMessage>,
    pending_history: VecDeque<(RealmId, i32)>,
    pending_hashchanges: VecDeque<(RealmId, String, String)>,
    pending_resizes: VecDeque<RealmId>,
    active_child_count: usize,
    next_generation: u64,
}

impl Default for RealmTable {
    fn default() -> Self {
        Self {
            current: 0,
            caller: 0,
            slots: Vec::new(),
            free_ids: Vec::new(),
            by_frame: HashMap::new(),
            by_doc: HashMap::new(),
            global_by_obj: HashMap::new(),
            location_by_obj: HashMap::new(),
            pending_navs: VecDeque::new(),
            pending_nav_seq: HashMap::new(),
            next_nav_seq: 0,
            pending_messages: VecDeque::new(),
            pending_history: VecDeque::new(),
            pending_hashchanges: VecDeque::new(),
            pending_resizes: VecDeque::new(),
            active_child_count: 0,
            next_generation: 1,
        }
    }
}

impl RealmTable {
    pub(crate) fn pinned_nodes(&self, out: &mut HashSet<NodeId>) {
        for entry in self.slots.iter().flatten() {
            let meta = &entry.meta;
            out.insert(meta.document_root);
            if let Some(node) = meta.frame_node {
                out.insert(node);
            }
            out.extend(meta.layout_nodes.iter().copied());
            out.extend(meta.live_to_mirror.keys().copied());
            out.extend(meta.live_to_mirror.values().copied());
            out.extend(meta.mirror_to_live.keys().copied());
            out.extend(meta.mirror_to_live.values().copied());
            if let Some(node) = meta.awaiting_script {
                out.insert(node);
            }
            out.extend(meta.pending_async_scripts.iter().copied());
            out.extend(meta.pending_remote_frames.iter().copied());
            out.extend(meta.pending_in_heap_children.iter().copied());
            out.extend(meta.settled_mirror_styles.iter().copied());
            out.extend(meta.fired_mirror_links.keys().copied());
            if let Some((node, _)) = meta.defer_finish_frame {
                out.insert(node);
            }
            for script in &meta.pending_parser_scripts {
                match script {
                    ChildParserScript::Inline(node)
                    | ChildParserScript::External(node)
                    | ChildParserScript::Module(node) => {
                        out.insert(*node);
                    }
                    ChildParserScript::WaitForStyles(nodes) => out.extend(nodes.iter().copied()),
                }
            }
        }
        out.extend(self.by_frame.keys().copied());
        out.extend(self.by_doc.keys().copied());
        out.extend(self.pending_nav_seq.keys().copied());
        out.extend(self.pending_navs.iter().map(|(node, _, _)| *node));
    }

    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        for entry in self.slots.iter_mut().flatten() {
            let meta = &mut entry.meta;
            if meta.frame_node.is_some_and(|node| freed.contains(&node)) {
                meta.frame_node = None;
            }
            meta.layout_nodes.retain(|node| !freed.contains(node));
            meta.live_to_mirror
                .retain(|live, mirror| !freed.contains(live) && !freed.contains(mirror));
            meta.mirror_to_live
                .retain(|mirror, live| !freed.contains(mirror) && !freed.contains(live));
            if meta.awaiting_script.is_some_and(|node| freed.contains(&node)) {
                meta.awaiting_script = None;
            }
            meta.pending_async_scripts.retain(|node| !freed.contains(node));
            meta.pending_remote_frames.retain(|node| !freed.contains(node));
            meta.pending_in_heap_children.retain(|node| !freed.contains(node));
            meta.settled_mirror_styles.retain(|node| !freed.contains(node));
            meta.fired_mirror_links.retain(|node, _| !freed.contains(node));
            if meta
                .defer_finish_frame
                .is_some_and(|(node, _)| freed.contains(&node))
            {
                meta.defer_finish_frame = None;
            }
        }
        self.by_frame.retain(|node, _| !freed.contains(node));
        self.by_doc.retain(|node, _| !freed.contains(node));
        self.pending_nav_seq.retain(|node, _| !freed.contains(node));
        self.pending_navs.retain(|(node, _, _)| !freed.contains(node));
    }

    pub(crate) fn init_main(
        &mut self,
        global_obj: ObjId,
        global_env: EnvId,
        location: ObjId,
        document_root: NodeId,
        document_obj: ObjId,
    ) {
        self.current = 0;
        self.caller = 0;
        self.slots.clear();
        self.slots.push(Some(RealmSlot {
            meta: RealmMeta {
                global_obj,
                global_env,
                location,
                document_root,
                document_obj,
                frame_node: None,
                parent_realm: None,
                depth: 0,
                generation: 0,
                active: true,
                scripts_allowed: true,
                dcl_completed: true,
                load_completed: true,
                initial_doc_gen: 0,
                viewport_size: (1280.0, 720.0),
                content_size: (0.0, 0.0),
                layout_version: None,
                layout_nodes: Vec::new(),
                layout_tree: None,
                live_to_mirror: HashMap::new(),
                mirror_to_live: HashMap::new(),
                mirror_doc: None,
                mirror_styles: None,
                mirror_svg_sprites: None,
                external_stylesheets: Vec::new(),
                doc_url: String::new(),
                pending_parser_scripts: VecDeque::new(),
                written_insert_pos: 0,
                awaiting_script: None,
                executing_awaited_script: false,
                pending_async_scripts: HashSet::new(),
                pending_remote_frames: HashSet::new(),
                pending_in_heap_children: HashSet::new(),
                awaiting_mirror_resources: false,
                mirror_resources_checked: false,
                awaiting_mirror_styles: false,
                mirror_styles_settled: false,
                style_barrier_gen: 0,
                settled_mirror_styles: HashSet::new(),
                autofocus_candidates: None,
                fired_mirror_links: HashMap::new(),
                defer_finish_frame: None,
            },
            saved: None,
        }));
        self.by_doc.clear();
        self.by_doc.insert(document_root, 0);
        self.global_by_obj.clear();
        self.global_by_obj.insert(global_obj, 0);
        self.location_by_obj.clear();
        if location.0 != 0 {
            self.location_by_obj.insert(location, 0);
        }
    }

    #[inline]
    pub(crate) fn has_children(&self) -> bool {
        self.slots.len() > 1
    }

    #[inline]
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub(crate) fn active_child_count(&self) -> usize {
        self.active_child_count
    }

    #[inline]
    pub(crate) fn live_realm_count(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    #[inline]
    pub(crate) fn main_global_obj(&self) -> ObjId {
        self.slots
            .first()
            .and_then(|s| s.as_ref())
            .map_or(ObjId::new(0), |s| s.meta.global_obj)
    }

    #[inline]
    pub(crate) fn main_doc_obj(&self) -> ObjId {
        self.slots
            .first()
            .and_then(|s| s.as_ref())
            .map_or(ObjId::new(0), |s| s.meta.document_obj)
    }

    #[inline]
    pub(crate) fn meta(&self, realm: RealmId) -> Option<&RealmMeta> {
        self.slots.get(realm as usize)?.as_ref().map(|s| &s.meta)
    }

    #[inline]
    pub(crate) fn realm_identity(&self, realm: RealmId) -> Option<(u16, u64)> {
        if realm == 0 {
            return Some((0, 0));
        }
        self.meta(realm)
            .filter(|m| m.active)
            .map(|m| (realm, m.generation))
    }

    #[inline]
    pub(crate) fn is_active_identity(&self, realm: RealmId, generation: u64) -> bool {
        if realm == 0 {
            return generation == 0;
        }
        self.meta(realm)
            .is_some_and(|m| m.active && m.generation == generation)
    }

    #[inline]
    pub(crate) fn current_doc_root(&self, fallback: NodeId) -> NodeId {
        self.meta(self.current)
            .map_or(fallback, |m| m.document_root)
    }

    #[inline]
    pub(crate) fn current_doc_url(&self) -> Option<&str> {
        let url = &self.meta(self.current)?.doc_url;
        (!url.is_empty()).then_some(url.as_str())
    }

    #[inline]
    pub(crate) fn doc_url_for(&self, realm: RealmId) -> Option<&str> {
        let url = &self.meta(realm)?.doc_url;
        (!url.is_empty()).then_some(url.as_str())
    }

    #[inline]
    pub(crate) fn is_global_or_location(&self, id: ObjId, cur_global: ObjId, cur_loc: ObjId) -> bool {
        if id == cur_global || id == cur_loc {
            return true;
        }
        self.has_children()
            && (self.global_by_obj.contains_key(&id) || self.location_by_obj.contains_key(&id))
    }

    #[inline]
    pub(crate) fn realm_for_global(&self, id: ObjId) -> Option<RealmId> {
        self.global_by_obj.get(&id).copied()
    }

    #[inline]
    pub(crate) fn realm_for_location(&self, id: ObjId) -> Option<RealmId> {
        self.location_by_obj.get(&id).copied()
    }

    #[inline]
    pub(crate) fn global_env_for_obj(&self, id: ObjId) -> Option<EnvId> {
        let realm = self.realm_for_global(id)?;
        self.meta(realm).map(|m| m.global_env)
    }

    #[inline]
    pub(crate) fn realm_for_doc(&self, doc_root: NodeId) -> Option<RealmId> {
        self.by_doc.get(&doc_root).copied()
    }

    #[inline]
    pub(crate) fn active_realm_for_doc(&self, doc_root: NodeId) -> Option<RealmId> {
        let r = self.by_doc.get(&doc_root).copied()?;
        self.meta(r).filter(|m| m.active).map(|_| r)
    }

    #[inline]
    pub(crate) fn window_for_doc(&self, doc_root: NodeId) -> Option<ObjId> {
        let r = self.active_realm_for_doc(doc_root)?;
        self.meta(r).map(|m| m.global_obj)
    }

    #[inline]
    pub(crate) fn location_for_doc(&self, doc_root: NodeId) -> Option<ObjId> {
        let r = self.active_realm_for_doc(doc_root)?;
        self.meta(r).map(|m| m.location)
    }

    #[inline]
    pub(crate) fn doc_obj_for_root(&self, doc_root: NodeId) -> Option<ObjId> {
        let r = self.by_doc.get(&doc_root).copied()?;
        self.meta(r).map(|m| m.document_obj)
    }

    #[inline]
    pub(crate) fn doc_url(&self, doc_root: NodeId) -> Option<&str> {
        let r = self.by_doc.get(&doc_root).copied()?;
        let url = &self.meta(r)?.doc_url;
        (!url.is_empty()).then_some(url.as_str())
    }

    #[inline]
    pub(crate) fn realm_for_frame(&self, frame: NodeId) -> Option<RealmId> {
        self.by_frame.get(&frame).copied()
    }

    #[inline]
    pub(crate) fn owns_frame(&self, frame: NodeId) -> bool {
        self.by_frame.contains_key(&frame) || self.pending_nav_seq.contains_key(&frame)
    }

    #[inline]
    pub(crate) fn is_connected_doc(&self, doc_root: NodeId) -> bool {
        self.active_realm_for_doc(doc_root).is_some()
    }

    #[inline]
    pub(crate) fn connected_realm_for_node(&self, doc: &Document, node: NodeId) -> Option<RealmId> {
        if !self.has_children() {
            return None;
        }
        let root = doc.host_including_root(node);
        (root != doc.root())
            .then(|| self.active_realm_for_doc(root))
            .flatten()
    }

    #[inline]
    pub(crate) fn is_connected_node(&self, doc: &Document, node: NodeId) -> bool {
        self.connected_realm_for_node(doc, node).is_some()
    }

    #[inline]
    pub(crate) fn is_active(&self, realm: RealmId) -> bool {
        self.meta(realm).is_some_and(|m| m.active)
    }

    #[inline]
    pub(crate) fn scripts_allowed(&self, realm: RealmId) -> bool {
        self.meta(realm).is_some_and(|m| m.scripts_allowed)
    }

    #[inline]
    pub(crate) fn busy(&self) -> bool {
        !self.pending_nav_seq.is_empty()
            || !self.pending_messages.is_empty()
            || !self.pending_history.is_empty()
            || !self.pending_hashchanges.is_empty()
            || !self.pending_resizes.is_empty()
            || self.has_pending_child_scripts()
    }

    #[inline]
    pub(crate) fn has_pending_nav(&self) -> bool {
        !self.pending_nav_seq.is_empty() || self.has_pending_child_scripts()
    }

    #[inline]
    pub(crate) fn has_pending_child_scripts(&self) -> bool {
        self.slots.iter().skip(1).flatten().any(|s| {
            s.meta.active
                && (s.meta.awaiting_script.is_some()
                    || !s.meta.pending_parser_scripts.is_empty()
                    || !s.meta.pending_async_scripts.is_empty()
                    || !s.meta.pending_remote_frames.is_empty()
                    || !s.meta.pending_in_heap_children.is_empty()
                    || s.meta.awaiting_mirror_resources
                    || s.meta.awaiting_mirror_styles)
        })
    }

    pub(crate) fn active_child_doc_roots(&self) -> Vec<NodeId> {
        self.slots
            .iter()
            .skip(1)
            .flatten()
            .filter(|s| s.meta.active)
            .map(|s| s.meta.document_root)
            .collect()
    }

    pub(crate) fn active_child_realms(&self) -> Vec<RealmId> {
        self.slots
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(i, s)| s.as_ref().filter(|s| s.meta.active).map(|_| i as RealmId))
            .collect()
    }

    pub(crate) fn queries_orientation_for(
        &self,
        realm: RealmId,
    ) -> Option<(Option<ObjId>, Option<bool>)> {
        let saved = self.slots.get(realm as usize)?.as_ref()?.saved.as_ref()?;
        Some((saved.queries_orientation, saved.queries_landscape))
    }

    pub(crate) fn layout_tree_for(
        &self,
        realm: RealmId,
    ) -> Option<(&std::rc::Rc<ferrum_layout::LayoutTree>, &HashMap<NodeId, NodeId>)> {
        let meta = self.meta(realm)?;
        meta.layout_tree
            .as_ref()
            .map(|t| (t, &meta.live_to_mirror))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn hit_test_layout_for(
        &self,
        realm: RealmId,
    ) -> Option<(
        &std::rc::Rc<ferrum_layout::LayoutTree>,
        &HashMap<NodeId, NodeId>,
        &HashMap<NodeId, NodeId>,
        Option<&std::rc::Rc<Document>>,
        Option<&std::rc::Rc<HashMap<NodeId, ferrum_css::ComputedStyle>>>,
        Option<&std::rc::Rc<ferrum_image::svg::SvgSprites>>,
    )> {
        let meta = self.meta(realm)?;
        let tree = meta.layout_tree.as_ref()?;
        Some((
            tree,
            &meta.live_to_mirror,
            &meta.mirror_to_live,
            meta.mirror_doc.as_ref(),
            meta.mirror_styles.as_ref(),
            meta.mirror_svg_sprites.as_ref(),
        ))
    }

    pub(crate) fn layout_matches(
        &self,
        realm: RealmId,
        version: u64,
        tree: &std::rc::Rc<ferrum_layout::LayoutTree>,
    ) -> bool {
        let Some(meta) = self.meta(realm) else {
            return false;
        };
        meta.layout_version == Some(version)
            && meta
                .layout_tree
                .as_ref()
                .is_some_and(|cur| std::rc::Rc::ptr_eq(cur, tree))
    }

    pub(crate) fn external_stylesheets_for(
        &self,
        realm: RealmId,
    ) -> &[(usize, std::rc::Rc<ferrum_css::Stylesheet>)] {
        self.meta(realm)
            .map_or(&[], |m| m.external_stylesheets.as_slice())
    }

    pub(crate) fn set_external_stylesheets(
        &mut self,
        realm: RealmId,
        sheets: Vec<(usize, std::rc::Rc<ferrum_css::Stylesheet>)>,
    ) {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize) {
            slot.meta.external_stylesheets = sheets;
        }
    }

    pub(crate) fn invalidate_layout(&mut self, realm: RealmId) {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize) {
            slot.meta.layout_version = None;
        }
    }

    pub(crate) fn invalidate_all_layouts(&mut self) {
        for slot in self.slots.iter_mut().skip(1).flatten() {
            slot.meta.layout_version = None;
        }
    }

    pub(crate) fn mark_mirror_style_settled(&mut self, realm: RealmId, link_nid: NodeId) {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && slot.meta.active
        {
            slot.meta.settled_mirror_styles.insert(link_nid);
        }
    }

    pub(crate) fn record_fired_mirror_link(
        &mut self,
        realm: RealmId,
        link_nid: NodeId,
        href: String,
    ) -> bool {
        let Some(Some(slot)) = self.slots.get_mut(realm as usize) else {
            return false;
        };
        if !slot.meta.active
            || slot.meta.awaiting_script.is_some()
            || slot.meta.awaiting_mirror_styles
            || !slot.meta.pending_parser_scripts.is_empty()
        {
            return false;
        }
        if slot.meta.fired_mirror_links.get(&link_nid) == Some(&href) {
            return false;
        }
        slot.meta.fired_mirror_links.insert(link_nid, href);
        true
    }

    #[inline]
    pub(crate) fn document_base_url_for<'a>(&'a self, realm: RealmId, current_base: &'a Url) -> &'a Url {
        if realm == self.current {
            return current_base;
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .map_or(current_base, |i| &i.document_base_url)
    }

    #[inline]
    pub(crate) fn dom_interface_for(
        &self,
        realm: RealmId,
        current: &FxHashMap<&'static str, ObjId>,
        key: &str,
    ) -> Option<ObjId> {
        if realm == self.current {
            return current.get(key).copied();
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .and_then(|i| i.dom_interfaces.get(key).copied())
    }

    #[inline]
    pub(crate) fn timeline_for<'a>(
        &'a self,
        realm: RealmId,
        current: &'a crate::performance::Timeline,
    ) -> Option<&'a crate::performance::Timeline> {
        if realm == self.current {
            return Some(current);
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .map(|i| &i.timeline)
    }

    #[inline]
    pub(crate) fn indexed_buckets_for(
        &self,
        realm: RealmId,
        current: [Option<ObjId>; 3],
    ) -> Option<[Option<ObjId>; 3]> {
        if realm == self.current {
            return Some(current);
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .map(|i| i.indexed_buckets_handles)
    }

    pub(crate) fn timeline_is_platform_object_any_realm(
        &self,
        current: &crate::performance::Timeline,
        id: ObjId,
    ) -> bool {
        if current.is_platform_object(id) {
            return true;
        }
        self.slots
            .iter()
            .flatten()
            .filter_map(|s| s.saved.as_ref())
            .any(|i| i.timeline.is_platform_object(id))
    }

    pub(crate) fn set_document_base_url_for(&mut self, realm: RealmId, url: Url, current_base: &mut Url) {
        if realm == self.current {
            *current_base = url;
        } else if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && let Some(saved) = slot.saved.as_mut()
        {
            saved.document_base_url = url;
        }
    }

    pub(crate) fn set_web_faces_for(
        &mut self,
        realm: RealmId,
        faces: HashMap<String, Vec<ferrum_render::text::WebFace>>,
    ) -> bool {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && let Some(saved) = slot.saved.as_mut()
        {
            if saved.web_faces == faces {
                return false;
            }
            saved.web_faces = faces;
            return true;
        }
        false
    }

    #[inline]
    pub(crate) fn csp_for<'a>(
        &'a self,
        realm: RealmId,
        current_csp: &'a Option<CspPolicy>,
    ) -> Option<&'a CspPolicy> {
        if realm == self.current {
            return current_csp.as_ref();
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .and_then(|i| i.csp.as_ref())
    }

    pub(crate) fn set_csp_for(
        &mut self,
        realm: RealmId,
        csp: Option<CspPolicy>,
        current_csp: &mut Option<CspPolicy>,
    ) {
        if realm == self.current {
            *current_csp = csp;
        } else if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && let Some(saved) = slot.saved.as_mut()
        {
            saved.csp = csp;
        }
    }

    #[inline]
    pub(crate) fn viewport_size_for(&self, realm: RealmId) -> Option<(f32, f32)> {
        self.slots
            .get(realm as usize)?
            .as_ref()?
            .saved
            .as_ref()
            .map(|s| s.viewport_size)
    }

    #[inline]
    pub(crate) fn viewport_size_resolved(&self, realm: RealmId, current_vp: (f32, f32)) -> (f32, f32) {
        if realm == self.current {
            return current_vp;
        }
        self.viewport_size_for(realm)
            .or_else(|| self.meta(realm).map(|m| m.viewport_size))
            .unwrap_or(current_vp)
    }

    #[inline]
    pub(crate) fn content_size_for(&self, realm: RealmId) -> (f32, f32) {
        self.meta(realm).map_or((0.0, 0.0), |m| m.content_size)
    }

    #[inline]
    pub(crate) fn layout_version_for(&self, realm: RealmId) -> Option<u64> {
        self.meta(realm).and_then(|m| m.layout_version)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_layout_cache(
        &mut self,
        realm: RealmId,
        version: Option<u64>,
        content_size: (f32, f32),
        nodes: Vec<NodeId>,
        layout_tree: std::rc::Rc<ferrum_layout::LayoutTree>,
        live_to_mirror: HashMap<NodeId, NodeId>,
        mirror_to_live: HashMap<NodeId, NodeId>,
        mirror_doc: Option<std::rc::Rc<Document>>,
        mirror_styles: Option<std::rc::Rc<HashMap<NodeId, ferrum_css::ComputedStyle>>>,
        mirror_svg_sprites: Option<std::rc::Rc<ferrum_image::svg::SvgSprites>>,
    ) -> (Option<u64>, Vec<NodeId>) {
        let Some(Some(slot)) = self.slots.get_mut(realm as usize) else {
            return (None, Vec::new());
        };
        let prev_ver = slot.meta.layout_version;
        slot.meta.layout_version = version;
        slot.meta.content_size = content_size;
        slot.meta.layout_tree = Some(layout_tree);
        slot.meta.live_to_mirror = live_to_mirror;
        slot.meta.mirror_to_live = mirror_to_live;
        slot.meta.mirror_doc = mirror_doc;
        slot.meta.mirror_styles = mirror_styles;
        slot.meta.mirror_svg_sprites = mirror_svg_sprites;
        (prev_ver, std::mem::replace(&mut slot.meta.layout_nodes, nodes))
    }

    pub(crate) fn take_layout_nodes(&mut self, realm: RealmId) -> Vec<NodeId> {
        let Some(Some(slot)) = self.slots.get_mut(realm as usize) else {
            return Vec::new();
        };
        slot.meta.layout_version = None;
        slot.meta.content_size = (0.0, 0.0);
        slot.meta.layout_tree = None;
        slot.meta.live_to_mirror.clear();
        slot.meta.mirror_to_live.clear();
        slot.meta.mirror_doc = None;
        slot.meta.mirror_styles = None;
        slot.meta.mirror_svg_sprites = None;
        std::mem::take(&mut slot.meta.layout_nodes)
    }

    #[inline]
    pub(crate) fn saved_csp(&self, realm: RealmId) -> Option<CspPolicy> {
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .and_then(|i| i.csp.clone())
    }

    pub(crate) fn scroll_pos_for(&self, realm: RealmId, current_scroll: (f32, f32)) -> (f32, f32) {
        if realm == self.current {
            return current_scroll;
        }
        self.slots
            .get(realm as usize)
            .and_then(|s| s.as_ref())
            .and_then(|s| s.saved.as_ref())
            .map_or((0.0, 0.0), |i| i.scroll_pos)
    }

    pub(crate) fn set_scroll_pos_for(
        &mut self,
        realm: RealmId,
        pos: (f32, f32),
        current_scroll: &mut (f32, f32),
    ) {
        if realm == self.current {
            *current_scroll = pos;
        } else if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && let Some(saved) = slot.saved.as_mut()
        {
            saved.scroll_pos = pos;
        }
    }

    pub(crate) fn set_pending_scroll_for(
        &mut self,
        realm: RealmId,
        pos: Option<(f32, f32)>,
        current_pending: &mut Option<(f32, f32)>,
    ) {
        if realm == self.current {
            *current_pending = pos;
        } else if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && let Some(saved) = slot.saved.as_mut()
        {
            saved.pending_scroll = pos;
        }
    }

    pub(crate) fn take_pending_scroll_for(
        &mut self,
        realm: RealmId,
        current_pending: &mut Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        if realm == self.current {
            return current_pending.take();
        }
        self.slots
            .get_mut(realm as usize)
            .and_then(|s| s.as_mut())
            .and_then(|s| s.saved.as_mut())
            .and_then(|i| i.pending_scroll.take())
    }

    pub(crate) fn has_pending_child_scroll(&self, current_pending: Option<(f32, f32)>) -> bool {
        if self.current != 0 && current_pending.is_some() {
            return true;
        }
        self.slots.iter().skip(1).flatten().any(|s| {
            s.meta.active
                && s.saved
                    .as_ref()
                    .is_some_and(|i| i.pending_scroll.is_some())
        })
    }

    pub(crate) fn track_async_script(&mut self, realm: RealmId, nid: NodeId) {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && slot.meta.active
            && !slot.meta.load_completed
        {
            slot.meta.pending_async_scripts.insert(nid);
        }
    }

    pub(crate) fn track_remote_frame(&mut self, realm: RealmId, frame: NodeId) {
        if realm == 0 {
            return;
        }
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize)
            && slot.meta.active
            && !slot.meta.load_completed
        {
            slot.meta.pending_remote_frames.insert(frame);
        }
    }

    /// Shifts the wall-clock time origin of the main timeline and every
    /// suspended child-realm timeline by a parked interval.
    pub(crate) fn shift_timeline_origins(
        &mut self,
        current: &mut crate::performance::Timeline,
        ms: f64,
    ) {
        current.shift_origin_ms(ms);
        for slot in self.slots.iter_mut().skip(1).flatten() {
            if let Some(saved) = slot.saved.as_mut() {
                saved.timeline.shift_origin_ms(ms);
            }
        }
    }

    #[inline]
    pub(crate) fn any_timeline_busy(&self) -> bool {
        self.slots.iter().skip(1).flatten().any(|s| {
            s.meta.active && s.saved.as_ref().is_some_and(|i| i.timeline.busy())
        })
    }

    pub(crate) fn queue_history_delta(&mut self, realm: RealmId, delta: i32) {
        if self.pending_history.len() < MAX_IN_HEAP_MESSAGES {
            self.pending_history.push_back((realm, delta));
        }
    }

    pub(crate) fn queue_hashchange(&mut self, realm: RealmId, old_url: String, new_url: String) {
        if self.pending_hashchanges.len() < MAX_IN_HEAP_MESSAGES {
            self.pending_hashchanges.push_back((realm, old_url, new_url));
        }
    }

    pub(crate) fn active_realm_ids(&self) -> Vec<RealmId> {
        self.active_realms().collect()
    }

    pub(crate) fn mark_lifecycle_open(&mut self, realm: RealmId) {
        self.pending_hashchanges.retain(|(r, _, _)| *r != realm);
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize) {
            slot.meta.dcl_completed = false;
            slot.meta.load_completed = false;
            slot.meta.pending_parser_scripts.clear();
            slot.meta.written_insert_pos = 0;
            slot.meta.awaiting_script = None;
            slot.meta.executing_awaited_script = false;
            slot.meta.pending_async_scripts.clear();
            slot.meta.pending_remote_frames.clear();
            slot.meta.pending_in_heap_children.clear();
            slot.meta.awaiting_mirror_resources = false;
            slot.meta.mirror_resources_checked = false;
            slot.meta.awaiting_mirror_styles = false;
            slot.meta.mirror_styles_settled = false;
            slot.meta.style_barrier_gen = 0;
            slot.meta.settled_mirror_styles.clear();
            slot.meta.autofocus_candidates = Some(HashSet::new());
            slot.meta.fired_mirror_links.clear();
            slot.meta.external_stylesheets.clear();
            slot.meta.layout_version = None;
        }
    }

    pub(crate) fn can_enqueue_message(&self) -> bool {
        self.pending_messages.len() < MAX_IN_HEAP_MESSAGES
    }

    pub(crate) fn enqueue_message(&mut self, msg: InHeapMessage) -> bool {
        if self.pending_messages.len() >= MAX_IN_HEAP_MESSAGES {
            return false;
        }
        self.pending_messages.push_back(msg);
        true
    }

    pub(crate) fn trace_realm(
        &self,
        realm: RealmId,
        mut mark_obj: impl FnMut(ObjId),
        mut mark_env: impl FnMut(EnvId),
    ) {
        let Some(Some(slot)) = self.slots.get(realm as usize) else {
            return;
        };
        if slot.meta.document_obj.0 != 0 {
            mark_obj(slot.meta.document_obj);
        }
        if slot.meta.global_obj.0 != 0 {
            mark_obj(slot.meta.global_obj);
        }
        if slot.meta.location.0 != 0 {
            mark_obj(slot.meta.location);
        }
        mark_env(slot.meta.global_env);
        if let Some(saved) = &slot.saved {
            saved.trace(mark_obj, mark_env);
        }
    }

    pub(crate) fn active_realms(&self) -> impl Iterator<Item = RealmId> + '_ {
        self.slots.iter().enumerate().filter_map(|(i, s)| {
            s.as_ref()
                .filter(|slot| slot.meta.active)
                .map(|_| i as RealmId)
        })
    }

    pub(crate) fn pending_message_realms(&self) -> impl Iterator<Item = RealmId> + '_ {
        self.pending_messages
            .iter()
            .flat_map(|m| [m.from_realm, m.to_realm])
    }

    pub(crate) fn sweep(&mut self, realm_marked: &[bool], doc: &mut Document, open_doc_buffers: &mut HashMap<NodeId, crate::document_write::WriteStream>, dropped_docs: &mut Vec<NodeId>) {
        for r in 1..self.slots.len() {
            if realm_marked.get(r).copied().unwrap_or(false) {
                continue;
            }
            let Some(slot) = self.slots[r].as_ref() else {
                continue;
            };
            if slot.meta.active || self.current == r as RealmId {
                continue;
            }
            let slot = self.slots[r].take().unwrap();
            self.by_doc.remove(&slot.meta.document_root);
            self.global_by_obj.remove(&slot.meta.global_obj);
            self.location_by_obj.remove(&slot.meta.location);
            open_doc_buffers.remove(&slot.meta.document_root);
            doc.clear_children(slot.meta.document_root);
            dropped_docs.push(slot.meta.document_root);
            self.free_ids.push(r as RealmId);
        }
        while self.slots.len() > 1 && self.slots.last().is_some_and(Option::is_none) {
            let popped = (self.slots.len() - 1) as RealmId;
            self.slots.pop();
            self.free_ids.retain(|&id| id != popped);
        }
    }

    pub(crate) fn take_saved(&mut self, realm: RealmId) -> Option<Box<RealmIntrinsics>> {
        self.slots.get_mut(realm as usize)?.as_mut()?.saved.take()
    }

    pub(crate) fn put_saved(&mut self, realm: RealmId, saved: Box<RealmIntrinsics>) {
        if let Some(Some(slot)) = self.slots.get_mut(realm as usize) {
            slot.saved = Some(saved);
        }
    }

    pub(crate) fn set_main_depth(&mut self, depth: u8) {
        if let Some(Some(slot)) = self.slots.get_mut(0) {
            slot.meta.depth = depth;
        }
    }

    pub(crate) fn cancel_pending_nav(&mut self, frame: NodeId) {
        self.pending_nav_seq.remove(&frame);
    }

    fn queue_nav(&mut self, frame: NodeId, nav: PendingNav) {
        self.next_nav_seq = self.next_nav_seq.wrapping_add(1).max(1);
        let seq = self.next_nav_seq;
        self.pending_nav_seq.insert(frame, seq);
        self.pending_navs.push_back((frame, seq, nav));
    }
}

/// Returns whether an `<iframe>` has a `sandbox` attribute disallowing `token`.
pub(crate) fn sandbox_allows(doc: &Document, frame: NodeId, token: &str) -> bool {
    doc.as_element(frame).is_some_and(|el| {
        el.get_attr("sandbox").is_none_or(|flags| {
            flags
                .split_ascii_whitespace()
                .any(|v| v.eq_ignore_ascii_case(token))
        })
    })
}

/// Returns whether `realm` and every enclosing in-heap iframe allow sandbox `token`.
pub(crate) fn sandbox_allows_chain(rt: &JsRuntime, mut realm: RealmId, token: &str) -> bool {
    for _ in 0..=MAX_REALM_DEPTH {
        if realm == 0 {
            return true;
        }
        let Some(meta) = rt.realms.meta(realm) else {
            return false;
        };
        if let Some(frame) = meta.frame_node
            && !sandbox_allows(&rt.doc, frame, token)
        {
            return false;
        }
        match meta.parent_realm {
            Some(parent) => realm = parent,
            None => return true,
        }
    }
    false
}

/// Computes the effective sandbox flags active on `realm` (combining the
/// runtime's inherited sandbox and every enclosing in-heap iframe's `sandbox`
/// attribute). Returns `None` if unsandboxed.
pub(crate) fn effective_popup_sandbox(
    rt: &JsRuntime,
    mut realm: RealmId,
) -> Option<crate::PopupSandbox> {
    let mut combined = rt.popup_sandbox;
    for _ in 0..=MAX_REALM_DEPTH {
        if realm == 0 {
            break;
        }
        let Some(meta) = rt.realms.meta(realm) else {
            break;
        };
        if let Some(frame) = meta.frame_node
            && let Some(attr) = rt.doc.get_attribute(frame, "sandbox")
        {
            let frame_sb = crate::PopupSandbox::from_attr(&attr);
            combined = Some(match combined {
                Some(prev) => prev.intersect(frame_sb),
                None => frame_sb,
            });
        }
        match meta.parent_realm {
            Some(parent) => realm = parent,
            None => break,
        }
    }
    combined
}

/// Returns whether `realm` is permitted to open auxiliary popups (`allow-popups`
/// on the runtime's inherited sandbox and every enclosing in-heap iframe).
pub(crate) fn sandbox_allows_popup(rt: &JsRuntime, realm: RealmId) -> bool {
    effective_popup_sandbox(rt, realm).is_none_or(|sb| sb.allow_popups)
}

/// Returns the sandbox flags a popup opened from `realm` must inherit (`None`
/// if unsandboxed or if `allow-popups-to-escape-sandbox` is granted across the
/// full enclosing sandbox chain).
pub(crate) fn inherited_sandbox_for_popup(
    rt: &JsRuntime,
    realm: RealmId,
) -> Option<crate::PopupSandbox> {
    effective_popup_sandbox(rt, realm).and_then(crate::PopupSandbox::inherited_for_popup)
}

/// Returns whether `realm` and every enclosing in-heap iframe allow top-level
/// navigation (`allow-top-navigation`, or `allow-top-navigation-by-user-activation`
/// when `user_activation` is true).
pub(crate) fn sandbox_allows_top_nav(
    rt: &JsRuntime,
    mut realm: RealmId,
    user_activation: bool,
) -> bool {
    for _ in 0..=MAX_REALM_DEPTH {
        if realm == 0 {
            return true;
        }
        let Some(meta) = rt.realms.meta(realm) else {
            return false;
        };
        if let Some(frame) = meta.frame_node
            && !sandbox_allows(&rt.doc, frame, "allow-top-navigation")
            && !(user_activation
                && sandbox_allows(&rt.doc, frame, "allow-top-navigation-by-user-activation"))
        {
            return false;
        }
        match meta.parent_realm {
            Some(parent) => realm = parent,
            None => return true,
        }
    }
    false
}

/// Resolves `rt.focused_node` into `target_root` (a `Document` root or `ShadowRoot`),
/// walking up enclosing in-heap iframe elements when focus resides inside a
/// descendant in-heap browsing context.
pub(crate) fn focused_node_for_root(rt: &JsRuntime, target_root: NodeId) -> Option<NodeId> {
    let mut cur = rt.focused_node?;
    for _ in 0..=MAX_REALM_DEPTH + 1 {
        if let Some(retargeted) = rt.doc.retarget(cur, Some(target_root))
            && rt.doc.tree_root(retargeted) == target_root
        {
            return Some(retargeted);
        }
        let owner_doc = rt.doc.nodes.get(cur.0)?.owner_doc;
        if owner_doc == rt.doc.root() {
            return None;
        }
        let realm = rt.realms.active_realm_for_doc(owner_doc)?;
        cur = rt.realms.meta(realm)?.frame_node?;
    }
    None
}

/// Resolves `rt.focused_node` into the document `target_root` without
/// retargeting through shadow boundaries: a node inside a shadow tree keeps
/// its real identity, and only an in-heap iframe boundary retargets focus to
/// the embedding `<iframe>` element. Mirrors how the tab tracks the focused
/// node (`interaction.focused`) for rendering, keyboard dispatch and `:focus`.
pub(crate) fn focused_node_for_root_unretargeted(
    rt: &JsRuntime,
    target_root: NodeId,
) -> Option<NodeId> {
    let mut cur = rt.focused_node?;
    for _ in 0..=MAX_REALM_DEPTH + 1 {
        if rt.doc.composed_root(cur) == target_root {
            return Some(cur);
        }
        let owner_doc = rt.doc.nodes.get(cur.0)?.owner_doc;
        if owner_doc == rt.doc.root() {
            return None;
        }
        let realm = rt.realms.active_realm_for_doc(owner_doc)?;
        cur = rt.realms.meta(realm)?.frame_node?;
    }
    None
}

/// Resolves `rt.focused_node` into the top-level main document, keeping the
/// real node inside main-document shadow trees and retargeting only across
/// in-heap iframe boundaries to the embedding `<iframe>` element.
pub(crate) fn focused_node_in_main_realm(rt: &JsRuntime) -> Option<NodeId> {
    focused_node_for_root_unretargeted(rt, rt.doc.root())
}

/// WHATWG HTML §6.6.4 "has focus steps": `doc_nid` has focus iff the top-level
/// window has focus and `doc_nid` is an inclusive ancestor of the focused
/// browsing context.
pub(crate) fn document_has_focus(rt: &JsRuntime, doc_nid: NodeId) -> bool {
    if !rt.page_focused {
        return false;
    }
    if doc_nid == rt.doc.root() {
        return true;
    }
    let Some(target_realm) = rt.realms.active_realm_for_doc(doc_nid) else {
        return false;
    };
    let Some(focused) = rt.focused_node else {
        return false;
    };
    if rt.realms.meta(target_realm).and_then(|m| m.frame_node) == Some(focused) {
        return true;
    }
    focused_node_for_root(rt, doc_nid).is_some()
}

/// Returns the top-level main-document `<iframe>` `NodeId` enclosing `realm`.
pub(crate) fn top_in_heap_frame_for_realm(rt: &JsRuntime, mut realm: RealmId) -> Option<NodeId> {
    if realm == 0 {
        return None;
    }
    for _ in 0..=MAX_REALM_DEPTH {
        let meta = rt.realms.meta(realm)?;
        let frame = meta.frame_node?;
        match meta.parent_realm {
            Some(0) | None => return Some(frame),
            Some(parent) => realm = parent,
        }
    }
    None
}

/// If `rt.focused_node` resides inside an active in-heap child realm (or is an
/// embedding `<iframe>` element whose in-heap child realm is active), returns
/// `(top_iframe_in_main_doc, focused_realm_id)`.
pub(crate) fn focused_in_heap_frame_chain(rt: &JsRuntime) -> Option<(NodeId, RealmId)> {
    let focused = rt.focused_node?;
    let realm = rt
        .realms
        .realm_for_frame(focused)
        .filter(|&r| rt.realms.is_active(r))
        .or_else(|| active_realm_for_node(rt, focused).filter(|&r| r != 0))?;
    let top_frame = top_in_heap_frame_for_realm(rt, realm)?;
    Some((top_frame, realm))
}

/// Returns the active child-realm focus chain for `nid` (excluding realm 0),
/// ordered from outermost child realm to innermost child realm.
pub(crate) fn focused_child_realm_chain(rt: &JsRuntime, nid: NodeId) -> Vec<RealmId> {
    let innermost = rt
        .realms
        .realm_for_frame(nid)
        .filter(|&r| rt.realms.is_active(r))
        .or_else(|| active_realm_for_node(rt, nid).filter(|&r| r != 0));
    let Some(mut cur) = innermost else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    for _ in 0..=MAX_REALM_DEPTH {
        if cur == 0 || !rt.realms.is_active(cur) {
            break;
        }
        chain.push(cur);
        match rt.realms.meta(cur).and_then(|m| m.parent_realm) {
            Some(p) if p != 0 => cur = p,
            _ => break,
        }
    }
    chain.reverse();
    chain
}

/// Dispatches a trusted non-bubbling `focus` or `blur` event on an active
/// in-heap child realm's `Window`.
pub(crate) fn dispatch_window_focus_blur(rt: &mut JsRuntime, realm: RealmId, kind: &str) {
    if realm == 0 || !rt.realms.is_active(realm) || !rt.scripting_enabled {
        return;
    }
    if rt.realms.meta(realm).is_some_and(|m| !m.scripts_allowed) {
        return;
    }
    rt.with_realm(realm, |rt| {
        let ev = crate::events::create(rt, kind, true);
        crate::events::dispatch(rt, rt.global_obj, ev);
    });
}

/// Returns whether `nid` is connected to either the main document or an active
/// in-heap child document (piercing shadow boundaries).
pub(crate) fn is_connected_in_active_doc(rt: &JsRuntime, nid: NodeId) -> bool {
    active_realm_for_node(rt, nid).is_some()
}

/// Returns the active realm ID owning `nid` if `nid` is connected to either the
/// main document (`Some(0)`) or an active in-heap child document (`Some(r)`).
pub(crate) fn active_realm_for_node(rt: &JsRuntime, nid: NodeId) -> Option<RealmId> {
    if !rt.doc.contains(nid) {
        return None;
    }
    let root = rt.doc.composed_root(nid);
    if root == rt.doc.root() {
        Some(0)
    } else {
        rt.realms.active_realm_for_doc(root)
    }
}

/// Returns whether `doc_nid` is an active document whose in-heap iframe
/// ancestor chain permits `feature` via container `allow` attributes. The
/// in-heap chain only evaluates `allow` (`allowfullscreen` is evaluated for
/// host-managed child `Tab`s by `PermissionsPolicy::inherit_for_iframe`).
pub(crate) fn document_allows_feature(rt: &JsRuntime, doc_nid: NodeId, feature: &str) -> bool {
    if doc_nid == rt.doc.root() {
        return true;
    }
    let Some(mut realm) = rt.realms.active_realm_for_doc(doc_nid) else {
        return false;
    };
    for _ in 0..=MAX_REALM_DEPTH {
        if realm == 0 {
            return true;
        }
        let Some(meta) = rt.realms.meta(realm) else {
            return false;
        };
        if let Some(frame) = meta.frame_node {
            let allow_attr = rt.doc.get_attribute(frame, "allow");
            if !crate::fullscreen::iframe_attr_allows_same_origin(
                allow_attr.as_deref(),
                feature,
                &rt.base_url.web_origin(),
            ) {
                return false;
            }
        }
        match meta.parent_realm {
            Some(parent) => realm = parent,
            None => return true,
        }
    }
    false
}

/// Returns whether `doc_nid` is an active document allowed to enter fullscreen.
pub(crate) fn document_allows_fullscreen(rt: &JsRuntime, doc_nid: NodeId) -> bool {
    document_allows_feature(rt, doc_nid, "fullscreen")
}

impl JsRuntime {
    /// The parser has connected its initial tree. Attribute changes on nodes
    /// already connected do not register or withdraw autofocus candidates.
    pub fn begin_autofocus(&mut self, realm: u16) {
        if let Some(Some(slot)) = self.realms.slots.get_mut(realm as usize) {
            let root = slot.meta.document_root;
            slot.meta.autofocus_candidates = Some(HashSet::new());
            self.register_autofocus(realm, &[root]);
        }
    }

    pub(crate) fn register_autofocus(&mut self, realm: u16, roots: &[NodeId]) {
        if let Some(Some(slot)) = self.realms.slots.get_mut(realm as usize)
            && let Some(candidates) = slot.meta.autofocus_candidates.as_mut()
        {
            for &root in roots {
                candidates.extend(self.doc.including_shadow(root).into_iter().filter(|&node| {
                    self.doc.as_element(node).is_some_and(|el| el.get_attr("autofocus").is_some())
                }));
            }
        }
    }

    pub fn finish_main_autofocus(&mut self, skip_noscript: bool) -> Option<NodeId> {
        let meta = &mut self.realms.slots.first_mut()?.as_mut()?.meta;
        let candidates = meta.autofocus_candidates.take()?;
        if self.focus_changed || self.focused_node.is_some() {
            return None;
        }
        let root = self.doc.root();
        crate::focus::find_autofocus_target(self, root, &candidates, skip_noscript)
    }

    /// Returns whether an active realm (including its ancestor in-heap iframe
    /// chain) permits `feature` via container `allow` attributes.
    pub fn realm_allows_feature(&self, realm: u16, feature: &str) -> bool {
        if realm == 0 {
            return true;
        }
        let Some(meta) = self.realms.meta(realm).filter(|m| m.active) else {
            return false;
        };
        document_allows_feature(self, meta.document_root, feature)
    }

    /// Returns whether an active realm (including its ancestor in-heap iframe
    /// chain) permits `fullscreen` via container `allow` attributes. In-heap
    /// frames do not evaluate `allowfullscreen`; child `Tab` embedding does
    /// that through `PermissionsPolicy::inherit_for_iframe`.
    pub fn realm_allows_fullscreen(&self, realm: u16) -> bool {
        self.realm_allows_feature(realm, "fullscreen")
    }
}

/// Returns `true` if `frame` is an `<iframe>` that MUST NOT grant same-origin
/// DOM/Window access (either opaque sandbox, opaque parent, or cross-origin `src`).
pub(crate) fn is_restricted_iframe(rt: &JsRuntime, frame: NodeId) -> bool {
    if rt.frames.opaque {
        return true;
    }
    let Some(el) = rt.doc.as_element(frame) else {
        return false;
    };
    if el.tag_name != "iframe" {
        return false;
    }
    if !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        return true;
    }
    if let Some(parent_realm) = connected_active_realm(rt, frame)
        && parent_realm != 0
        && !sandbox_allows_chain(rt, parent_realm, "allow-same-origin")
    {
        return true;
    }
    if let Some((_, nav)) = rt.frames.nav_overrides.get(&frame) {
        let resolved = nav.url();
        return !matches!(resolved.scheme.as_str(), "http" | "https")
            || !rt.base_url.same_origin(resolved);
    }
    if el.get_attr("srcdoc").is_some() {
        return false;
    }
    let src = el.get_attr("src").unwrap_or("").trim();
    if src.is_empty() || crate::frames::normalize_about_blank_url(src).is_some() {
        return false;
    }
    match rt.node_base_url(frame).join_subresource(src) {
        Ok(resolved) => {
            !matches!(resolved.scheme.as_str(), "http" | "https")
                || !rt.base_url.same_origin(&resolved)
        }
        Err(_) => true,
    }
}

/// Returns `true` if `frame` is an `<iframe>` with no `srcdoc` and empty or
/// `about:blank`-like `src` (ignoring `sandbox`).
pub(crate) fn is_blank_iframe_spec(doc: &Document, frame: NodeId) -> bool {
    let Some(el) = doc.as_element(frame) else {
        return false;
    };
    if el.tag_name != "iframe" || el.get_attr("srcdoc").is_some() {
        return false;
    }
    let src = el.get_attr("src").unwrap_or("").trim();
    src.is_empty() || crate::frames::normalize_about_blank_url(src).is_some()
}

/// Returns the active realm owning `node`'s connected document root, if any.
pub(crate) fn connected_active_realm(rt: &JsRuntime, node: NodeId) -> Option<RealmId> {
    let root = rt.doc.composed_root(node);
    if root == rt.doc.root() {
        return Some(0);
    }
    rt.realms.active_realm_for_doc(root)
}

/// Returns all connected `<iframe>` elements in tree order inside `doc_root`,
/// including iframes hosted inside open/closed shadow roots while skipping
/// inert `<template>` / `<noscript>` subtrees and `<iframe>` fallback children.
pub(crate) fn connected_iframes_in(doc: &Document, doc_root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    let mut cur = doc.nodes[doc_root.0].last_child;
    while let Some(c) = cur {
        stack.push(c);
        cur = doc.nodes[c.0].prev_sibling;
    }
    while let Some(id) = stack.pop() {
        if let Some(el) = doc.as_element(id) {
            if el.tag_name == "template" || el.tag_name == "noscript" {
                continue;
            }
            if el.tag_name == "iframe" {
                out.push(id);
                // Fallback children of <iframe> are not rendered browsing contexts.
                continue;
            }
        }
        let mut child = doc.nodes[id.0].last_child;
        while let Some(c) = child {
            stack.push(c);
            child = doc.nodes[c.0].prev_sibling;
        }
        if let Some(sr) = doc.shadow_root(id) {
            let mut s_child = doc.nodes[sr.0].last_child;
            while let Some(c) = s_child {
                stack.push(c);
                s_child = doc.nodes[c.0].prev_sibling;
            }
        }
    }
    out
}

pub(crate) fn window_frame_count(rt: &JsRuntime, win_obj: ObjId) -> usize {
    let Some(realm) = rt.realms.realm_for_global(win_obj) else {
        return 0;
    };
    let Some(meta) = rt.realms.meta(realm) else {
        return 0;
    };
    if !meta.active {
        return 0;
    }
    connected_iframes_in(&rt.doc, meta.document_root).len()
}

pub(crate) fn named_iframe_for_realm(rt: &JsRuntime, realm: RealmId, name: &str) -> Option<NodeId> {
    if name.is_empty() {
        return None;
    }
    let meta = rt.realms.meta(realm)?;
    if !meta.active {
        return None;
    }
    for nid in connected_iframes_in(&rt.doc, meta.document_root) {
        let matched = if let Some(child_realm) = rt.realms.realm_for_frame(nid)
            && rt.realms.is_active(child_realm)
            && !rt.frames.restricted.contains(&nid)
            && !is_restricted_iframe(rt, nid)
            && let Some(wname) = crate::frames::window_name_for_realm(rt, child_realm)
        {
            wname == name
        } else if !rt.frames.restricted.contains(&nid)
            && let Some(wname) = rt.frames.child_frame_names.get(&nid)
        {
            wname == name
        } else {
            rt.doc.as_element(nid).and_then(|e| e.get_attr("name")) == Some(name)
        };
        if matched {
            return Some(nid);
        }
    }
    None
}

pub(crate) fn window_has_named_frame(rt: &JsRuntime, win_obj: ObjId, name: &str) -> bool {
    let Some(realm) = rt.realms.realm_for_global(win_obj) else {
        return false;
    };
    named_iframe_for_realm(rt, realm, name).is_some()
}

/// Resolves an existing connected `<iframe>` matching `name` reachable from
/// `start_realm` (direct child first, then ancestor/sibling realms and active
/// descendant realms in document order).
pub(crate) fn find_named_iframe_from_realm(
    rt: &JsRuntime,
    start_realm: RealmId,
    name: &str,
) -> Option<NodeId> {
    if name.is_empty() {
        return None;
    }
    if let Some(nid) = named_iframe_for_realm(rt, start_realm, name) {
        return Some(nid);
    }
    // Sandboxed / opaque child frames without `allow-same-origin` cannot look up
    // sibling or ancestor named frames outside their own subtree.
    let can_search_outer = start_realm == 0
        || (!rt.frames.opaque && sandbox_allows_chain(rt, start_realm, "allow-same-origin"));
    let mut visited = Vec::with_capacity(8);
    visited.push(start_realm);
    if can_search_outer {
        let mut cur = start_realm;
        while cur != 0 {
            let Some(parent) = rt.realms.meta(cur).and_then(|m| m.parent_realm) else {
                break;
            };
            if !visited.contains(&parent) {
                visited.push(parent);
                if let Some(nid) = named_iframe_for_realm(rt, parent, name) {
                    return Some(nid);
                }
            }
            cur = parent;
        }
        if !visited.contains(&0) {
            visited.push(0);
            if let Some(nid) = named_iframe_for_realm(rt, 0, name) {
                return Some(nid);
            }
        }
    }
    let root_start = if can_search_outer { 0 } else { start_realm };
    let mut stack = vec![root_start];
    let mut seen_tree = vec![root_start];
    while let Some(r) = stack.pop() {
        if !visited.contains(&r) {
            visited.push(r);
            if let Some(nid) = named_iframe_for_realm(rt, r, name) {
                return Some(nid);
            }
        }
        if let Some(meta) = rt.realms.meta(r)
            && meta.active
        {
            for nid in connected_iframes_in(&rt.doc, meta.document_root)
                .into_iter()
                .rev()
            {
                if let Some(child_r) = rt.realms.realm_for_frame(nid)
                    && rt.realms.is_active(child_r)
                    && !seen_tree.contains(&child_r)
                {
                    seen_tree.push(child_r);
                    stack.push(child_r);
                }
            }
        }
    }
    None
}

/// Navigates an existing `<iframe>` node (whether backed by an in-heap child
/// realm or a host-managed remote frame) to an already-resolved URL string.
pub(crate) fn navigate_iframe_node(
    rt: &mut JsRuntime,
    frame_nid: NodeId,
    resolved_url: String,
    base_url: &Url,
    replace: bool,
    user_activation: bool,
    referrer_policy: Option<ferrum_net::ReferrerPolicy>,
) -> Result<(), JsVal> {
    if let Some(child_realm) = rt.realms.realm_for_frame(frame_nid)
        && rt.realms.is_active(child_realm)
    {
        return navigate_location_with_referrer(
            rt,
            child_realm,
            resolved_url,
            replace,
            user_activation,
            referrer_policy,
        );
    }
    let trimmed = resolved_url.trim();
    if trimmed.is_empty()
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        return Ok(());
    }
    if let Ok(url) = base_url.join(trimmed) {
        if url.scheme == "about" && url.opaque.as_deref() == Some("blank") {
            let parent_realm = connected_active_realm(rt, frame_nid).unwrap_or(0);
            let can_be_in_heap = !rt.frames.opaque
                && sandbox_allows(&rt.doc, frame_nid, "allow-same-origin")
                && (parent_realm == 0 || sandbox_allows_chain(rt, parent_realm, "allow-same-origin"));
            if can_be_in_heap {
                let prev_name = rt.frames.child_frame_names.get(&frame_nid).cloned();
                rt.frames.nav_overrides.remove(&frame_nid);
                rt.frames.restricted.remove(&frame_nid);
                rt.frames.pending_child_ops.retain(|(id, _)| *id != frame_nid);
                rt.iframe_docs.remove(&frame_nid);
                let scripts_allowed = sandbox_allows(&rt.doc, frame_nid, "allow-scripts");
                if let Some(child_realm) = create_child_realm_named(
                    rt,
                    frame_nid,
                    parent_realm,
                    &url.to_string(),
                    scripts_allowed,
                    None,
                    None,
                    prev_name.as_deref(),
                ) {
                    if matches!(base_url.scheme.as_str(), "http" | "https") {
                        rt.with_realm(child_realm, |rt| {
                            rt.document_base_url = base_url.clone();
                        });
                    }
                    rt.realms.queue_nav(frame_nid, PendingNav::BlankLoad);
                    rt.doc.mark_dirty();
                }
                return Ok(());
            }
            crate::frames::schedule_child_nav_with_referrer(rt, frame_nid, url, referrer_policy);
        } else if matches!(url.scheme.as_str(), "http" | "https")
            && base_url.allows_navigation_to(&url)
            && rt.base_url.allows_navigation_to(&url)
        {
            crate::frames::schedule_child_nav_with_referrer(rt, frame_nid, url, referrer_policy);
        }
    }
    Ok(())
}

/// Result of attempting to ensure an in-heap realm for a connected `<iframe>`.
pub(crate) enum BlankOutcome {
    /// Active in-heap realm exists (or was just created).
    Realm(RealmId),
    /// Frame is eligible for a blank in-heap realm, but depth/count cap blocked it.
    DepthBlocked,
    /// Frame is NOT an in-heap blank iframe (cross-origin, sandboxed opaque, remote, or host-managed srcdoc).
    NotInHeap,
}

/// Ensures an isolated in-heap realm exists for a connected blank `<iframe>`.
pub(crate) fn ensure_blank_iframe(
    rt: &mut JsRuntime,
    frame: NodeId,
    parent_realm: RealmId,
) -> BlankOutcome {
    if let Some(existing) = rt.realms.realm_for_frame(frame) {
        return BlankOutcome::Realm(existing);
    }
    if rt.frames.nav_overrides.contains_key(&frame) {
        return BlankOutcome::NotInHeap;
    }
    if rt
        .iframe_docs
        .get(&frame)
        .is_some_and(|&sub| rt.frames.has_mirror(sub))
    {
        // Already owned by a Tab live mirror.
        return BlankOutcome::NotInHeap;
    }
    if (!rt.frames.host_managed || parent_realm != 0)
        && let Some(html) = rt.doc.get_attribute(frame, "srcdoc")
    {
        if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
            rt.frames.restricted.insert(frame);
            return BlankOutcome::NotInHeap;
        }
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        let Some(realm) = create_child_realm(
            rt,
            frame,
            parent_realm,
            "about:srcdoc",
            scripts_allowed,
            Some(&html),
            None,
        ) else {
            return BlankOutcome::DepthBlocked;
        };
        if !rt.realms.meta(realm).is_some_and(|m| {
            m.awaiting_script.is_some()
                || m.awaiting_mirror_styles
                || !m.pending_parser_scripts.is_empty()
        }) {
            finish_child_document_lifecycle(rt, realm);
        }
        return BlankOutcome::Realm(realm);
    }
    if !is_blank_iframe_spec(&rt.doc, frame) {
        return BlankOutcome::NotInHeap;
    }
    if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        rt.frames.restricted.insert(frame);
        return BlankOutcome::NotInHeap;
    }
    let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
    match create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None, None) {
        Some(realm) => {
            if parent_realm != 0 {
                rt.realms.queue_nav(frame, PendingNav::BlankLoad);
            }
            BlankOutcome::Realm(realm)
        }
        None => BlankOutcome::DepthBlocked,
    }
}

/// Called synchronously when an `<iframe>` is dynamically inserted into an active document.
pub(crate) fn connect_dynamic_iframe(rt: &mut JsRuntime, frame: NodeId, parent_realm: RealmId) {
    if rt.realms.realm_for_frame(frame).is_some() {
        return;
    }
    if rt.frames.opaque
        || !sandbox_allows(&rt.doc, frame, "allow-same-origin")
        || (parent_realm != 0 && !sandbox_allows_chain(rt, parent_realm, "allow-same-origin"))
    {
        rt.frames.restricted.insert(frame);
        if parent_realm != 0 && rt.frames.host_managed {
            rt.realms.track_remote_frame(parent_realm, frame);
            rt.doc.mark_dirty();
        }
        return;
    }
    let srcdoc = rt.doc.get_attribute(frame, "srcdoc");
    if let Some(html) = srcdoc {
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        // Synchronously expose an initial about:blank realm, then navigate to srcdoc asynchronously.
        if create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None, None).is_some() {
            rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
        }
        return;
    }
    if is_blank_iframe_spec(&rt.doc, frame) {
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        if create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None, None).is_some() {
            rt.realms.queue_nav(frame, PendingNav::BlankLoad);
        }
        return;
    }
    if is_restricted_iframe(rt, frame) {
        rt.frames.restricted.insert(frame);
    } else {
        rt.frames.restricted.remove(&frame);
    }
    if parent_realm != 0 && rt.frames.host_managed {
        rt.realms.track_remote_frame(parent_realm, frame);
        rt.doc.mark_dirty();
    }
}

/// Initializes parser-inserted blank `<iframe>` elements after host flags
/// (`opaque`, `csp`, `depth`, `dark_mode`, etc.) are configured.
pub(crate) fn connect_initial_blank_iframes(rt: &mut JsRuntime) {
    let root = rt.doc.root();
    let iframes = connected_iframes_in(&rt.doc, root);
    for frame in iframes {
        if is_blank_iframe_spec(&rt.doc, frame) {
            let _ = ensure_blank_iframe(rt, frame, 0);
        } else if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
            rt.frames.restricted.insert(frame);
        }
    }
}

/// Called when `name`, `src`, `srcdoc`, or `sandbox` changes on an `<iframe>` element.
pub(crate) fn on_iframe_attr_changed(rt: &mut JsRuntime, frame: NodeId, attr_name: &str) {
    if !rt.doc.as_element(frame).is_some_and(|e| e.tag_name == "iframe") {
        return;
    }
    if attr_name.eq_ignore_ascii_case("name") {
        let new_name = rt.doc.get_attribute(frame, "name").unwrap_or_default();
        if let Some(child_realm) = rt.realms.realm_for_frame(frame)
            && rt.realms.is_active(child_realm)
        {
            rt.with_realm(child_realm, |rt| {
                rt.set_global("name", JsVal::str(&new_name));
            });
            return;
        }
        if rt.frames.child_frame_names.contains_key(&frame) {
            rt.frames.child_frame_names.insert(frame, new_name.clone());
        }
        if let Some(&sub) = rt.iframe_docs.get(&frame) {
            let _ = crate::frames::live::invoke(rt, sub, |child, _| {
                crate::frames::set_window_name(child, &new_name);
            });
        }
        if rt.frames.host_managed {
            rt.frames.name_updates.insert(frame, new_name);
        }
        return;
    }
    let is_relevant = attr_name.eq_ignore_ascii_case("src")
        || attr_name.eq_ignore_ascii_case("srcdoc")
        || attr_name.eq_ignore_ascii_case("sandbox");
    if !is_relevant {
        return;
    }
    let Some(parent_realm) = connected_active_realm(rt, frame) else {
        return;
    };

    // Sandbox becoming opaque immediately tears down any accessible in-heap realm.
    if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        if rt.realms.owns_frame(frame) {
            detach_frame_realm(rt, frame);
        }
        rt.frames.restricted.insert(frame);
        return;
    }

    if attr_name.eq_ignore_ascii_case("srcdoc") {
        rt.frames.nav_overrides.remove(&frame);
        if let Some(html) = rt.doc.get_attribute(frame, "srcdoc") {
            // If this frame is already managed in-heap OR there is no Tab host
            // OR it lives inside an in-heap child realm, perform an asynchronous
            // in-heap srcdoc navigation.
            if rt.realms.owns_frame(frame) || !rt.frames.host_managed || parent_realm != 0 {
                if rt.realms.realm_for_frame(frame).is_none() {
                    let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
                    if create_child_realm(
                        rt,
                        frame,
                        parent_realm,
                        "about:blank",
                        scripts_allowed,
                        None,
                        None,
                    )
                    .is_none()
                    {
                        return;
                    }
                }
                rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
            }
        } else if rt.realms.owns_frame(frame) {
            if is_blank_iframe_spec(&rt.doc, frame) {
                // srcdoc removed on an in-heap frame with no remote src ->
                // replace the document with a fresh about:blank realm asynchronously.
                rt.realms
                    .queue_nav(frame, PendingNav::ResetToBlank(String::from("about:blank")));
            } else {
                // srcdoc removed while a remote src is present -> hand off to Tab.
                detach_frame_realm(rt, frame);
                if is_restricted_iframe(rt, frame) {
                    rt.frames.restricted.insert(frame);
                } else {
                    rt.frames.restricted.remove(&frame);
                }
                rt.doc.mark_dirty();
            }
        }
        return;
    }

    if attr_name.eq_ignore_ascii_case("src") {
        if rt.doc.get_attribute(frame, "srcdoc").is_some() {
            // Per HTML spec, srcdoc takes precedence over src.
            return;
        }
        rt.frames.nav_overrides.remove(&frame);
        if is_blank_iframe_spec(&rt.doc, frame) {
            if rt.realms.owns_frame(frame) || !rt.frames.host_managed || parent_realm != 0 {
                let prev_name = rt
                    .realms
                    .realm_for_frame(frame)
                    .and_then(|r| crate::frames::window_name_for_realm(rt, r));
                detach_frame_realm(rt, frame);
                let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
                if create_child_realm_named(
                    rt,
                    frame,
                    parent_realm,
                    "about:blank",
                    scripts_allowed,
                    None,
                    None,
                    prev_name.as_deref(),
                )
                .is_some()
                {
                    rt.realms.queue_nav(frame, PendingNav::BlankLoad);
                }
            }
        } else if rt.realms.owns_frame(frame) {
            // Navigating an in-heap blank frame to a remote URL hands off to Tab.
            detach_frame_realm(rt, frame);
            if is_restricted_iframe(rt, frame) {
                rt.frames.restricted.insert(frame);
            } else {
                rt.frames.restricted.remove(&frame);
            }
            rt.doc.mark_dirty();
        } else if parent_realm != 0 {
            if is_restricted_iframe(rt, frame) {
                rt.frames.restricted.insert(frame);
            } else {
                rt.frames.restricted.remove(&frame);
            }
            rt.doc.mark_dirty();
        }
    }
}

/// Detaches any in-heap child realms contained in `parent`'s children.
pub(crate) fn detach_children(rt: &mut JsRuntime, parent: NodeId) {
    if !rt.realms.has_children()
        && rt.realms.pending_nav_seq.is_empty()
        && rt.frames.nav_overrides.is_empty()
    {
        return;
    }
    for c in rt.doc.children(parent) {
        detach_subtree(rt, c);
    }
}

/// Detaches any in-heap child realms contained in `root` (or `root` itself if it
/// is an `<iframe>`) when `root` is removed from a connected document.
pub(crate) fn detach_subtree(rt: &mut JsRuntime, root: NodeId) {
    if !rt.realms.has_children()
        && rt.realms.pending_nav_seq.is_empty()
        && rt.frames.nav_overrides.is_empty()
    {
        return;
    }
    let frames: Vec<NodeId> = rt
        .doc
        .including_shadow(root)
        .into_iter()
        .filter(|&id| rt.doc.as_element(id).is_some_and(|e| e.tag_name == "iframe"))
        .collect();
    for frame in frames {
        rt.frames.nav_overrides.remove(&frame);
        detach_frame_realm(rt, frame);
    }
}

/// Safety net that detaches any active in-heap child realm whose `<iframe>`
/// element is no longer connected to its parent realm's document.
pub(crate) fn prune_disconnected_frames(rt: &mut JsRuntime) {
    if rt.realms.by_frame.is_empty() && rt.realms.pending_nav_seq.is_empty() {
        return;
    }
    let stale_frames: Vec<NodeId> = rt
        .realms
        .by_frame
        .iter()
        .filter_map(|(&frame, &realm)| {
            let expected_parent = rt.realms.meta(realm).and_then(|m| m.parent_realm);
            let actual_parent = connected_active_realm(rt, frame);
            (actual_parent != expected_parent || expected_parent.is_none()).then_some(frame)
        })
        .collect();
    for frame in stale_frames {
        rt.frames.nav_overrides.remove(&frame);
        detach_frame_realm(rt, frame);
    }
    let stale_navs: Vec<NodeId> = rt
        .realms
        .pending_nav_seq
        .keys()
        .copied()
        .filter(|&frame| connected_active_realm(rt, frame).is_none())
        .collect();
    for frame in stale_navs {
        rt.realms.cancel_pending_nav(frame);
    }
}

/// Tears down the in-heap browsing context attached to `frame` (and recursively
/// any nested in-heap iframes inside its document).
pub(crate) fn detach_frame_realm(rt: &mut JsRuntime, frame: NodeId) {
    rt.realms.cancel_pending_nav(frame);
    rt.frames.written_docs.remove(&frame);
    let Some(realm) = rt.realms.by_frame.remove(&frame) else {
        return;
    };
    detach_realm_by_id(rt, realm, Some(frame));
}

fn detach_realm_by_id(rt: &mut JsRuntime, realm: RealmId, frame: Option<NodeId>) {
    if realm == 0 {
        return;
    }
    // Collect any nested child realms first to avoid borrow conflicts.
    let nested: Vec<(NodeId, RealmId)> = rt
        .realms
        .by_frame
        .iter()
        .filter_map(|(&f, &r)| {
            rt.realms
                .meta(r)
                .filter(|m| m.parent_realm == Some(realm))
                .map(|_| (f, r))
        })
        .collect();
    for (child_frame, child_realm) in nested {
        rt.realms.cancel_pending_nav(child_frame);
        rt.realms.by_frame.remove(&child_frame);
        rt.frames.written_docs.remove(&child_frame);
        detach_realm_by_id(rt, child_realm, Some(child_frame));
    }

    if let Some(doc_root) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .map(|m| m.document_root)
    {
        crate::fullscreen::on_realm_detached(rt, doc_root);
    }

    let (global_obj, doc_obj, doc_root, parent_realm, frame_node) = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return;
        };
        if !slot.meta.active {
            return;
        }
        slot.meta.active = false;
        slot.meta.pending_parser_scripts.clear();
        slot.meta.written_insert_pos = 0;
        slot.meta.awaiting_script = None;
        slot.meta.executing_awaited_script = false;
        slot.meta.pending_async_scripts.clear();
        slot.meta.pending_remote_frames.clear();
        slot.meta.pending_in_heap_children.clear();
        slot.meta.awaiting_mirror_resources = false;
        slot.meta.mirror_resources_checked = false;
        slot.meta.fired_mirror_links.clear();
        slot.meta.external_stylesheets.clear();
        slot.meta.defer_finish_frame = None;
        rt.realms.active_child_count = rt.realms.active_child_count.saturating_sub(1);
        (
            slot.meta.global_obj,
            slot.meta.document_obj,
            slot.meta.document_root,
            slot.meta.parent_realm,
            slot.meta.frame_node,
        )
    };

    if let Some(f) = frame
        && rt.iframe_docs.get(&f) == Some(&doc_root)
    {
        rt.iframe_docs.remove(&f);
    }
    rt.clear_child_layout_metrics(realm);
    if let (Some(pr), Some(f)) = (parent_realm, frame.or(frame_node))
        && pr != 0
    {
        notify_parent_in_heap_child_done(rt, pr, f);
    }
    // Mark window.closed = true, window.frameElement = null, and document.defaultView = null.
    rt.set_prop_raw(global_obj, "closed", JsVal::Bool(true));
    rt.set_prop_raw(global_obj, "frameElement", JsVal::Null);
    if let Some(env) = rt.realms.meta(realm).map(|m| m.global_env) {
        if let Some(entry) = rt.envs[env.0].bindings.get_mut("closed") {
            entry.val = JsVal::Bool(true);
        }
        if let Some(entry) = rt.envs[env.0].bindings.get_mut("frameElement") {
            entry.val = JsVal::Null;
        }
    }
    let _ = doc_obj;
    // Cancel pending timers, rAF, idle, pointer capture, resize, and history tasks belonging to the discarded context.
    rt.release_disconnected_pointer_captures();
    rt.discard_realm_tasks(realm);
    if realm == rt.realms.current {
        rt.fonts.clear_web_faces();
    } else if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize)
        && let Some(saved) = slot.saved.as_mut()
    {
        saved.web_faces.clear();
    }
    rt.realms.pending_history.retain(|(r, _)| *r != realm);
    rt.realms.pending_hashchanges.retain(|(r, _, _)| *r != realm);
    rt.realms.pending_resizes.retain(|&r| r != realm);
}

fn initial_iframe_viewport(rt: &JsRuntime, frame: NodeId) -> (f32, f32) {
    if let Some(rect) = rt
        .view
        .layout
        .as_ref()
        .and_then(|l| l.node_bounds.get(&frame))
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return (rect.width, rect.height);
    }
    let parse_px = |raw: &str| -> Option<f32> {
        let s = raw.trim();
        let num = s.strip_suffix("px").unwrap_or(s).trim();
        num.parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)
    };
    let mut w = 300.0_f32;
    let mut h = 150.0_f32;
    if let Some(el) = rt.doc.as_element(frame) {
        if let Some(v) = el.get_attr("width").and_then(parse_px) {
            w = v;
        }
        if let Some(v) = el.get_attr("height").and_then(parse_px) {
            h = v;
        }
        if let Some(style) = el.get_attr("style") {
            for decl in style.split(';') {
                let Some((prop, val)) = decl.split_once(':') else {
                    continue;
                };
                let prop = prop.trim();
                if prop.eq_ignore_ascii_case("width")
                    && let Some(v) = parse_px(val)
                {
                    w = v;
                } else if prop.eq_ignore_ascii_case("height")
                    && let Some(v) = parse_px(val)
                {
                    h = v;
                }
            }
        }
    }
    (w, h)
}

/// Synchronizes every active in-heap child realm's viewport dimensions from its
/// parent layout tree (the main document's `rt.view.layout` for top-level children,
/// and the parent realm's remapped mirror `layout_tree` / `rt.node_bounds` for
/// nested iframes) so `innerWidth`/`innerHeight`/`matchMedia` and synchronous child
/// layout reflect the actual laid-out `<iframe>` box size at every nesting depth.
pub(crate) fn sync_in_heap_frame_viewports(rt: &mut JsRuntime) {
    if !rt.realms.has_children() {
        return;
    }
    let mut active: Vec<(u8, RealmId, NodeId, RealmId)> = rt
        .realms
        .slots
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(idx, slot)| {
            let slot = slot.as_ref()?;
            if !slot.meta.active {
                return None;
            }
            let frame = slot.meta.frame_node?;
            let parent = slot.meta.parent_realm.unwrap_or(0);
            Some((slot.meta.depth, idx as RealmId, frame, parent))
        })
        .collect();
    active.sort_by_key(|&(depth, realm, _, _)| (depth, realm));

    for (_, realm, frame, parent_realm) in active {
        let size = if parent_realm == 0 {
            rt.view
                .layout
                .as_ref()
                .and_then(|layout| layout.node_bounds.get(&frame))
                .map(|r| (r.width, r.height))
                .or_else(|| rt.node_bounds.get(&frame).map(|&(_, _, w, h)| (w, h)))
        } else {
            rt.realms
                .meta(parent_realm)
                .filter(|m| m.active)
                .and_then(|pm| {
                    let mirror_frame = pm.live_to_mirror.get(&frame)?;
                    let r = pm.layout_tree.as_ref()?.node_bounds.get(mirror_frame)?;
                    Some((r.width, r.height))
                })
                .or_else(|| rt.node_bounds.get(&frame).map(|&(_, _, w, h)| (w, h)))
        };
        let Some((w, h)) = size.filter(|(w, h)| w.is_finite() && h.is_finite()) else {
            continue;
        };
        let next_size = (w, h);
        let mut resized = false;
        let mut notify_resize = false;
        if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
            let prev_size = slot.meta.viewport_size;
            if prev_size != next_size {
                resized = true;
                slot.meta.layout_version = None;
                if (prev_size.0 - next_size.0).abs() > 0.5
                    || (prev_size.1 - next_size.1).abs() > 0.5
                {
                    notify_resize = true;
                }
            }
            slot.meta.viewport_size = next_size;
            if let Some(saved) = slot.saved.as_mut() {
                saved.viewport_size = next_size;
            }
        }
        if rt.realms.current == realm {
            rt.viewport_size = next_size;
        }
        if resized {
            rt.view.observers.dirty = true;
        }
        if notify_resize
            && !rt.realms.pending_resizes.contains(&realm)
            && rt.realms.pending_resizes.len() < MAX_IN_HEAP_MESSAGES
        {
            rt.realms.pending_resizes.push_back(realm);
        }
    }
}

/// Returns the first applicable HTML `<base href>` attribute inside `sub_doc`
/// in tree order (skipping `<template>` and `<noscript>` subtrees).
fn subdoc_base_href(doc: &Document, sub_doc: NodeId) -> Option<String> {
    let mut stack = Vec::new();
    let mut cur = doc.nodes[sub_doc.0].last_child;
    while let Some(c) = cur {
        stack.push(c);
        cur = doc.nodes[c.0].prev_sibling;
    }
    while let Some(id) = stack.pop() {
        if let Some(el) = doc.as_element(id) {
            if el.tag_name == "template" || el.tag_name == "noscript" {
                continue;
            }
            if el.namespace == ferrum_html::Namespace::Html
                && el.tag_name == "base"
                && let Some(href) = el.get_attr("href")
            {
                let trimmed = href.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
        }
        let mut child = doc.nodes[id.0].last_child;
        while let Some(c) = child {
            stack.push(c);
            child = doc.nodes[c.0].prev_sibling;
        }
    }
    None
}

/// Collects `<meta http-equiv="Content-Security-Policy">` directives inside
/// `sub_doc`'s `<head>` (matching `Tab::install_document`) and merges them on
/// top of `inherited`.
fn collect_subdoc_meta_csp(
    doc: &Document,
    sub_doc: NodeId,
    inherited: Option<CspPolicy>,
) -> Option<CspPolicy> {
    let mut csp = inherited;
    let head = doc
        .child_ids(sub_doc)
        .find(|&id| doc.as_element(id).is_some())
        .and_then(|html| {
            doc.child_ids(html)
                .find(|&id| doc.as_element(id).is_some_and(|e| e.tag_name == "head"))
        });
    if let Some(head) = head {
        for id in doc.element_children(head) {
            if let Some(el) = doc.as_element(id)
                && el.namespace == ferrum_html::Namespace::Html
                && el.tag_name == "meta"
                && el
                    .get_attr("http-equiv")
                    .is_some_and(|v| v.eq_ignore_ascii_case("content-security-policy"))
                && let Some(content) = el.get_attr("content")
            {
                csp.get_or_insert_with(CspPolicy::default).add_meta(content);
            }
        }
    }
    csp
}

/// Resolves a child document's effective base URL from its first `<base href>`
/// element against `fallback_base`, enforcing scheme navigation and CSP `base-uri`.
fn resolve_subdoc_base_url(
    rt: &JsRuntime,
    sub_doc: NodeId,
    fallback_base: &Url,
    csp: Option<&CspPolicy>,
) -> Url {
    subdoc_base_href(&rt.doc, sub_doc)
        .and_then(|bh| fallback_base.join(&bh).ok())
        .filter(|url| {
            fallback_base.allows_navigation_to(url)
                && rt.base_url.allows_navigation_to(url)
                && csp.is_none_or(|p| p.allows_url("base-uri", &rt.base_url, url))
        })
        .unwrap_or_else(|| fallback_base.clone())
}

/// Updates an active child realm's `document_base_url` from its current DOM `<base href>`.
pub(crate) fn update_child_base_url(rt: &mut JsRuntime, realm: RealmId) {
    if realm == 0 {
        return;
    }
    let Some((doc_root, parent_realm)) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .map(|m| (m.document_root, m.parent_realm.unwrap_or(0)))
    else {
        return;
    };
    let fallback = rt
        .realms
        .document_base_url_for(parent_realm, &rt.document_base_url)
        .clone();
    let child_csp = rt.realms.csp_for(realm, &rt.csp).cloned();
    let resolved = resolve_subdoc_base_url(rt, doc_root, &fallback, child_csp.as_ref());
    rt.realms
        .set_document_base_url_for(realm, resolved, &mut rt.document_base_url);
}

/// Recomputes an active child realm's combined CSP (parent + `<meta>` CSP) and
/// effective `document_base_url` (used on `document.open()`/`close()`).
pub(crate) fn update_child_csp_and_base_url(rt: &mut JsRuntime, realm: RealmId) {
    if realm == 0 {
        return;
    }
    let Some((doc_root, parent_realm)) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .map(|m| (m.document_root, m.parent_realm.unwrap_or(0)))
    else {
        return;
    };
    let inherited_csp = rt.realms.csp_for(parent_realm, &rt.csp).cloned();
    let combined_csp = collect_subdoc_meta_csp(&rt.doc, doc_root, inherited_csp);
    let fallback = rt
        .realms
        .document_base_url_for(parent_realm, &rt.document_base_url)
        .clone();
    let resolved = resolve_subdoc_base_url(rt, doc_root, &fallback, combined_csp.as_ref());
    rt.realms.set_csp_for(realm, combined_csp, &mut rt.csp);
    rt.realms
        .set_document_base_url_for(realm, resolved, &mut rt.document_base_url);
}

/// Adds a dynamically inserted `<meta http-equiv="Content-Security-Policy">`
/// directive to an active child realm's CSP.
pub(crate) fn add_child_meta_csp(rt: &mut JsRuntime, realm: RealmId, content: &str) {
    if realm == 0 || !rt.realms.is_active(realm) {
        return;
    }
    let mut csp = rt.realms.csp_for(realm, &rt.csp).cloned();
    csp.get_or_insert_with(CspPolicy::default).add_meta(content);
    rt.realms.set_csp_for(realm, csp, &mut rt.csp);
}

fn create_child_realm(
    rt: &mut JsRuntime,
    frame: NodeId,
    parent_realm: RealmId,
    doc_url: &str,
    scripts_allowed: bool,
    initial_html: Option<&str>,
    defer_finish_frame: Option<(NodeId, RealmId)>,
) -> Option<RealmId> {
    create_child_realm_named(
        rt,
        frame,
        parent_realm,
        doc_url,
        scripts_allowed,
        initial_html,
        defer_finish_frame,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_child_realm_named(
    rt: &mut JsRuntime,
    frame: NodeId,
    parent_realm: RealmId,
    doc_url: &str,
    scripts_allowed: bool,
    initial_html: Option<&str>,
    defer_finish_frame: Option<(NodeId, RealmId)>,
    preserved_name: Option<&str>,
) -> Option<RealmId> {
    // Reclaim any realms disconnected via unhooked paths before enforcing cap.
    if rt.realms.active_child_count >= MAX_ACTIVE_REALMS {
        prune_disconnected_frames(rt);
    }
    // Inherit ancestor sandbox scripting restrictions transitively.
    let scripts_allowed = scripts_allowed && rt.realms.scripts_allowed(parent_realm);
    let parent_depth = rt.realms.meta(parent_realm).map_or(0, |m| m.depth);
    if parent_depth >= MAX_REALM_DEPTH
        || rt.realms.active_child_count >= MAX_ACTIVE_REALMS
        || ferrum_platform::stack_is_low()
    {
        return None;
    }

    let new_id = if let Some(id) = rt.realms.free_ids.pop() {
        id
    } else {
        if rt.realms.slots.len() >= (u16::MAX as usize) - 1 {
            return None;
        }
        let id = rt.realms.slots.len() as RealmId;
        rt.realms.slots.push(None);
        id
    };

    // Compatibility mode never inherits from the embedding document: the
    // child document resolves it from its own content/origin (Chrome model).
    // An `about:srcdoc` document is always no-quirks (HTML §13.2.6.4.1); an
    // initial `about:blank` has no DOCTYPE and is therefore quirks.
    let sub_doc = if let Some(html) = initial_html {
        let doc_nid = rt.doc.alloc_node(NodeKind::Document);
        rt.doc.set_doc_meta(
            doc_nid,
            "text/html",
            doc_url,
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
        rt.doc.set_fixed_no_quirks(doc_nid, true);
        let parsed = ferrum_html::parse_html(html);
        for child in parsed.children(parsed.root()) {
            let imp = rt.doc.import_subtree(&parsed, child);
            rt.doc.set_subtree_owner_doc(imp, doc_nid);
            rt.doc.append_child(doc_nid, imp);
        }
        doc_nid
    } else {
        let doc_nid = create_blank_html_subdoc(rt, "");
        rt.doc.set_doc_meta(
            doc_nid,
            "text/html",
            doc_url,
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
        doc_nid
    };

    let parent_global = rt
        .realms
        .meta(parent_realm)
        .map_or(rt.realms.main_global_obj(), |m| m.global_obj);
    let top_val = rt.with_realm(0, |rt| {
        rt.get_prop(&JsVal::Object(rt.global_obj), "top")
            .unwrap_or(JsVal::Object(rt.global_obj))
    });
    let frame_el = wrap_dom_node(rt, frame);
    let inherited_csp = rt.realms.csp_for(parent_realm, &rt.csp).cloned();
    let child_csp = if initial_html.is_some() {
        collect_subdoc_meta_csp(&rt.doc, sub_doc, inherited_csp)
    } else {
        inherited_csp
    };
    let inherited_base = rt.with_realm(parent_realm, |rt| rt.document_base_url.clone());
    let child_base = if initial_html.is_some() {
        resolve_subdoc_base_url(rt, sub_doc, &inherited_base, child_csp.as_ref())
    } else {
        inherited_base
    };

    let initial_doc_gen = rt.doc.tree_mutation_generation(sub_doc);
    let initial_vp = initial_iframe_viewport(rt, frame);

    // Install placeholder slot for new_id before switching into it.
    let generation = rt.realms.next_generation;
    rt.realms.next_generation = rt.realms.next_generation.wrapping_add(1).max(1);
    rt.realms.slots[new_id as usize] = Some(RealmSlot {
        meta: RealmMeta {
            global_obj: ObjId::new(0),
            global_env: EnvId(0),
            location: ObjId::new(0),
            document_root: sub_doc,
            document_obj: ObjId::new(0),
            frame_node: Some(frame),
            parent_realm: Some(parent_realm),
            depth: parent_depth.saturating_add(1),
            generation,
            active: true,
            scripts_allowed,
            dcl_completed: false,
            load_completed: false,
            initial_doc_gen,
            viewport_size: initial_vp,
            content_size: (0.0, 0.0),
            layout_version: None,
            layout_nodes: Vec::new(),
            layout_tree: None,
            live_to_mirror: HashMap::new(),
            mirror_to_live: HashMap::new(),
            mirror_doc: None,
            mirror_styles: None,
            mirror_svg_sprites: None,
            external_stylesheets: Vec::new(),
            doc_url: doc_url.to_owned(),
            pending_parser_scripts: VecDeque::new(),
            written_insert_pos: 0,
            awaiting_script: None,
            executing_awaited_script: false,
            pending_async_scripts: HashSet::new(),
            pending_remote_frames: HashSet::new(),
            pending_in_heap_children: HashSet::new(),
            awaiting_mirror_resources: false,
            mirror_resources_checked: false,
            awaiting_mirror_styles: false,
            mirror_styles_settled: false,
            style_barrier_gen: 0,
            settled_mirror_styles: HashSet::new(),
            autofocus_candidates: Some(HashSet::new()),
            fired_mirror_links: HashMap::new(),
            defer_finish_frame,
        },
        saved: Some(Box::new(RealmIntrinsics::empty(child_base, initial_vp, child_csp))),
    });
    rt.realms.by_doc.insert(sub_doc, new_id);

    let saved_realm = rt.realms.current;
    // Prevent GC from running while new_id is half-constructed.
    rt.call_depth += 1;
    rt.switch_realm(new_id);
    rt.init_realm_intrinsics();

    // Wire same-origin browsing context links.
    let frame_name = preserved_name
        .map(str::to_owned)
        .unwrap_or_else(|| rt.doc.get_attribute(frame, "name").unwrap_or_default());
    rt.set_global("name", JsVal::str(frame_name));
    rt.set_global("parent", JsVal::Object(parent_global));
    rt.set_global("top", top_val);
    rt.set_global("frameElement", frame_el);
    rt.set_global("closed", JsVal::Bool(false));

    let global_obj = rt.global_obj;
    let global_env = rt.global_env;
    let location = rt.location;
    let doc_obj = match wrap_dom_node(rt, sub_doc) {
        JsVal::Object(id) => id,
        _ => ObjId::new(0),
    };
    if doc_obj.0 != 0 && initial_html.is_some() {
        rt.set_prop_raw(doc_obj, "readyState", JsVal::str("loading"));
    }

    if let Some(Some(slot)) = rt.realms.slots.get_mut(new_id as usize) {
        slot.meta.global_obj = global_obj;
        slot.meta.global_env = global_env;
        slot.meta.location = location;
        slot.meta.document_obj = doc_obj;
    }
    rt.realms.global_by_obj.insert(global_obj, new_id);
    rt.realms.location_by_obj.insert(location, new_id);
    rt.realms.by_frame.insert(frame, new_id);
    rt.realms.active_child_count += 1;
    rt.iframe_docs.insert(frame, sub_doc);
    rt.frames.restricted.remove(&frame);
    rt.call_depth -= 1;

    // Connect nested blank and srcdoc iframes and execute scripts in newly parsed srcdoc.
    if initial_html.is_some() {
        connect_subdoc_iframes(rt, sub_doc, new_id);
        let _ = run_parsed_subdoc_scripts(rt, sub_doc, new_id, defer_finish_frame);
    }

    rt.switch_realm(saved_realm);
    Some(new_id)
}

/// Allocates an inactive (`active: false`, `scripts_allowed: false`) intrinsic realm
/// associated with a mirrored same-origin child `Tab` document `sub_doc` so DOM wrappers,
/// constructors (`win.Element`, `win.Document`, `win.TypeError`, `win.DOMException`),
/// and WebIDL exceptions belong to a distinct per-frame realm matching `win.*`.
pub(crate) fn create_mirror_realm(
    rt: &mut JsRuntime,
    sub_doc: NodeId,
    url: &Url,
    base_url: &Url,
) -> Option<RealmId> {
    create_unframed_realm(rt, RealmDocument::Mirror(sub_doc), url, base_url)
}

enum RealmDocument {
    Mirror(NodeId),
    #[cfg(feature = "conformance")]
    Test262,
}

/// Test cases run in a single heap so references can cross realm boundaries.
/// They have no parent frame, no navigation, and retain the host's offline CSP.
#[cfg(feature = "conformance")]
pub(crate) fn create_test_realm(rt: &mut JsRuntime) -> Option<RealmId> {
    if rt.realms.active_child_count >= MAX_ACTIVE_REALMS {
        return None;
    }
    let url = rt.base_url.clone();
    create_unframed_realm(rt, RealmDocument::Test262, &url, &url)
}

fn create_unframed_realm(
    rt: &mut JsRuntime,
    document: RealmDocument,
    url: &Url,
    base_url: &Url,
) -> Option<RealmId> {
    if ferrum_platform::stack_is_low() {
        return None;
    }
    let new_id = if let Some(id) = rt.realms.free_ids.pop() {
        id
    } else {
        if rt.realms.slots.len() >= 128 {
            return None;
        }
        let id = rt.realms.slots.len() as RealmId;
        rt.realms.slots.push(None);
        id
    };
    let (sub_doc, parent_realm, active, csp) = match document {
        RealmDocument::Mirror(doc) => (doc, Some(0), false, None),
        #[cfg(feature = "conformance")]
        RealmDocument::Test262 => (create_blank_html_subdoc(rt, ""), None, true, rt.csp.clone()),
    };
    let initial_vp = rt.viewport_size;
    let initial_doc_gen = rt.doc.tree_mutation_generation(sub_doc);
    let generation = rt.realms.next_generation;
    rt.realms.next_generation = rt.realms.next_generation.wrapping_add(1).max(1);
    rt.realms.slots[new_id as usize] = Some(RealmSlot {
        meta: RealmMeta {
            global_obj: ObjId::new(0),
            global_env: EnvId(0),
            location: ObjId::new(0),
            document_root: sub_doc,
            document_obj: ObjId::new(0),
            frame_node: None,
            parent_realm,
            depth: u8::from(parent_realm.is_some()),
            generation,
            active,
            scripts_allowed: active,
            dcl_completed: true,
            load_completed: true,
            initial_doc_gen,
            viewport_size: initial_vp,
            content_size: (0.0, 0.0),
            layout_version: None,
            layout_nodes: Vec::new(),
            layout_tree: None,
            live_to_mirror: HashMap::new(),
            mirror_to_live: HashMap::new(),
            mirror_doc: None,
            mirror_styles: None,
            mirror_svg_sprites: None,
            external_stylesheets: Vec::new(),
            doc_url: url.to_string(),
            pending_parser_scripts: VecDeque::new(),
            written_insert_pos: 0,
            awaiting_script: None,
            executing_awaited_script: false,
            pending_async_scripts: HashSet::new(),
            pending_remote_frames: HashSet::new(),
            pending_in_heap_children: HashSet::new(),
            awaiting_mirror_resources: false,
            mirror_resources_checked: false,
            awaiting_mirror_styles: false,
            mirror_styles_settled: false,
            style_barrier_gen: 0,
            settled_mirror_styles: HashSet::new(),
            autofocus_candidates: Some(HashSet::new()),
            fired_mirror_links: HashMap::new(),
            defer_finish_frame: None,
        },
        saved: Some(Box::new(RealmIntrinsics::empty(
            base_url.clone(),
            initial_vp,
            csp,
        ))),
    });
    rt.realms.by_doc.insert(sub_doc, new_id);

    let saved_realm = rt.realms.current;
    rt.call_depth += 1;
    rt.switch_realm(new_id);
    rt.init_realm_intrinsics();

    let global_obj = rt.global_obj;
    let global_env = rt.global_env;
    let location = rt.location;
    let doc_obj = match wrap_dom_node(rt, sub_doc) {
        JsVal::Object(id) => id,
        _ => ObjId::new(0),
    };
    if doc_obj.0 != 0 {
        let proto = Some(crate::interfaces::prototype_for(rt, sub_doc));
        rt.heap[doc_obj.0].set_proto(proto);
    }
    if let Some(Some(slot)) = rt.realms.slots.get_mut(new_id as usize) {
        slot.meta.global_obj = global_obj;
        slot.meta.global_env = global_env;
        slot.meta.location = location;
        slot.meta.document_obj = doc_obj;
    }
    rt.realms.global_by_obj.insert(global_obj, new_id);
    rt.realms.location_by_obj.insert(location, new_id);
    if active {
        rt.realms.active_child_count += 1;
    }
    rt.call_depth -= 1;
    rt.switch_realm(saved_realm);
    Some(new_id)
}

pub(crate) fn update_mirror_realm_url(rt: &mut JsRuntime, realm: RealmId, url: &Url) {
    if realm == 0 {
        return;
    }
    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
        slot.meta.doc_url = url.to_string();
    }
    rt.realms
        .set_document_base_url_for(realm, url.clone(), &mut rt.document_base_url);
}

/// Connects blank (`about:blank` / empty `src`), nested `srcdoc`, and tracks
/// host-backed remote `<iframe>` elements inside an in-heap child document.
pub(crate) fn connect_subdoc_iframes(rt: &mut JsRuntime, sub_doc: NodeId, parent_realm: RealmId) {
    let nested_iframes = connected_iframes_in(&rt.doc, sub_doc);
    for nested in nested_iframes {
        if rt.frames.opaque
            || !sandbox_allows(&rt.doc, nested, "allow-same-origin")
            || !sandbox_allows_chain(rt, parent_realm, "allow-same-origin")
        {
            rt.frames.restricted.insert(nested);
            if rt.frames.host_managed {
                rt.realms.track_remote_frame(parent_realm, nested);
                rt.doc.mark_dirty();
            }
            continue;
        }
        if let Some(html) = rt.doc.get_attribute(nested, "srcdoc") {
            if rt.realms.realm_for_frame(nested).is_none() {
                let scripts_allowed = sandbox_allows(&rt.doc, nested, "allow-scripts");
                if create_child_realm(
                    rt,
                    nested,
                    parent_realm,
                    "about:blank",
                    scripts_allowed,
                    None,
                    None,
                )
                .is_some()
                {
                    rt.realms.queue_nav(nested, PendingNav::Srcdoc(html));
                }
            }
        } else if is_blank_iframe_spec(&rt.doc, nested) {
            let _ = ensure_blank_iframe(rt, nested, parent_realm);
        } else {
            if is_restricted_iframe(rt, nested) {
                rt.frames.restricted.insert(nested);
            } else {
                rt.frames.restricted.remove(&nested);
            }
            if rt.frames.host_managed {
                rt.realms.track_remote_frame(parent_realm, nested);
                rt.doc.mark_dirty();
            }
        }
    }
}

/// Returns all host-backed (non-in-heap) `<iframe>` descendants inside active
/// in-heap child documents so `Tab::discover_frames()` can embed them as live
/// child `Tab`s with inherited sandbox policy and scripting enabled.
pub(crate) fn in_heap_remote_frames(rt: &JsRuntime) -> Vec<InHeapRemoteFrame> {
    let mut out = Vec::new();
    for realm_idx in 1..rt.realms.slots.len() {
        let Some(Some(slot)) = rt.realms.slots.get(realm_idx) else {
            continue;
        };
        if !slot.meta.active {
            continue;
        }
        let parent_realm = realm_idx as RealmId;
        let doc_root = slot.meta.document_root;
        let depth = slot.meta.depth;
        let scripts_allowed = slot.meta.scripts_allowed;
        let opaque = !sandbox_allows_chain(rt, parent_realm, "allow-same-origin");
        let no_forms = !sandbox_allows_chain(rt, parent_realm, "allow-forms");
        let base_url = rt
            .realms
            .document_base_url_for(parent_realm, &rt.document_base_url)
            .clone();
        let csp = rt.realms.csp_for(parent_realm, &rt.csp).cloned();
        // Walk up to the top-level (realm 0) ancestor `<iframe>` hosting the visual mirror.
        let mut cur = parent_realm;
        let mut root_frame = slot.meta.frame_node;
        for _ in 0..=MAX_REALM_DEPTH {
            let Some(m) = rt.realms.meta(cur) else {
                break;
            };
            if m.parent_realm == Some(0) {
                root_frame = m.frame_node;
                break;
            }
            if let Some(p) = m.parent_realm {
                cur = p;
            } else {
                break;
            }
        }
        let Some(root_in_heap_frame) = root_frame else {
            continue;
        };
        for frame in connected_iframes_in(&rt.doc, doc_root) {
            if rt.realms.owns_frame(frame) {
                continue;
            }
            out.push(InHeapRemoteFrame {
                frame,
                parent_realm,
                base_url: base_url.clone(),
                csp: csp.clone(),
                depth,
                scripts_allowed,
                opaque,
                no_forms,
                root_in_heap_frame,
            });
        }
    }
    out
}

/// Marks a host-backed remote descendant `<iframe>` inside an in-heap child realm
/// as loaded/completed so its owning child realm can finish its `window.load`.
pub(crate) fn on_nested_remote_frame_done(rt: &mut JsRuntime, frame: NodeId) {
    let mut completed_realms = Vec::new();
    for realm_idx in 1..rt.realms.slots.len() {
        if let Some(Some(slot)) = rt.realms.slots.get_mut(realm_idx)
            && slot.meta.active
            && slot.meta.pending_remote_frames.remove(&frame)
        {
            completed_realms.push(realm_idx as RealmId);
        }
    }
    for realm in completed_realms {
        let parser_done = rt.realms.meta(realm).is_some_and(|m| {
            m.awaiting_script.is_none() && m.pending_parser_scripts.is_empty()
        });
        if parser_done {
            let _ = finish_child_document_lifecycle(rt, realm);
        }
    }
}

/// Clears any `pending_remote_frames` entries that were not embedded as pending
/// host children (e.g. blocked by `MAX_DEPTH`/`MAX_FRAMES` or invalid `src`).
pub(crate) fn reconcile_pending_remote_frames(rt: &mut JsRuntime, active_pending: &HashSet<NodeId>) {
    let mut completed_realms = Vec::new();
    for realm_idx in 1..rt.realms.slots.len() {
        if let Some(Some(slot)) = rt.realms.slots.get_mut(realm_idx)
            && slot.meta.active
            && !slot.meta.pending_remote_frames.is_empty()
        {
            let before = slot.meta.pending_remote_frames.len();
            slot.meta
                .pending_remote_frames
                .retain(|f| active_pending.contains(f));
            if slot.meta.pending_remote_frames.len() != before
                && slot.meta.pending_remote_frames.is_empty()
            {
                completed_realms.push(realm_idx as RealmId);
            }
        }
    }
    for realm in completed_realms {
        let parser_done = rt.realms.meta(realm).is_some_and(|m| {
            m.awaiting_script.is_none() && m.pending_parser_scripts.is_empty()
        });
        if parser_done {
            let _ = finish_child_document_lifecycle(rt, realm);
        }
    }
}

fn subdoc_has_load_blocking_resources(
    doc: &Document,
    sub_doc: NodeId,
    skip_noscript: bool,
    vp: ferrum_css::MediaViewport,
) -> bool {
    for nid in doc.descendant_ids(sub_doc) {
        let Some(el) = doc.as_element(nid) else {
            continue;
        };
        if doc.ancestors(nid).iter().any(|&a| {
            doc.as_element(a).is_some_and(|ae| {
                ae.tag_name == "template" || (skip_noscript && ae.tag_name == "noscript")
            })
        }) {
            continue;
        }
        match el.tag_name.as_str() {
            "link" => {
                if el.get_attr("disabled").is_none()
                    && el.get_attr("href").is_some_and(|h| !h.trim().is_empty())
                    && el.get_attr("rel").is_some_and(|rel| {
                        rel.split_ascii_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                    })
                    && el.get_attr("media").is_none_or(|m| {
                        let m = m.trim();
                        m.is_empty() || ferrum_css::parser::matches_media_query(m, vp)
                    })
                {
                    return true;
                }
            }
            "img" => {
                if el
                    .get_attr("loading")
                    .is_some_and(|v| v.eq_ignore_ascii_case("lazy"))
                {
                    continue;
                }
                if el.get_attr("src").is_some_and(|s| !s.trim().is_empty())
                    || el.get_attr("srcset").is_some_and(|s| !s.trim().is_empty())
                {
                    return true;
                }
                if let Some(parent) = doc.nodes.get(nid.0).and_then(|n| n.parent)
                    && doc.as_element(parent).is_some_and(|p| p.tag_name == "picture")
                    && doc.element_children(parent).into_iter().any(|c| {
                        doc.as_element(c).is_some_and(|ce| {
                            ce.tag_name == "source"
                                && ce.get_attr("srcset").is_some_and(|s| !s.trim().is_empty())
                        })
                    })
                {
                    return true;
                }
            }
            "input" => {
                if el
                    .get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("image"))
                    && el.get_attr("src").is_some_and(|s| !s.trim().is_empty())
                {
                    return true;
                }
            }
            "style" => {
                if doc.text_content(nid).to_ascii_lowercase().contains("@import") {
                    return true;
                }
            }
            "image" if el.namespace == ferrum_html::Namespace::Svg => {
                if el
                    .get_attr("href")
                    .or_else(|| el.get_attr("xlink:href"))
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    return true;
                }
            }
            "use" if el.namespace == ferrum_html::Namespace::Svg => {
                if el
                    .get_attr("href")
                    .or_else(|| el.get_attr("xlink:href"))
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty() && !s.starts_with('#'))
                {
                    return true;
                }
            }
            "object" => {
                if el.get_attr("data").is_some_and(|s| !s.trim().is_empty()) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Resumes in-heap child realms waiting on visual-mirror script-blocking
/// stylesheets or load-blocking resources once their mirror `Tab`s settle.
pub(crate) fn reconcile_mirror_resources(
    rt: &mut JsRuntime,
    loading_mirror_realms: &HashSet<RealmId>,
    loading_css_mirror_realms: &HashSet<RealmId>,
    installed_mirror_gens: &HashMap<RealmId, u64>,
) {
    let mut style_ready_realms = Vec::new();
    for realm_idx in 1..rt.realms.slots.len() {
        let realm = realm_idx as RealmId;
        let ready = {
            let Some(Some(slot)) = rt.realms.slots.get_mut(realm_idx) else {
                continue;
            };
            if !slot.meta.active || !slot.meta.awaiting_mirror_styles {
                continue;
            }
            if installed_mirror_gens
                .get(&realm)
                .is_some_and(|&g| g >= slot.meta.style_barrier_gen)
                && !loading_css_mirror_realms.contains(&realm)
            {
                slot.meta.mirror_styles_settled = true;
            }
            if slot.meta.mirror_styles_settled {
                true
            } else if let Some(ChildParserScript::WaitForStyles(links)) =
                slot.meta.pending_parser_scripts.front()
            {
                let sub_doc = slot.meta.document_root;
                links.iter().all(|&lid| {
                    rt.doc.composed_root(lid) != sub_doc
                        || rt
                            .doc
                            .as_element(lid)
                            .is_some_and(|e| e.get_attr("disabled").is_some())
                        || slot.meta.settled_mirror_styles.contains(&lid)
                })
            } else {
                true
            }
        };
        if ready {
            if let Some(Some(slot)) = rt.realms.slots.get_mut(realm_idx) {
                slot.meta.awaiting_mirror_styles = false;
            }
            style_ready_realms.push(realm);
        }
    }
    for realm in style_ready_realms {
        if advance_child_parser_scripts(rt, realm) {
            let _ = finish_child_document_lifecycle(rt, realm);
        }
    }

    let pending_images = if rt.realms.slots.len() > 1 {
        rt.pending_image_realms()
    } else {
        HashSet::new()
    };
    let mut ready_realms = Vec::new();
    for realm_idx in 1..rt.realms.slots.len() {
        let realm = realm_idx as RealmId;
        if let Some(Some(slot)) = rt.realms.slots.get_mut(realm_idx)
            && slot.meta.active
            && slot.meta.awaiting_mirror_resources
            && installed_mirror_gens.contains_key(&realm)
            && !loading_mirror_realms.contains(&realm)
            && !pending_images.contains(&realm)
        {
            slot.meta.awaiting_mirror_resources = false;
            ready_realms.push(realm);
        }
    }
    for realm in ready_realms {
        let parser_done = rt.realms.meta(realm).is_some_and(|m| {
            m.awaiting_script.is_none()
                && !m.awaiting_mirror_styles
                && m.pending_parser_scripts.is_empty()
        });
        if parser_done {
            let _ = finish_child_document_lifecycle(rt, realm);
        }
    }
}

fn notify_parent_in_heap_child_done(rt: &mut JsRuntime, parent_realm: RealmId, frame: NodeId) {
    if parent_realm == 0 {
        return;
    }
    let should_resume = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(parent_realm as usize) else {
            return;
        };
        if !slot.meta.active {
            return;
        }
        slot.meta.pending_in_heap_children.remove(&frame)
            && slot.meta.dcl_completed
            && !slot.meta.load_completed
            && slot.meta.awaiting_script.is_none()
            && slot.meta.pending_parser_scripts.is_empty()
    };
    if should_resume {
        let _ = finish_child_document_lifecycle(rt, parent_realm);
    }
}

fn set_child_ready_state(rt: &mut JsRuntime, doc_root: NodeId, doc_obj: ObjId, state: &str) {
    if doc_obj.0 == 0 {
        return;
    }
    let current = rt.heap[doc_obj.0]
        .props
        .get("readyState")
        .and_then(|slot| match &slot.value {
            JsVal::Str(s) => Some(s.as_ref()),
            _ => None,
        });
    if current == Some(state) || (state == "interactive" && current == Some("complete")) {
        return;
    }
    rt.set_prop_raw(doc_obj, "readyState", JsVal::str(state));
    if state != "loading" {
        let _ = dispatch_dom_event(
            rt,
            Some(doc_root),
            DomEventInit {
                event_type: String::from("readystatechange"),
                ..Default::default()
            },
        );
    }
}

/// Completes a child document's load lifecycle in two HTML5 phases:
/// 1. `DOMContentLoaded` (`readyState = "interactive"`, `readystatechange`, then
///    `DOMContentLoaded` on the child document, draining nested in-heap iframe
///    navigations) — never blocked by `async` external scripts.
/// 2. Window & iframe `load` (`readyState = "complete"`, `readystatechange`, then
///    `load` on the child window including `window.onload` / `<body onload>`, then
///    `load` on the parent `<iframe>`) — deferred until all outstanding `async`
///    child scripts and load-blocking resources have completed.
/// Returns `true` if phase 2 (`load`) completed, or `false` if waiting on async scripts.
pub(crate) fn finish_child_document_lifecycle(rt: &mut JsRuntime, realm: RealmId) -> bool {
    let dcl_target = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return false;
        };
        if !slot.meta.active
            || slot.meta.awaiting_script.is_some()
            || slot.meta.awaiting_mirror_styles
            || !slot.meta.pending_parser_scripts.is_empty()
        {
            return false;
        }
        if !slot.meta.dcl_completed {
            slot.meta.dcl_completed = true;
            let candidates = slot.meta.autofocus_candidates.take();
            Some((
                slot.meta.document_root,
                slot.meta.document_obj,
                slot.meta.frame_node,
                slot.meta.scripts_allowed,
                candidates,
            ))
        } else {
            None
        }
    };
    if let Some((doc_root, doc_obj, frame_node, scripts_allowed, candidates)) = dcl_target {
        if let Some(candidates) = candidates
            && (rt.focused_node.is_none() || rt.focused_node == frame_node)
            && let Some(af) = crate::focus::find_autofocus_target(
                rt, doc_root, &candidates, rt.scripting_enabled && scripts_allowed,
            )
        {
            rt.focused_node = Some(af);
            rt.focus_changed = true;
            rt.doc.mark_tree_mutated(af);
            rt.doc.mark_dirty();
        }
        rt.with_realm(realm, |rt| {
            set_child_ready_state(rt, doc_root, doc_obj, "interactive");
            if !rt.realms.is_active(realm) {
                return;
            }
            let _ = dispatch_dom_event(
                rt,
                Some(doc_root),
                DomEventInit {
                    event_type: String::from("DOMContentLoaded"),
                    bubbles: true,
                    ..Default::default()
                },
            );
        });
        if !rt.realms.is_active(realm) {
            return false;
        }
        drain_subdoc_pending_navs(rt, realm);
        if !rt.realms.is_active(realm) {
            return false;
        }
    }

    let check_mirror_resources = {
        let Some(Some(slot)) = rt.realms.slots.get(realm as usize) else {
            return false;
        };
        if !slot.meta.active || slot.meta.load_completed {
            return true;
        }
        (rt.frames.host_managed && !slot.meta.mirror_resources_checked).then_some((
            slot.meta.document_root,
            rt.scripting_enabled && slot.meta.scripts_allowed,
            slot.meta.viewport_size,
        ))
    };
    if let Some((doc_root, skip_noscript, vp_size)) = check_mirror_resources {
        let vp = ferrum_css::MediaViewport {
            width: vp_size.0.max(1.0),
            height: vp_size.1.max(1.0),
            dark_mode: rt.dark_mode,
            reduced_motion: rt.reduced_motion,
        };
        let has_blocking = subdoc_has_load_blocking_resources(&rt.doc, doc_root, skip_noscript, vp);
        if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
            slot.meta.mirror_resources_checked = true;
            if has_blocking {
                slot.meta.awaiting_mirror_resources = true;
            }
        }
        if has_blocking {
            rt.doc.mark_dirty();
            return false;
        }
    }

    let load_target = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return false;
        };
        if !slot.meta.active || slot.meta.load_completed {
            return true;
        }
        if !slot.meta.pending_async_scripts.is_empty()
            || !slot.meta.pending_remote_frames.is_empty()
            || !slot.meta.pending_in_heap_children.is_empty()
            || slot.meta.awaiting_script.is_some()
            || !slot.meta.pending_parser_scripts.is_empty()
            || slot.meta.awaiting_mirror_resources
        {
            return false;
        }
        slot.meta.load_completed = true;
        (
            slot.meta.document_root,
            slot.meta.document_obj,
            slot.meta.defer_finish_frame.take(),
            slot.meta.parent_realm,
            slot.meta.frame_node,
        )
    };
    let (doc_root, doc_obj, finish_frame, parent_realm, frame_node) = load_target;
    rt.with_realm(realm, |rt| {
        set_child_ready_state(rt, doc_root, doc_obj, "complete");
        if !rt.realms.is_active(realm) {
            return;
        }
        let _ = dispatch_dom_event(
            rt,
            None,
            DomEventInit {
                event_type: String::from("load"),
                bubbles: false,
                ..Default::default()
            },
        );
    });
    rt.doc.mark_dirty();
    if let Some((frame, pr)) = finish_frame
        && rt.realms.realm_for_frame(frame) == Some(realm)
        && rt.realms.is_active(pr)
    {
        rt.with_realm(pr, |rt| {
            dispatch_dom_event(
                rt,
                Some(frame),
                DomEventInit {
                    event_type: String::from("load"),
                    ..Default::default()
                },
            );
        });
    }
    if let (Some(pr), Some(f)) = (parent_realm, frame_node)
        && pr != 0
    {
        notify_parent_in_heap_child_done(rt, pr, f);
    }
    true
}

fn process_pending_nav(rt: &mut JsRuntime, frame: NodeId, seq: u64, nav: PendingNav) -> bool {
    if rt.realms.pending_nav_seq.get(&frame) != Some(&seq) {
        return false;
    }
    rt.realms.pending_nav_seq.remove(&frame);
    let Some(parent_realm) = connected_active_realm(rt, frame) else {
        return false;
    };
    if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        detach_frame_realm(rt, frame);
        rt.frames.restricted.insert(frame);
        return false;
    }
    match nav {
        PendingNav::BlankLoad => {
            let Some(child_realm) = rt.realms.realm_for_frame(frame) else {
                return false;
            };
            let already_loaded = rt
                .realms
                .meta(child_realm)
                .is_some_and(|m| m.load_completed);
            if !already_loaded
                && let Some(Some(slot)) = rt.realms.slots.get_mut(child_realm as usize)
            {
                slot.meta.defer_finish_frame = Some((frame, parent_realm));
            }
            if finish_child_document_lifecycle(rt, child_realm)
                && already_loaded
                && rt.realms.realm_for_frame(frame) == Some(child_realm)
                && rt.realms.is_active(parent_realm)
            {
                rt.with_realm(parent_realm, |rt| {
                    dispatch_dom_event(
                        rt,
                        Some(frame),
                        DomEventInit {
                            event_type: String::from("load"),
                            ..Default::default()
                        },
                    );
                });
            }
            true
        }
        PendingNav::ResetToBlank(doc_url) => {
            let prev_name = rt
                .realms
                .realm_for_frame(frame)
                .and_then(|r| crate::frames::window_name_for_realm(rt, r));
            detach_frame_realm(rt, frame);
            let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
            if let Some(child_realm) = create_child_realm_named(
                rt,
                frame,
                parent_realm,
                &doc_url,
                scripts_allowed,
                None,
                Some((frame, parent_realm)),
                prev_name.as_deref(),
            ) {
                rt.doc.mark_dirty();
                let _ = finish_child_document_lifecycle(rt, child_realm);
                return true;
            }
            false
        }
        PendingNav::Srcdoc(html) => {
            let prev_name = rt
                .realms
                .realm_for_frame(frame)
                .and_then(|r| crate::frames::window_name_for_realm(rt, r));
            detach_frame_realm(rt, frame);
            let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
            if let Some(child_realm) = create_child_realm_named(
                rt,
                frame,
                parent_realm,
                "about:srcdoc",
                scripts_allowed,
                Some(&html),
                Some((frame, parent_realm)),
                prev_name.as_deref(),
            ) {
                rt.doc.mark_dirty();
                let waiting_parser = rt
                    .realms
                    .meta(child_realm)
                    .is_some_and(|m| {
                        m.awaiting_script.is_some()
                            || m.awaiting_mirror_styles
                            || !m.pending_parser_scripts.is_empty()
                    });
                if !waiting_parser {
                    let _ = finish_child_document_lifecycle(rt, child_realm);
                    rt.doc.mark_dirty();
                }
                return true;
            }
            false
        }
    }
}

fn drain_subdoc_pending_navs(rt: &mut JsRuntime, parent_realm: RealmId) {
    if ferrum_platform::stack_is_low() {
        return;
    }
    let Some(doc_root) = rt.realms.meta(parent_realm).map(|m| m.document_root) else {
        return;
    };
    for _ in 0..8 {
        if rt.realms.pending_navs.is_empty() || !rt.realms.is_active(parent_realm) {
            break;
        }
        let mut deferred = VecDeque::new();
        let mut matching = Vec::new();
        while let Some(item) = rt.realms.pending_navs.pop_front() {
            if rt.doc.composed_root(item.0) == doc_root {
                matching.push(item);
            } else {
                deferred.push_back(item);
            }
        }
        rt.realms.pending_navs = deferred;
        if matching.is_empty() {
            break;
        }
        for (frame, seq, nav) in matching {
            if !rt.realms.is_active(parent_realm) {
                break;
            }
            let _ = process_pending_nav(rt, frame, seq, nav);
        }
    }
    // Track any nested in-heap child iframes in `doc_root` that are still loading
    // (e.g. awaiting external scripts, remote descendants, or deeper in-heap children)
    // so `parent_realm`'s `window.load` and `iframe.load` wait until they finish.
    if rt.realms.is_active(parent_realm) {
        let unfinished: Vec<NodeId> = connected_iframes_in(&rt.doc, doc_root)
            .into_iter()
            .filter(|&frame| {
                rt.realms.pending_nav_seq.contains_key(&frame)
                    || rt
                        .realms
                        .realm_for_frame(frame)
                        .and_then(|r| rt.realms.meta(r))
                        .is_some_and(|m| m.active && !m.load_completed)
            })
            .collect();
        if !unfinished.is_empty()
            && let Some(Some(slot)) = rt.realms.slots.get_mut(parent_realm as usize)
            && slot.meta.active
            && !slot.meta.load_completed
        {
            slot.meta.pending_in_heap_children.extend(unfinished);
        }
    }
}

/// Updates the document URL metadata and `Location` properties for an in-heap child realm.
pub(crate) fn set_child_doc_url(rt: &mut JsRuntime, realm: RealmId, url: String) {
    let loc = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return;
        };
        slot.meta.doc_url = url.clone();
        slot.meta.location
    };
    if loc.0 == 0 {
        return;
    }
    let (without_hash, hash) = match url.split_once('#') {
        Some((b, f)) => (b, format!("#{f}")),
        None => (url.as_str(), String::new()),
    };
    let (base_part, search) = match without_hash.split_once('?') {
        Some((b, q)) => (b, format!("?{q}")),
        None => (without_hash, String::new()),
    };
    let pathname = base_part.strip_prefix("about:").unwrap_or(base_part);
    rt.set_prop_raw(loc, "href", JsVal::str(&url));
    rt.set_prop_raw(loc, "origin", JsVal::str("null"));
    rt.set_prop_raw(loc, "protocol", JsVal::str("about:"));
    rt.set_prop_raw(loc, "host", JsVal::str(""));
    rt.set_prop_raw(loc, "hostname", JsVal::str(""));
    rt.set_prop_raw(loc, "pathname", JsVal::str(pathname));
    rt.set_prop_raw(loc, "search", JsVal::str(search));
    rt.set_prop_raw(loc, "hash", JsVal::str(hash));
    rt.set_prop_raw(loc, "port", JsVal::str(""));
}

/// Reloads an in-heap child browsing context (`location.reload()` / `history.go(0)`).
pub(crate) fn reload_location(rt: &mut JsRuntime, realm: RealmId) -> Result<(), JsVal> {
    if realm == 0 {
        rt.pending_reload = true;
        return Ok(());
    }
    let Some((frame, doc_url)) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .and_then(|m| m.frame_node.map(|f| (f, m.doc_url.clone())))
    else {
        return Ok(());
    };
    if doc_url.starts_with("about:srcdoc")
        && let Some(html) = rt.doc.get_attribute(frame, "srcdoc")
    {
        rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
    } else {
        rt.realms
            .queue_nav(frame, PendingNav::ResetToBlank(String::from("about:blank")));
    }
    Ok(())
}

/// Resolves a URL fragment within an active in-heap child document and scrolls
/// both the live child realm (`scrollY`) and its visual mirror to the target.
pub(crate) fn scroll_child_realm_to_fragment(rt: &mut JsRuntime, realm: RealmId, frag: &str) {
    let Some(sub_doc) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .map(|m| m.document_root)
    else {
        return;
    };
    let decoded = ferrum_net::url::percent_decode(frag);
    let frag = std::str::from_utf8(&decoded).unwrap_or(frag);
    let target_y = if frag.is_empty() {
        Some(0.0f32)
    } else {
        let target_node = rt.doc.descendants(sub_doc).into_iter().find(|&id| {
            rt.doc
                .as_element(id)
                .is_some_and(|e| e.id.as_deref() == Some(frag) || e.get_attr("name") == Some(frag))
        });
        if let Some(nid) = target_node {
            rt.flush_child_realm_layout(realm);
            let vp = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
            let content_h = rt.realms.meta(realm).map_or(0.0, |m| m.content_size.1);
            let max_y = (content_h - vp.1).max(0.0);
            rt.node_bounds
                .get(&nid)
                .map(|&(_, y, _, _)| y.max(0.0).min(max_y))
        } else {
            None
        }
    };
    if let Some(y) = target_y {
        let pos = (0.0, y);
        rt.realms
            .set_scroll_pos_for(realm, pos, &mut rt.scroll_pos);
        rt.realms
            .set_pending_scroll_for(realm, Some(pos), &mut rt.pending_scroll);
        rt.doc.mark_dirty();
    }
}

/// Navigates an in-heap child browsing context via `Location` (`assign`, `replace`,
/// `location.href = ...`, `window.location = ...`, `document.location = ...`).
pub(crate) fn navigate_location(
    rt: &mut JsRuntime,
    realm: RealmId,
    raw_url: String,
    replace: bool,
) -> Result<(), JsVal> {
    navigate_location_inner(rt, realm, raw_url, replace, false)
}

pub(crate) fn navigate_location_inner(
    rt: &mut JsRuntime,
    realm: RealmId,
    raw_url: String,
    replace: bool,
    user_activation: bool,
) -> Result<(), JsVal> {
    navigate_location_with_referrer(rt, realm, raw_url, replace, user_activation, None)
}

pub(crate) fn is_same_document_fragment(current: &Url, target: &Url) -> bool {
    current.scheme == target.scheme
        && current.host == target.host
        && current.port == target.port
        && current.path == target.path
        && current.query == target.query
        && current.opaque == target.opaque
        && current.username() == target.username()
        && current.password() == target.password()
        && target.fragment.is_some()
}

pub(crate) fn navigate_location_hash(rt: &mut JsRuntime, target: Url) -> Result<(), JsVal> {
    let initiator = if rt.realms.current != 0 {
        rt.realms.current
    } else {
        rt.realms.caller
    };
    if initiator != 0 && !sandbox_allows_top_nav(rt, initiator, false) {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            18,
            "SecurityError",
        ));
    }
    rt.apply_same_document_fragment(target, false);
    Ok(())
}

pub(crate) fn navigate_location_with_referrer(
    rt: &mut JsRuntime,
    realm: RealmId,
    raw_url: String,
    replace: bool,
    user_activation: bool,
    referrer_policy: Option<ferrum_net::ReferrerPolicy>,
) -> Result<(), JsVal> {
    if realm == 0 {
        let initiator = if rt.realms.current != 0 {
            rt.realms.current
        } else {
            rt.realms.caller
        };
        if initiator != 0 && !sandbox_allows_top_nav(rt, initiator, user_activation) {
            return Err(crate::web_apis::throw_dom_exception(
                rt,
                18,
                "SecurityError",
            ));
        }
        let trimmed = raw_url.trim();
        let base_url = rt
            .realms
            .document_base_url_for(0, &rt.document_base_url)
            .clone();
        if !trimmed.is_empty()
            && let Ok(target) = base_url.join(trimmed)
            && is_same_document_fragment(&rt.base_url, &target)
        {
            rt.apply_same_document_fragment(target, replace);
            return Ok(());
        }
        let is_blank = trimmed.eq_ignore_ascii_case("about:blank");
        let (creator_base, creator_origin) = if is_blank {
            let opaque = effective_popup_sandbox(rt, initiator)
                .is_some_and(|sb| !sb.allow_same_origin);
            if opaque {
                (None, None)
            } else {
                let caller_base = rt
                    .realms
                    .document_base_url_for(initiator, &rt.document_base_url)
                    .clone();
                let base_opt = matches!(caller_base.scheme.as_str(), "http" | "https")
                    .then_some(caller_base);
                let origin = rt.with_realm(initiator, |rt| crate::frames::origin_string(rt));
                let origin_opt = (!origin.is_empty() && origin != "null").then_some(origin);
                (base_opt, origin_opt)
            }
        } else {
            (None, None)
        };
        rt.pending_navigation = Some(raw_url);
        rt.pending_navigation_referrer_policy = referrer_policy;
        rt.pending_navigation_creator_base = creator_base;
        rt.pending_navigation_creator_origin = creator_origin;
        rt.pending_navigation_explicit_blank = is_blank;
        rt.replace_navigation = replace;
        return Ok(());
    }
    let Some((frame, current_url, scripts_allowed)) = rt
        .realms
        .meta(realm)
        .filter(|m| m.active)
        .and_then(|m| m.frame_node.map(|f| (f, m.doc_url.clone(), m.scripts_allowed)))
    else {
        return Ok(());
    };
    let trimmed = raw_url.trim();
    if trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        if rt.scripting_enabled && scripts_allowed {
            let code = &trimmed[11..];
            rt.with_realm(realm, |rt| rt.eval_javascript_url(code));
        }
        return Ok(());
    }
    if trimmed.starts_with('#') {
        let base_no_hash = current_url
            .split_once('#')
            .map_or(current_url.as_str(), |(b, _)| b);
        let new_url = format!("{base_no_hash}{trimmed}");
        scroll_child_realm_to_fragment(rt, realm, &trimmed[1..]);
        if new_url != current_url {
            set_child_doc_url(rt, realm, new_url.clone());
            rt.with_realm(realm, |rt| {
                rt.record_child_fragment(&current_url, &new_url, replace);
            });
            rt.realms.queue_hashchange(realm, current_url, new_url);
        }
        return Ok(());
    }
    if let Some((before_hash, frag)) = trimmed.split_once('#') {
        let current_base = current_url
            .split_once('#')
            .map_or(current_url.as_str(), |(b, _)| b);
        if before_hash.eq_ignore_ascii_case(current_base) {
            let new_url = format!("{current_base}#{frag}");
            scroll_child_realm_to_fragment(rt, realm, frag);
            if new_url != current_url {
                set_child_doc_url(rt, realm, new_url.clone());
                rt.with_realm(realm, |rt| {
                    rt.record_child_fragment(&current_url, &new_url, replace);
                });
                rt.realms.queue_hashchange(realm, current_url, new_url);
            }
            return Ok(());
        }
    }
    if trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"about:blank"))
            && matches!(trimmed.as_bytes().get(11), Some(b'#' | b'?'))
    {
        let normalized = format!("about:blank{}", &trimmed[11..]);
        rt.realms
            .queue_nav(frame, PendingNav::ResetToBlank(normalized));
        return Ok(());
    }
    if trimmed.eq_ignore_ascii_case("about:srcdoc") {
        if let Some(html) = rt.doc.get_attribute(frame, "srcdoc") {
            rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
        } else {
            rt.realms
                .queue_nav(frame, PendingNav::ResetToBlank(String::from("about:blank")));
        }
        return Ok(());
    }
    let base = rt.with_realm(realm, |rt| rt.document_base_url.clone());
    let resolved = Url::parse_web(trimmed, Some(&base))
        .map_err(|_| crate::web_apis::throw_dom_exception(rt, 12, "SyntaxError"))?;
    if resolved.scheme == "about" && resolved.path == "blank" {
        rt.realms
            .queue_nav(frame, PendingNav::ResetToBlank(resolved.to_string()));
        return Ok(());
    }
    // Hand off external navigation to the host frame pipeline without mutating
    // the iframe's DOM `src` attribute.
    detach_frame_realm(rt, frame);
    rt.frames.nav_seq = rt.frames.nav_seq.wrapping_add(1).max(1);
    let seq = rt.frames.nav_seq;
    let restricted = rt.frames.opaque
        || !sandbox_allows(&rt.doc, frame, "allow-same-origin")
        || !matches!(resolved.scheme.as_str(), "http" | "https")
        || !rt.base_url.same_origin(&resolved);
    rt.frames
        .nav_overrides
        .insert(frame, (seq, FrameNav::Url(resolved, referrer_policy)));
    if restricted {
        rt.frames.restricted.insert(frame);
    } else {
        rt.frames.restricted.remove(&frame);
    }
    rt.doc.mark_dirty();
    Ok(())
}

/// Routes a `<form>` submission originating from an in-heap child realm to its
/// owning `<iframe>` browsing context instead of the embedding top-level tab.
pub(crate) fn submit_form_in_frame(rt: &mut JsRuntime, frame: NodeId, req: HttpRequest) {
    detach_frame_realm(rt, frame);
    rt.frames.nav_seq = rt.frames.nav_seq.wrapping_add(1).max(1);
    let seq = rt.frames.nav_seq;
    let restricted = rt.frames.opaque
        || !sandbox_allows(&rt.doc, frame, "allow-same-origin")
        || !matches!(req.url.scheme.as_str(), "http" | "https")
        || !rt.base_url.same_origin(&req.url);
    rt.frames
        .nav_overrides
        .insert(frame, (seq, FrameNav::Form(req)));
    if restricted {
        rt.frames.restricted.insert(frame);
    } else {
        rt.frames.restricted.remove(&frame);
    }
    rt.doc.mark_dirty();
}

/// Handles property writes on a child realm's `Location` object (`href`, `hash`, etc.).
pub(crate) fn location_set_prop(
    rt: &mut JsRuntime,
    realm: RealmId,
    key: &str,
    val: &JsVal,
) -> Result<bool, JsVal> {
    if !matches!(
        key,
        "href" | "protocol" | "host" | "hostname" | "port" | "pathname" | "search" | "hash"
    ) {
        return Ok(false);
    }
    let s = rt.val_to_string(val);
    if key == "href" {
        navigate_location(rt, realm, s, false)?;
        return Ok(true);
    }
    let current = rt
        .realms
        .doc_url_for(realm)
        .unwrap_or("about:blank")
        .to_owned();
    if key == "hash" {
        let base_no_hash = current.split_once('#').map_or(current.as_str(), |(b, _)| b);
        let frag = s.strip_prefix('#').unwrap_or(&s);
        let target = if s.is_empty() {
            base_no_hash.to_owned()
        } else if s.starts_with('#') {
            format!("{base_no_hash}{s}")
        } else {
            format!("{base_no_hash}#{s}")
        };
        scroll_child_realm_to_fragment(rt, realm, frag);
        if target != current {
            set_child_doc_url(rt, realm, target.clone());
            rt.with_realm(realm, |rt| {
                rt.record_child_fragment(&current, &target, false);
            });
            rt.realms.queue_hashchange(realm, current, target);
        }
        return Ok(true);
    }
    if let Ok(mut parsed) = Url::parse(&current) {
        match key {
            "search" => {
                parsed.query = if s.is_empty() {
                    None
                } else {
                    Some(s.strip_prefix('?').unwrap_or(&s).to_owned())
                };
            }
            "pathname" => parsed.path = s,
            "protocol" => {
                if let Some(scheme) = s.trim_end_matches(':').strip_prefix("")
                    && !scheme.is_empty()
                {
                    parsed.scheme = scheme.to_ascii_lowercase();
                }
            }
            "hostname" => parsed.host = s,
            "host" => {
                if let Some((h, p)) = s.rsplit_once(':') {
                    parsed.host = h.to_owned();
                    parsed.port = p.parse().ok();
                } else {
                    parsed.host = s;
                    parsed.port = None;
                }
            }
            "port" => parsed.port = s.parse().ok(),
            _ => {}
        }
        let next = parsed.to_string();
        if next != current {
            navigate_location(rt, realm, next, false)?;
        }
    }
    Ok(true)
}

pub(crate) fn live_subdoc_version(rt: &JsRuntime, sub_doc: NodeId, depth: u8) -> u64 {
    let mut hash = rt.doc.tree_mutation_generation(sub_doc);
    // document.open()/close() changes the resolved compatibility mode without
    // a tree mutation (e.g. document.open() on an empty document), so include
    // the mode in mirrored layout/style cache keys.
    let compat_bits: u64 = match rt
        .doc
        .compat_mode(sub_doc, rt.doc.doc_content_type(sub_doc))
    {
        ferrum_html::CompatMode::Quirks => 0x1,
        ferrum_html::CompatMode::LimitedQuirks => 0x2,
        ferrum_html::CompatMode::Standards => 0x4,
    };
    hash ^= compat_bits.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if let Some(reg_map) = rt.doc.css_property_registry.get(&sub_doc)
        && !reg_map.is_empty()
    {
        let mut keys: Vec<&str> = reg_map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        for key in keys {
            for b in key.bytes() {
                hash = hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(b);
            }
            if let Some(reg) = reg_map.get(key) {
                hash = hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(reg.inherits);
                for b in reg.syntax.bytes() {
                    hash = hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(b);
                }
                if let Some(init) = reg.initial_value.as_deref() {
                    for b in init.bytes() {
                        hash = hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(b);
                    }
                }
            }
            hash = hash.wrapping_mul(0x100_0000_01b3) ^ 0xff;
        }
    }
    if !rt.doc.canvas_versions.is_empty() {
        for (&nid, &ver) in &rt.doc.canvas_versions {
            if rt.doc.nodes.get(nid.0).is_some_and(|n| n.owner_doc == sub_doc) {
                hash ^= ((nid.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    ^ ver.wrapping_mul(0x94d0_49bb_1331_11eb);
            }
        }
    }
    if !rt.doc.media_surfaces.is_empty() {
        for (&nid, surf) in &rt.doc.media_surfaces {
            if rt.doc.nodes.get(nid.0).is_some_and(|n| n.owner_doc == sub_doc) {
                let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                h ^= (nid.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                h = h.wrapping_mul(0x100_0000_01b3)
                    ^ ((u64::from(surf.width) << 32) | u64::from(surf.height));
                let flags = u64::from(surf.playing)
                    | (u64::from(surf.muted) << 1)
                    | (u64::from(surf.failed) << 2)
                    | (u64::from(surf.tainted) << 3);
                h = h.wrapping_mul(0x100_0000_01b3) ^ flags;
                h = h.wrapping_mul(0x100_0000_01b3) ^ surf.time.to_bits();
                h = h.wrapping_mul(0x100_0000_01b3) ^ surf.duration.to_bits();
                h = h.wrapping_mul(0x100_0000_01b3) ^ surf.buffered.to_bits();
                if let Some(rgba) = &surf.rgba {
                    h = h.wrapping_mul(0x100_0000_01b3)
                        ^ (std::sync::Arc::as_ptr(rgba) as *const u8 as usize as u64);
                    h = h.wrapping_mul(0x100_0000_01b3) ^ (rgba.len() as u64);
                    if !rgba.is_empty() {
                        let step = (rgba.len() / 8).max(1);
                        for idx in (0..rgba.len()).step_by(step).take(8) {
                            h = h.wrapping_mul(0x100_0000_01b3) ^ u64::from(rgba[idx]);
                        }
                    }
                }
                hash ^= h;
            }
        }
    }
    if !rt.doc.modal_dialogs.is_empty() {
        for (idx, &nid) in rt.doc.modal_dialogs.iter().enumerate() {
            if rt.doc.nodes.get(nid.0).is_some_and(|n| n.owner_doc == sub_doc) {
                hash = hash.rotate_left(3)
                    ^ ((nid.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    ^ ((idx as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
            }
        }
    }
    if !rt.doc.fullscreen.is_empty() {
        for (idx, &nid) in rt.doc.fullscreen.iter().enumerate() {
            if rt.doc.nodes.get(nid.0).is_some_and(|n| n.owner_doc == sub_doc) {
                hash = hash.rotate_left(9)
                    ^ ((nid.0 as u64 + 1).wrapping_mul(0x94d0_49bb_1331_11eb))
                    ^ ((idx as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            }
        }
    }
    let defined_hash = rt.doc.defined_elements_hash(sub_doc);
    if defined_hash != 0 {
        hash = hash.rotate_left(13) ^ defined_hash;
    }
    // Fold adopted constructable stylesheets (on both the document root and connected
    // shadow roots) plus their live text content so `adoptedStyleSheets = ...` and
    // `sheet.replaceSync()` / `insertRule()` / `deleteRule()` always invalidate snapshots.
    for (style_nid, scope) in rt.doc.adopted_stylesheets_in(sub_doc) {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        h ^= style_nid.0 as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
        h ^= scope.map_or(0, |s| s.0 as u64 + 1);
        h = h.wrapping_mul(0x100_0000_01b3);
        let text = rt.doc.text_content(style_nid);
        for b in text.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        hash = hash.rotate_left(5) ^ h;
    }
    let anim_hash = rt.child_animation_hash(sub_doc);
    if anim_hash != 0 {
        hash = hash.rotate_left(11) ^ anim_hash;
    }
    if depth >= MAX_REALM_DEPTH {
        return hash;
    }
    for nested in connected_iframes_in(&rt.doc, sub_doc) {
        if let Some(nested_realm) = rt.realms.realm_for_frame(nested)
            && let Some(meta) = rt.realms.meta(nested_realm)
            && meta.active
        {
            let child_v = live_subdoc_version(rt, meta.document_root, depth + 1);
            hash = hash
                .rotate_left(7)
                ^ ((meta.document_root.0 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ child_v.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
    }
    hash
}

/// Returns `(sub_doc, live_generation)` for an active in-heap iframe that has
/// renderable or script-mutated DOM content needing a live visual mirror in `Tab`.
pub(crate) fn in_heap_frame_live_version(rt: &JsRuntime, frame: NodeId) -> Option<(NodeId, u64)> {
    let realm = rt.realms.realm_for_frame(frame)?;
    let meta = rt.realms.meta(realm)?;
    if !meta.active {
        return None;
    }
    let version = live_subdoc_version(rt, meta.document_root, 0);
    let has_content = meta.doc_url != "about:blank"
        || rt.frames.written_docs.contains_key(&frame)
        || version != meta.initial_doc_gen;
    has_content.then_some((meta.document_root, version))
}

/// Clones the live DOM tree of an active in-heap child document into a recursive
/// `MirrorDoc` for scriptless visual rendering and input hit-testing in `Tab`.
pub(crate) fn clone_in_heap_frame_doc(rt: &JsRuntime, frame: NodeId) -> Option<MirrorDoc> {
    clone_in_heap_frame_doc_depth(rt, frame, 0)
}

fn clone_in_heap_frame_doc_depth(rt: &JsRuntime, frame: NodeId, depth: u8) -> Option<MirrorDoc> {
    if depth > MAX_REALM_DEPTH {
        return None;
    }
    let realm = rt.realms.realm_for_frame(frame)?;
    let meta = rt.realms.meta(realm)?;
    if !meta.active {
        return None;
    }
    let skip_noscript = rt.scripting_enabled && meta.scripts_allowed;
    let csp = rt.realms.csp_for(realm, &rt.csp).cloned();
    let src_iframes = connected_iframes_in(&rt.doc, meta.document_root);
    let mut out = Document::new();
    let live_root = meta.document_root;
    out.set_doc_meta(
        out.root(),
        rt.doc.doc_content_type(live_root),
        rt.doc.doc_url(live_root).unwrap_or("about:blank"),
        rt.doc.is_html_doc(live_root),
        rt.doc.doc_wrapper_kind(live_root),
    );
    // Preserve the source document's own resolved compatibility mode and its
    // `about:srcdoc` fixed-mode flag so CSS in the mirror matches the live
    // document (never the embedding document).
    out.set_fixed_no_quirks(
        out.root(),
        rt.doc.is_fixed_no_quirks(live_root),
    );
    out.set_compat_override(
        out.root(),
        Some(
            rt.doc
                .compat_mode(live_root, rt.doc.doc_content_type(live_root)),
        ),
    );
    let mut mirror_to_live = HashMap::new();
    mirror_to_live.insert(out.root(), meta.document_root);
    for c in rt.doc.children(meta.document_root) {
        let imp = out.import_mirror_subtree(&rt.doc, c, &mut mirror_to_live);
        out.append_child(out.root(), imp);
    }
    out.import_adopted_stylesheets(&rt.doc, meta.document_root, out.root());
    if let Some(reg_map) = rt.doc.css_property_registry.get(&meta.document_root)
        && !reg_map.is_empty()
    {
        out.css_property_registry
            .insert(out.root(), reg_map.clone());
    }
    if !rt.doc.modal_dialogs.is_empty() {
        for &live_dialog in &rt.doc.modal_dialogs {
            if rt
                .doc
                .nodes
                .get(live_dialog.0)
                .is_some_and(|n| n.owner_doc == meta.document_root)
                && let Some((&mirror_dialog, _)) =
                    mirror_to_live.iter().find(|(_, l)| **l == live_dialog)
            {
                out.modal_dialogs.push(mirror_dialog);
            }
        }
    }
    if !rt.doc.fullscreen.is_empty() {
        for &live_fs in &rt.doc.fullscreen {
            if rt
                .doc
                .nodes
                .get(live_fs.0)
                .is_some_and(|n| n.owner_doc == meta.document_root)
                && let Some((&mirror_fs, _)) =
                    mirror_to_live.iter().find(|(_, l)| **l == live_fs)
                && !out.fullscreen.contains(&mirror_fs)
            {
                out.fullscreen.push(mirror_fs);
            }
        }
    }
    // Strip `src`/`srcdoc` on all cloned child iframes so the scriptless visual
    // mirror never parses or fetches them independently; instead preserve exact
    // recursive `nested_mirrors` (for nested in-heap realms) and `remote_slots`
    // (for host-backed HTTP(S)/sandboxed descendants) at every depth.
    let mut nested_mirrors = Vec::new();
    let mut remote_slots = Vec::new();
    let dst_iframes = connected_iframes_in(&out, out.root());
    for (src_f, dst_f) in src_iframes.into_iter().zip(dst_iframes.into_iter()) {
        out.remove_attribute(dst_f, "src");
        out.remove_attribute(dst_f, "srcdoc");
        if let Some(nested) = clone_in_heap_frame_doc_depth(rt, src_f, depth + 1) {
            nested_mirrors.push((dst_f, src_f, nested));
        } else {
            remote_slots.push((dst_f, src_f));
        }
    }
    // Strip `<noscript>` when scripting is enabled in the live child realm so the
    // scriptless visual mirror does not render `<noscript>` fallback content, while
    // preserving `<script>` elements intact (inert under `js_enabled = false`) so
    // structural CSS selectors (`:nth-child`, `:empty`, `+`, `~`, `:has(script)`) match.
    if skip_noscript {
        let strip: Vec<NodeId> = out
            .descendant_ids(out.root())
            .filter(|&id| {
                out.as_element(id).is_some_and(|el| {
                    el.namespace == ferrum_html::Namespace::Html && el.tag_name == "noscript"
                })
            })
            .collect();
        for nid in strip {
            out.detach(nid);
        }
    }
    let focused = focused_node_for_root_unretargeted(rt, meta.document_root).and_then(|live| {
        mirror_to_live
            .iter()
            .find_map(|(&m, &l)| (l == live).then_some(m))
    });
    let scroll_pos = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
    let mut elem_scroll_x = HashMap::new();
    let mut elem_scroll_y = HashMap::new();
    if !rt.view.offsets_x.is_empty() || !rt.view.offsets.is_empty() {
        for (&mirror_id, &live_id) in &mirror_to_live {
            if let Some(&v) = rt.view.offsets_x.get(&live_id)
                && v.abs() > 0.01
            {
                elem_scroll_x.insert(mirror_id, v);
            }
            if let Some(&v) = rt.view.offsets.get(&live_id)
                && v.abs() > 0.01
            {
                elem_scroll_y.insert(mirror_id, v);
            }
        }
    }
    let parent_realm = meta.parent_realm.unwrap_or(0);
    let base_url = rt
        .realms
        .document_base_url_for(parent_realm, &rt.document_base_url)
        .clone();
    let doc_gen = live_subdoc_version(rt, meta.document_root, 0);
    let animations = rt.collect_mirrored_animations(meta.document_root, &mirror_to_live);
    Some(MirrorDoc {
        realm,
        doc_gen,
        doc: out,
        base_url,
        csp,
        focused,
        scroll_pos,
        elem_scroll_x,
        elem_scroll_y,
        animations,
        mirror_to_live,
        nested_mirrors,
        remote_slots,
    })
}

/// Runs classic and module `<script>` elements (plus `<script type="importmap">`)
/// inside an in-heap child document in HTML5 order (used for `srcdoc` navigation
/// and `document.open()/write()/close()`).
/// Returns `true` if all parser scripts completed synchronously, or `false` if paused
/// awaiting an external `<script src>` or deferred module fetch.
pub(crate) fn run_parsed_subdoc_scripts(
    rt: &mut JsRuntime,
    sub_doc: NodeId,
    realm: RealmId,
    defer_finish_frame: Option<(NodeId, RealmId)>,
) -> bool {
    rt.begin_autofocus(realm);
    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
        slot.meta.defer_finish_frame = defer_finish_frame;
    }
    if !rt.scripting_enabled || !rt.realms.scripts_allowed(realm) {
        return true;
    }
    let mut blocking = VecDeque::new();
    let mut deferred = VecDeque::new();
    let mut seen_styles: Vec<NodeId> = Vec::new();
    let vp_size = rt.realms.viewport_size_resolved(realm, rt.viewport_size);
    let vp = ferrum_css::MediaViewport {
        width: vp_size.0.max(1.0),
        height: vp_size.1.max(1.0),
        dark_mode: rt.dark_mode,
        reduced_motion: rt.reduced_motion,
    };
    let nodes: Vec<NodeId> = rt
        .doc
        .descendant_ids(sub_doc)
        .filter(|&id| {
            rt.doc.as_element(id).is_some_and(|el| {
                el.namespace == ferrum_html::Namespace::Html
                    && matches!(el.tag_name.as_str(), "script" | "link" | "style" | "template")
            }) && !rt.doc.ancestors(id).iter().any(|&a| {
                rt.doc
                    .as_element(a)
                    .is_some_and(|e| matches!(e.tag_name.as_str(), "noscript" | "template"))
            })
        })
        .collect();
    // A parser script may use a template that follows it in this tree.
    for &id in &nodes {
        if rt.doc.template_contents(id).is_some() {
            rt.created_scripts.extend(crate::web_apis::parsed_template_scripts(&rt.doc, id));
        }
    }
    for sid in nodes {
        let tag = rt.doc.as_element(sid).map(|el| el.tag_name.clone());
        match tag.as_deref() {
            Some("link") => {
                if rt.frames.host_managed
                    && let Some(el) = rt.doc.as_element(sid)
                    && el.get_attr("disabled").is_none()
                    && el.get_attr("href").is_some_and(|h| !h.trim().is_empty())
                    && el.get_attr("rel").is_some_and(|rel| {
                        let mut has_sheet = false;
                        let mut is_alt = false;
                        for tok in rel.split_ascii_whitespace() {
                            if tok.eq_ignore_ascii_case("stylesheet") {
                                has_sheet = true;
                            } else if tok.eq_ignore_ascii_case("alternate") {
                                is_alt = true;
                            }
                        }
                        has_sheet && !is_alt
                    })
                    && el.get_attr("media").is_none_or(|m| {
                        let m = m.trim();
                        m.is_empty() || ferrum_css::parser::matches_media_query(m, vp)
                    })
                {
                    seen_styles.push(sid);
                }
                continue;
            }
            Some("style") => {
                if rt.frames.host_managed
                    && rt.doc.text_content(sid).to_ascii_lowercase().contains("@import")
                {
                    seen_styles.push(sid);
                }
                continue;
            }
            Some("script") => {}
            _ => continue,
        }
        let (block_kind, has_nomodule, src, is_async, is_defer) = {
            let Some(el) = rt.doc.as_element(sid) else {
                continue;
            };
            if el.raw_text_unterminated {
                continue;
            }
            (
                crate::web_apis::classify_script_element(el),
                el.get_attr("nomodule").is_some(),
                crate::web_apis::script_source_attr(el).map(str::to_owned),
                el.get_attr("async").is_some(),
                el.get_attr("defer").is_some(),
            )
        };
        if block_kind == crate::web_apis::ScriptBlockKind::DataBlock {
            continue;
        }
        if block_kind == crate::web_apis::ScriptBlockKind::ImportMap {
            if src.is_none() {
                let code = rt.doc.child_text_content(sid);
                let nonce = rt.doc.get_attribute(sid, "nonce");
                if !code.is_empty() {
                    rt.with_realm(realm, |rt| {
                        if rt
                            .csp
                            .as_ref()
                            .is_none_or(|p| p.allows_script_source(nonce.as_deref(), &code))
                        {
                            rt.register_import_map(&code);
                        }
                    });
                }
            }
            continue;
        }
        if block_kind == crate::web_apis::ScriptBlockKind::Module {
            let base = rt.with_realm(realm, |rt| rt.document_base_url.clone());
            let ext_opt = match src {
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(url) = base.join(trimmed) else {
                        continue;
                    };
                    Some(url)
                }
                None => None,
            };
            let inline_code = if ext_opt.is_none() {
                let code = rt.doc.child_text_content(sid);
                if code.is_empty() {
                    rt.created_scripts.insert(sid);
                    continue;
                }
                code
            } else {
                String::new()
            };
            rt.record_script_prepared(sid);
            let queued = rt.with_realm(realm, |rt| {
                rt.queue_module_inner(sid, ext_opt, &inline_code, !is_async, true)
            });
            if queued {
                if is_async {
                    rt.realms.track_async_script(realm, sid);
                } else {
                    deferred.push_back(ChildParserScript::Module(sid));
                }
            }
            continue;
        }
        if src.is_none() && rt.doc.child_text_content(sid).is_empty() {
            rt.created_scripts.insert(sid);
            continue;
        }
        rt.record_script_prepared(sid);
        if has_nomodule {
            continue;
        }
        if let Some(src) = src {
            if src.trim().is_empty() {
                continue;
            }
            if !rt.frames.host_managed {
                continue;
            }
            if is_async {
                let base = rt.with_realm(realm, |rt| rt.document_base_url.clone());
                if let Ok(url) = base.join(src.trim())
                    && rt.pending_scripts.len() < 128
                {
                    let req = rt.with_realm(realm, |rt| {
                        rt.element_request(sid, url, ResourceKind::Script, true)
                    });
                    rt.realms.track_async_script(realm, sid);
                    rt.pending_scripts.push(crate::vm::PendingDynamicScript {
                        node: sid,
                        request: req,
                        ordered: false,
                    });
                }
                continue;
            }
            if is_defer {
                deferred.push_back(ChildParserScript::External(sid));
            } else {
                if !seen_styles.is_empty() {
                    blocking.push_back(ChildParserScript::WaitForStyles(seen_styles.clone()));
                }
                blocking.push_back(ChildParserScript::External(sid));
                rt.mark_parser_blocking_script(sid);
            }
        } else {
            if !seen_styles.is_empty() {
                blocking.push_back(ChildParserScript::WaitForStyles(seen_styles.clone()));
            }
            blocking.push_back(ChildParserScript::Inline(sid));
        }
    }
    if !deferred.is_empty() && !seen_styles.is_empty() {
        blocking.push_back(ChildParserScript::WaitForStyles(seen_styles));
    }
    blocking.extend(deferred);
    if blocking.is_empty() {
        return true;
    }
    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
        slot.meta.pending_parser_scripts = blocking;
        slot.meta.written_insert_pos = 0;
        slot.meta.awaiting_script = None;
        slot.meta.executing_awaited_script = false;
    }
    advance_child_parser_scripts(rt, realm)
}

/// Insert parser-blocking classic scripts produced by `document.write()` in an
/// in-heap child realm ahead of any remaining original parser scripts, while
/// preserving encounter order across consecutive `document.write()` calls from
/// the same executing script.
pub(crate) fn queue_child_written_scripts(
    rt: &mut JsRuntime,
    realm: RealmId,
    scripts: Vec<(NodeId, bool)>,
) {
    if scripts.is_empty() || !rt.realms.is_active(realm) {
        return;
    }
    let mut external_ids = Vec::new();
    let awaiting = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return;
        };
        let mut idx = slot
            .meta
            .written_insert_pos
            .min(slot.meta.pending_parser_scripts.len());
        for (nid, is_external) in scripts {
            let item = if is_external {
                external_ids.push(nid);
                ChildParserScript::External(nid)
            } else {
                ChildParserScript::Inline(nid)
            };
            slot.meta.pending_parser_scripts.insert(idx, item);
            idx += 1;
        }
        slot.meta.written_insert_pos = idx;
        slot.meta.awaiting_script.is_some()
    };
    for nid in external_ids {
        rt.mark_parser_blocking_script(nid);
    }
    if !awaiting {
        let _ = advance_child_parser_scripts(rt, realm);
    }
}

pub(crate) fn begin_executing_awaited_script(
    rt: &mut JsRuntime,
    realm: RealmId,
    script_nid: NodeId,
) {
    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize)
        && slot.meta.awaiting_script == Some(script_nid)
    {
        slot.meta.written_insert_pos = 0;
        slot.meta.executing_awaited_script = true;
    }
}

pub(crate) fn finish_executing_awaited_script(
    rt: &mut JsRuntime,
    realm: RealmId,
    script_nid: NodeId,
) {
    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize)
        && slot.meta.awaiting_script == Some(script_nid)
    {
        slot.meta.executing_awaited_script = false;
    }
}

/// Returns whether `realm` currently has a pending external script ahead of the
/// current insertion point (excluding the currently executing awaited script
/// itself and any later original parser scripts after `written_insert_pos`).
pub(crate) fn child_has_blocking_parser_script(rt: &JsRuntime, realm: RealmId) -> bool {
    rt.realms.meta(realm).is_some_and(|m| {
        let awaiting_fetch = m.awaiting_script.is_some() && !m.executing_awaited_script;
        let written_prefix_has_external = m
            .pending_parser_scripts
            .iter()
            .take(m.written_insert_pos)
            .any(|s| matches!(s, ChildParserScript::External(_)));
        m.active && (awaiting_fetch || written_prefix_has_external)
    })
}

/// Advances a child realm's parser script queue until either all scripts finish
/// (returning `true`) or a blocking external `<script src>` / deferred module is
/// pending (returning `false`).
fn advance_child_parser_scripts(rt: &mut JsRuntime, realm: RealmId) -> bool {
    loop {
        if !rt.realms.is_active(realm) {
            return true;
        }
        if rt
            .realms
            .meta(realm)
            .is_some_and(|m| m.awaiting_script.is_some())
        {
            return false;
        }
        let next = rt
            .realms
            .slots
            .get_mut(realm as usize)
            .and_then(|s| s.as_mut())
            .and_then(|s| {
                let item = s.meta.pending_parser_scripts.pop_front()?;
                s.meta.written_insert_pos = s.meta.written_insert_pos.saturating_sub(1);
                Some(item)
            });
        let Some(item) = next else {
            return true;
        };
        match item {
            ChildParserScript::Inline(sid) => {
                if !rt.script_can_execute_in_current_doc(sid) {
                    continue;
                }
                let code = rt.doc.child_text_content(sid);
                if code.is_empty() {
                    continue;
                }
                let nonce = rt.doc.get_attribute(sid, "nonce");
                if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
                    slot.meta.written_insert_pos = 0;
                }
                rt.with_realm(realm, |rt| {
                    if rt
                        .csp
                        .as_ref()
                        .is_some_and(|p| !p.allows_script_source(nonce.as_deref(), &code))
                    {
                        return;
                    }
                    let saved = rt.push_current_script(Some(sid));
                    rt.begin_parser_script(sid);
                    let _ = rt.eval_script(&code);
                    rt.end_parser_script();
                    rt.pop_current_script(saved);
                    rt.clear_write_cursor(sid);
                });
                if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
                    slot.meta.written_insert_pos = 0;
                }
            }
            ChildParserScript::External(sid) => {
                let Some(raw_src) = rt.doc.get_attribute(sid, "src") else {
                    continue;
                };
                let src = raw_src.trim();
                let base = rt.with_realm(realm, |rt| rt.document_base_url.clone());
                if !src.is_empty()
                    && let Ok(url) = base.join(src)
                    && rt.pending_scripts.len() < 128
                {
                    let req = rt.with_realm(realm, |rt| {
                        rt.element_request(sid, url, ResourceKind::Script, true)
                    });
                    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
                        slot.meta.awaiting_script = Some(sid);
                        slot.meta.executing_awaited_script = false;
                    }
                    rt.pending_scripts.push(crate::vm::PendingDynamicScript {
                        node: sid,
                        request: req,
                        ordered: true,
                    });
                    return false;
                }
                rt.with_realm(realm, |rt| {
                    let _ = dispatch_dom_event(
                        rt,
                        Some(sid),
                        DomEventInit {
                            event_type: String::from("error"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                });
            }
            ChildParserScript::WaitForStyles(links) => {
                let (sub_doc, settled_all) = match rt.realms.meta(realm) {
                    Some(m) => (m.document_root, m.mirror_styles_settled),
                    None => continue,
                };
                if settled_all {
                    continue;
                }
                let remaining: Vec<NodeId> = links
                    .into_iter()
                    .filter(|&lid| {
                        rt.doc.composed_root(lid) == sub_doc
                            && !rt
                                .doc
                                .as_element(lid)
                                .is_some_and(|e| e.get_attr("disabled").is_some())
                            && rt
                                .realms
                                .meta(realm)
                                .is_none_or(|m| !m.settled_mirror_styles.contains(&lid))
                    })
                    .collect();
                if !remaining.is_empty() {
                    let barrier_gen = live_subdoc_version(rt, sub_doc, 0);
                    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
                        slot.meta
                            .pending_parser_scripts
                            .push_front(ChildParserScript::WaitForStyles(remaining));
                        slot.meta.awaiting_mirror_styles = true;
                        slot.meta.style_barrier_gen = barrier_gen;
                    }
                    rt.doc.mark_dirty();
                    return false;
                }
            }
            ChildParserScript::Module(sid) => {
                if !rt.execute_deferred_module(sid) {
                    if let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) {
                        slot.meta.awaiting_script = Some(sid);
                        slot.meta.executing_awaited_script = false;
                    }
                    return false;
                }
            }
        }
    }
}

/// Evaluates any ready deferred `<script type="module">` currently awaited by
/// an active in-heap child realm and advances its document lifecycle.
pub(crate) fn tick_deferred_modules(rt: &mut JsRuntime) -> bool {
    let mut ran_any = false;
    let waiting: Vec<NodeId> = rt
        .realms
        .slots
        .iter()
        .skip(1)
        .filter_map(|s| {
            let m = &s.as_ref()?.meta;
            let sid = m.awaiting_script?;
            (m.active && rt.module_is_deferred(sid)).then_some(sid)
        })
        .collect();
    for sid in waiting {
        if crate::interrupt::requested() {
            break;
        }
        if rt.execute_deferred_module(sid) {
            ran_any = true;
            on_child_external_script_done(rt, sid);
        }
    }
    ran_any
}

/// Resumes a child realm's deferred parser/async script queue and completes
/// the child document lifecycle once all blocking, defer, and async scripts finish.
pub(crate) fn on_child_external_script_done(rt: &mut JsRuntime, nid: NodeId) {
    let owner_doc = rt
        .script_prep_docs
        .get(&nid)
        .copied()
        .unwrap_or_else(|| rt.doc.nodes[nid.0].owner_doc);
    if owner_doc == rt.doc.root() {
        return;
    }
    let Some(realm) = rt.realms.active_realm_for_doc(owner_doc) else {
        return;
    };
    let (was_awaited, was_async) = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return;
        };
        let awaited = if slot.meta.awaiting_script == Some(nid) {
            slot.meta.awaiting_script = None;
            slot.meta.written_insert_pos = 0;
            slot.meta.executing_awaited_script = false;
            true
        } else {
            false
        };
        let is_async = slot.meta.pending_async_scripts.remove(&nid);
        (awaited, is_async)
    };
    if !was_awaited && !was_async {
        return;
    }
    if was_awaited && !advance_child_parser_scripts(rt, realm) {
        return;
    }
    if !rt.realms.is_active(realm) {
        return;
    }
    let parser_done = rt.realms.meta(realm).is_some_and(|m| {
        m.awaiting_script.is_none() && m.pending_parser_scripts.is_empty()
    });
    if parser_done {
        rt.doc.mark_dirty();
        let _ = finish_child_document_lifecycle(rt, realm);
        rt.doc.mark_dirty();
    }
}

/// Processes queued in-heap `srcdoc`/blank `load` events and cross-realm `postMessage` tasks.
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    prune_disconnected_frames(rt);
    let mut ran_any = false;

    // 1. Drain current batch of pending in-heap iframe navigations / load events.
    let nav_count = rt.realms.pending_navs.len();
    for _ in 0..nav_count {
        let Some((frame, seq, nav)) = rt.realms.pending_navs.pop_front() else {
            break;
        };
        ran_any |= process_pending_nav(rt, frame, seq, nav);
    }

    // 1b. Advance any deferred `<script type="module">` awaiting completion in child realms.
    ran_any |= tick_deferred_modules(rt);

    // 2. Drain pending in-heap child history traversals (`back`/`forward`/`go`).
    let hist_count = rt.realms.pending_history.len();
    for _ in 0..hist_count {
        let Some((realm, delta)) = rt.realms.pending_history.pop_front() else {
            break;
        };
        if !rt.realms.is_active(realm) {
            continue;
        }
        ran_any = true;
        rt.with_realm(realm, |rt| rt.traverse_child_history(delta));
    }

    // 2a. Deliver queued fragment-navigation `hashchange` events for in-heap child windows.
    let hash_count = rt.realms.pending_hashchanges.len();
    for _ in 0..hash_count {
        let Some((realm, old_url, new_url)) = rt.realms.pending_hashchanges.pop_front() else {
            break;
        };
        if !rt.realms.is_active(realm) {
            continue;
        }
        ran_any = true;
        rt.with_realm(realm, |rt| {
            let ev = crate::events::create(rt, "hashchange", true);
            rt.set_prop_raw(ev, "oldURL", JsVal::str(&old_url));
            rt.set_prop_raw(ev, "newURL", JsVal::str(&new_url));
            crate::events::dispatch_dom(rt, None, ev);
        });
    }

    // 2b. Deliver queued viewport `resize` events for in-heap child windows.
    let resize_count = rt.realms.pending_resizes.len();
    for _ in 0..resize_count {
        let Some(realm) = rt.realms.pending_resizes.pop_front() else {
            break;
        };
        if !rt.realms.is_active(realm) {
            continue;
        }
        ran_any = true;
        rt.with_realm(realm, |rt| {
            let _ = dispatch_dom_event(
                rt,
                None,
                DomEventInit {
                    event_type: String::from("resize"),
                    bubbles: false,
                    ..Default::default()
                },
            );
        });
    }

    // 3. Drain current batch of pending in-heap postMessage deliveries.
    let msg_count = rt.realms.pending_messages.len();
    for _ in 0..msg_count {
        let Some(msg) = rt.realms.pending_messages.pop_front() else {
            break;
        };
        if !rt.realms.is_active(msg.to_realm) {
            continue;
        }
        let target_origin = crate::frames::origin_string(rt);
        if !msg
            .destination
            .matches(&target_origin, msg.from_realm == msg.to_realm)
        {
            continue;
        }
        let from_win = rt
            .realms
            .meta(msg.from_realm)
            .map(|m| JsVal::Object(m.global_obj))
            .unwrap_or(JsVal::Null);
        ran_any = true;
        rt.with_realm(msg.to_realm, |rt| {
            let (kind, data, adopted) = if msg.data.allowed(rt) {
                let adopted: Vec<ObjId> = msg
                    .ports
                    .into_iter()
                    .map(|tp| crate::channels::adopt_port(rt, tp))
                    .collect();
                let data = msg.data.restore_with_ports(rt, &adopted);
                ("message", data, adopted)
            } else {
                ("messageerror", JsVal::Null, Vec::new())
            };
            let ev = crate::events::create(rt, kind, true);
            rt.set_prop_raw(ev, "source", from_win);
            rt.set_prop_raw(ev, "origin", JsVal::str(msg.origin));
            rt.set_prop_raw(ev, "data", data);
            let ports_arr = rt.alloc_frozen_array(adopted.into_iter().map(JsVal::Object).collect());
            rt.set_prop_raw(ev, "ports", JsVal::Object(ports_arr));
            rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(true));
            rt.step_budget = rt.task_budget();
            let target = rt.global_obj;
            crate::events::dispatch(rt, target, ev);
        });
    }

    ran_any
}
