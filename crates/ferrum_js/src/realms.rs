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
    value::{EnvId, FxHashMap, fx_hash_map},
    web_apis::{
        DomEventInit, create_blank_html_subdoc, dispatch_dom_event, wrap_dom_node,
    },
};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_net::Url;
use std::collections::{HashMap, VecDeque};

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
    pub document_base_url: Url,
    pub streams_sizes: Option<(ObjId, ObjId)>,
    pub trusted_factory: Option<ObjId>,
    pub trusted_default: Option<ObjId>,
    pub trusted_empty: [Option<ObjId>; 2],
    pub indexed_factory: Option<ObjId>,
    pub indexed_buckets_handles: [Option<ObjId>; 3],
    pub indexed_cache_global: Option<ObjId>,
    pub storage_objects: Option<[ObjId; 2]>,
    pub history_object: Option<ObjId>,
    pub animations_timeline: Option<ObjId>,
    pub queries_orientation: Option<ObjId>,
    pub perf_handles: [Option<ObjId>; 4],
}

impl RealmIntrinsics {
    pub(crate) fn empty(document_base_url: Url) -> Self {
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
            document_base_url,
            streams_sizes: None,
            trusted_factory: None,
            trusted_default: None,
            trusted_empty: [None; 2],
            indexed_factory: None,
            indexed_buckets_handles: [None; 3],
            indexed_cache_global: None,
            storage_objects: None,
            history_object: None,
            animations_timeline: None,
            queries_orientation: None,
            perf_handles: [None; 4],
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
            self.history_object,
            self.animations_timeline,
            self.queries_orientation,
            self.perf_handles[0],
            self.perf_handles[1],
            self.perf_handles[2],
            self.perf_handles[3],
        ]
        .into_iter()
        .flatten()
        {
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

/// Metadata always readable for a realm even while it is currently active.
pub(crate) struct RealmMeta {
    pub global_obj: ObjId,
    pub global_env: EnvId,
    pub location: ObjId,
    pub document_root: NodeId,
    pub document_obj: ObjId,
    pub parent_realm: Option<RealmId>,
    pub depth: u8,
    pub active: bool,
    pub scripts_allowed: bool,
    pub doc_url: String,
}

pub(crate) struct RealmSlot {
    pub meta: RealmMeta,
    /// `None` while this realm is currently active on `JsRuntime`.
    pub saved: Option<Box<RealmIntrinsics>>,
}

enum PendingNav {
    BlankLoad,
    Srcdoc(String),
}

pub(crate) struct InHeapMessage {
    pub from_realm: RealmId,
    pub to_realm: RealmId,
    pub data: crate::structured::Snapshot,
    pub origin: String,
    pub destination: Option<String>,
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
    active_child_count: usize,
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
            active_child_count: 0,
        }
    }
}

impl RealmTable {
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
                parent_realm: None,
                depth: 0,
                active: true,
                scripts_allowed: true,
                doc_url: String::new(),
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
    pub(crate) fn is_connected_node(&self, doc: &Document, node: NodeId) -> bool {
        if !self.has_children() {
            return false;
        }
        let root = doc.host_including_root(node);
        root != doc.root() && self.is_connected_doc(root)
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
        !self.pending_nav_seq.is_empty() || !self.pending_messages.is_empty()
    }

    #[inline]
    pub(crate) fn has_pending_nav(&self) -> bool {
        !self.pending_nav_seq.is_empty()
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

    pub(crate) fn sweep(&mut self, realm_marked: &[bool], doc: &mut Document, open_doc_buffers: &mut HashMap<NodeId, String>) {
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
    if el.get_attr("srcdoc").is_some() {
        return false;
    }
    let src = el.get_attr("src").unwrap_or("").trim();
    if src.is_empty() || src.eq_ignore_ascii_case("about:blank") {
        return false;
    }
    match rt.document_base_url.join_subresource(src) {
        Ok(resolved) => {
            !matches!(resolved.scheme.as_str(), "http" | "https")
                || !rt.base_url.same_origin(&resolved)
        }
        Err(_) => true,
    }
}

/// Returns `true` if `frame` is an `<iframe>` with no `srcdoc` and empty or
/// `about:blank` `src` (ignoring `sandbox`).
pub(crate) fn is_blank_iframe_spec(doc: &Document, frame: NodeId) -> bool {
    let Some(el) = doc.as_element(frame) else {
        return false;
    };
    if el.tag_name != "iframe" || el.get_attr("srcdoc").is_some() {
        return false;
    }
    let src = el.get_attr("src").unwrap_or("").trim();
    src.is_empty() || src.eq_ignore_ascii_case("about:blank")
}

/// Returns the active realm owning `node`'s connected document root, if any.
pub(crate) fn connected_active_realm(rt: &JsRuntime, node: NodeId) -> Option<RealmId> {
    let root = rt.doc.composed_root(node);
    if root == rt.doc.root() {
        return Some(0);
    }
    rt.realms.active_realm_for_doc(root)
}

/// Returns all connected `<iframe>` elements in tree order inside `doc_root`.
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
    if rt
        .iframe_docs
        .get(&frame)
        .is_some_and(|&sub| rt.frames.has_mirror(sub))
    {
        // Already owned by a Tab live mirror.
        return BlankOutcome::NotInHeap;
    }
    if !rt.frames.host_managed
        && let Some(html) = rt.doc.get_attribute(frame, "srcdoc")
    {
        if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
            rt.frames.restricted.insert(frame);
            return BlankOutcome::NotInHeap;
        }
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        return match create_child_realm(
            rt,
            frame,
            parent_realm,
            "about:srcdoc",
            scripts_allowed,
            Some(&html),
        ) {
            Some(realm) => BlankOutcome::Realm(realm),
            None => BlankOutcome::DepthBlocked,
        };
    }
    if !is_blank_iframe_spec(&rt.doc, frame) {
        return BlankOutcome::NotInHeap;
    }
    if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        rt.frames.restricted.insert(frame);
        return BlankOutcome::NotInHeap;
    }
    let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
    match create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None) {
        Some(realm) => BlankOutcome::Realm(realm),
        None => BlankOutcome::DepthBlocked,
    }
}

/// Called synchronously when an `<iframe>` is dynamically inserted into an active document.
pub(crate) fn connect_dynamic_iframe(rt: &mut JsRuntime, frame: NodeId, parent_realm: RealmId) {
    if rt.realms.realm_for_frame(frame).is_some() {
        return;
    }
    if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
        rt.frames.restricted.insert(frame);
        return;
    }
    let srcdoc = rt.doc.get_attribute(frame, "srcdoc");
    if let Some(html) = srcdoc {
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        // Synchronously expose an initial about:blank realm, then navigate to srcdoc asynchronously.
        if create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None).is_some() {
            rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
        }
        return;
    }
    if is_blank_iframe_spec(&rt.doc, frame) {
        let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
        if create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None).is_some() {
            rt.realms.queue_nav(frame, PendingNav::BlankLoad);
        }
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

/// Called when `src`, `srcdoc`, or `sandbox` changes on an `<iframe>` element.
pub(crate) fn on_iframe_attr_changed(rt: &mut JsRuntime, frame: NodeId, attr_name: &str) {
    if !rt.doc.as_element(frame).is_some_and(|e| e.tag_name == "iframe") {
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
        if let Some(html) = rt.doc.get_attribute(frame, "srcdoc") {
            // If this frame is already managed in-heap OR there is no Tab host,
            // perform an asynchronous in-heap srcdoc navigation.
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
                    )
                    .is_none()
                    {
                        return;
                    }
                }
                rt.realms.queue_nav(frame, PendingNav::Srcdoc(html));
            }
        } else if rt.realms.owns_frame(frame) && is_blank_iframe_spec(&rt.doc, frame) {
            // srcdoc removed on an in-heap frame -> reset to about:blank asynchronously.
            rt.realms.queue_nav(frame, PendingNav::BlankLoad);
        }
        return;
    }

    if attr_name.eq_ignore_ascii_case("src") {
        if rt.doc.get_attribute(frame, "srcdoc").is_some() {
            // Per HTML spec, srcdoc takes precedence over src.
            return;
        }
        if is_blank_iframe_spec(&rt.doc, frame) {
            if rt.realms.owns_frame(frame) || !rt.frames.host_managed {
                detach_frame_realm(rt, frame);
                let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
                if create_child_realm(rt, frame, parent_realm, "about:blank", scripts_allowed, None)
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
            }
        }
    }
}

/// Detaches any in-heap child realms contained in `root` (or `root` itself if it
/// is an `<iframe>`) when `root` is removed from a connected document.
pub(crate) fn detach_subtree(rt: &mut JsRuntime, root: NodeId) {
    if !rt.realms.has_children() && rt.realms.pending_nav_seq.is_empty() {
        return;
    }
    let mut frames = Vec::new();
    if rt.doc.as_element(root).is_some_and(|e| e.tag_name == "iframe") {
        frames.push(root);
    }
    for id in rt.doc.descendant_ids(root) {
        if rt.doc.as_element(id).is_some_and(|e| e.tag_name == "iframe") {
            frames.push(id);
        }
    }
    for frame in frames {
        detach_frame_realm(rt, frame);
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

    let (global_obj, doc_obj, doc_root) = {
        let Some(Some(slot)) = rt.realms.slots.get_mut(realm as usize) else {
            return;
        };
        if !slot.meta.active {
            return;
        }
        slot.meta.active = false;
        rt.realms.active_child_count = rt.realms.active_child_count.saturating_sub(1);
        (slot.meta.global_obj, slot.meta.document_obj, slot.meta.document_root)
    };

    if let Some(f) = frame
        && rt.iframe_docs.get(&f) == Some(&doc_root)
    {
        rt.iframe_docs.remove(&f);
    }
    // Mark window.closed = true and document.defaultView = null.
    rt.set_prop_raw(global_obj, "closed", JsVal::Bool(true));
    if let Some(env) = rt.realms.meta(realm).map(|m| m.global_env) {
        if let Some(entry) = rt.envs[env.0].bindings.get_mut("closed") {
            entry.val = JsVal::Bool(true);
        }
    }
    rt.set_prop_raw(doc_obj, "defaultView", JsVal::Null);
    // Cancel pending timers belonging to the discarded browsing context.
    rt.timers.retain(|_, task| task.realm != realm);
}

fn create_child_realm(
    rt: &mut JsRuntime,
    frame: NodeId,
    parent_realm: RealmId,
    doc_url: &str,
    scripts_allowed: bool,
    initial_html: Option<&str>,
) -> Option<RealmId> {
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

    // Allocate the child Document root and populate its initial tree.
    let sub_doc = if let Some(html) = initial_html {
        let doc_nid = rt.doc.alloc_node(NodeKind::Document);
        let parsed = ferrum_html::parse_html(html);
        for child in parsed.children(parsed.root()) {
            let imp = rt.doc.import_subtree(&parsed, child);
            rt.doc.set_subtree_owner_doc(imp, doc_nid);
            rt.doc.append_child(doc_nid, imp);
        }
        doc_nid
    } else {
        create_blank_html_subdoc(rt, "")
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
    let inherited_base = rt.with_realm(parent_realm, |rt| rt.document_base_url.clone());

    // Install placeholder slot for new_id before switching into it.
    rt.realms.slots[new_id as usize] = Some(RealmSlot {
        meta: RealmMeta {
            global_obj: ObjId::new(0),
            global_env: EnvId(0),
            location: ObjId::new(0),
            document_root: sub_doc,
            document_obj: ObjId::new(0),
            parent_realm: Some(parent_realm),
            depth: parent_depth.saturating_add(1),
            active: true,
            scripts_allowed,
            doc_url: doc_url.to_owned(),
        },
        saved: Some(Box::new(RealmIntrinsics::empty(inherited_base))),
    });
    rt.realms.by_doc.insert(sub_doc, new_id);

    let saved_realm = rt.realms.current;
    // Prevent GC from running while new_id is half-constructed.
    rt.call_depth += 1;
    rt.switch_realm(new_id);
    rt.init_realm_intrinsics();

    // Wire same-origin browsing context links.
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
    if doc_obj.0 != 0 {
        rt.set_prop_raw(doc_obj, "defaultView", JsVal::Object(global_obj));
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

    // Connect nested iframes and execute inline scripts in newly parsed srcdoc.
    if initial_html.is_some() {
        let nested_iframes = connected_iframes_in(&rt.doc, sub_doc);
        for nested in nested_iframes {
            if is_blank_iframe_spec(&rt.doc, nested) {
                let _ = ensure_blank_iframe(rt, nested, new_id);
            }
        }
        run_parsed_subdoc_scripts(rt, sub_doc, new_id);
    }

    rt.switch_realm(saved_realm);
    Some(new_id)
}

/// Runs inline classic `<script>` elements inside an in-heap child document
/// (used for `srcdoc` navigation and `document.open()/write()/close()`).
pub(crate) fn run_parsed_subdoc_scripts(rt: &mut JsRuntime, sub_doc: NodeId, realm: RealmId) {
    if !rt.scripting_enabled || !rt.realms.scripts_allowed(realm) {
        return;
    }
    let scripts: Vec<NodeId> = rt
        .doc
        .descendant_ids(sub_doc)
        .filter(|&id| {
            rt.doc.as_element(id).is_some_and(|el| {
                el.namespace == ferrum_html::Namespace::Html && el.tag_name == "script"
            }) && !rt.doc.ancestors(id).iter().any(|&a| {
                rt.doc
                    .as_element(a)
                    .is_some_and(|e| matches!(e.tag_name.as_str(), "noscript" | "template"))
            })
        })
        .collect();
    if scripts.is_empty() {
        return;
    }
    rt.with_realm(realm, |rt| {
        for sid in scripts {
            if !rt.realms.is_active(realm) {
                break;
            }
            let Some(el) = rt.doc.as_element(sid) else {
                continue;
            };
            let kind = el.get_attr("type").unwrap_or("").trim().to_ascii_lowercase();
            if el.get_attr("nomodule").is_some()
                || !(kind.is_empty() || crate::vm::javascript_mime(&kind))
            {
                continue;
            }
            if el.get_attr("src").is_some() {
                continue;
            }
            let code = rt.doc.text_content(sid);
            if code.trim().is_empty() {
                continue;
            }
            let nonce = rt.doc.get_attribute(sid, "nonce");
            if rt
                .csp
                .as_ref()
                .is_some_and(|p| !p.allows_script_source(nonce.as_deref(), &code))
            {
                continue;
            }
            let prev = rt.current_script.replace(sid);
            let _ = rt.eval_script(&code);
            rt.current_script = prev;
        }
    });
}

/// Processes queued in-heap `srcdoc`/blank `load` events and cross-realm `postMessage` tasks.
pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    let mut ran_any = false;

    // 1. Drain current batch of pending in-heap iframe navigations / load events.
    let nav_count = rt.realms.pending_navs.len();
    for _ in 0..nav_count {
        let Some((frame, seq, nav)) = rt.realms.pending_navs.pop_front() else {
            break;
        };
        if rt.realms.pending_nav_seq.get(&frame) != Some(&seq) {
            continue;
        }
        rt.realms.pending_nav_seq.remove(&frame);
        let Some(parent_realm) = connected_active_realm(rt, frame) else {
            continue;
        };
        if rt.frames.opaque || !sandbox_allows(&rt.doc, frame, "allow-same-origin") {
            detach_frame_realm(rt, frame);
            rt.frames.restricted.insert(frame);
            continue;
        }
        match nav {
            PendingNav::BlankLoad => {
                if rt.realms.realm_for_frame(frame).is_none() {
                    continue;
                }
                ran_any = true;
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
            PendingNav::Srcdoc(html) => {
                detach_frame_realm(rt, frame);
                let scripts_allowed = sandbox_allows(&rt.doc, frame, "allow-scripts");
                if create_child_realm(
                    rt,
                    frame,
                    parent_realm,
                    "about:srcdoc",
                    scripts_allowed,
                    Some(&html),
                )
                .is_some()
                {
                    if rt.frames.host_managed && parent_realm == 0 {
                        rt.frames.write_seq = rt.frames.write_seq.wrapping_add(1).max(1);
                        let wseq = rt.frames.write_seq;
                        rt.frames.written_docs.insert(frame, (wseq, html));
                        rt.doc.mark_dirty();
                    }
                    ran_any = true;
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
            }
        }
    }

    // 2. Drain current batch of pending in-heap postMessage deliveries.
    let msg_count = rt.realms.pending_messages.len();
    for _ in 0..msg_count {
        let Some(msg) = rt.realms.pending_messages.pop_front() else {
            break;
        };
        if !rt.realms.is_active(msg.to_realm) {
            continue;
        }
        let target_origin = crate::frames::origin_string(rt);
        if let Some(dest) = &msg.destination
            && (dest != &target_origin || (dest == "null" && msg.from_realm != msg.to_realm))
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
            let (kind, data) = if msg.data.allowed(rt) {
                ("message", msg.data.restore(rt))
            } else {
                ("messageerror", JsVal::Null)
            };
            let ev = crate::events::create(rt, kind, true);
            rt.set_prop_raw(ev, "source", from_win);
            rt.set_prop_raw(ev, "origin", JsVal::str(msg.origin));
            rt.set_prop_raw(ev, "data", data);
            rt.set_prop_raw(ev, "isTrusted", JsVal::Bool(true));
            rt.step_budget = rt.task_budget();
            let target = rt.global_obj;
            crate::events::dispatch(rt, target, ev);
        });
    }

    ran_any
}
