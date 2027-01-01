//! Short-lived links to same-origin child realms. A node in the embedding
//! document has its own wrapper and arena ID. No heap IDs cross the boundary.
use super::*;
use crate::web_apis::wrap_dom_node;

pub(super) struct Mirror {
    pub(super) frame: NodeId,
    child: Parent,
    pub(super) realm: Option<u16>,
    pub(super) url: Url,
    local: HashMap<NodeId, NodeId>,
    remote: HashMap<NodeId, NodeId>,
    generation: Option<u64>,
    focused: Option<NodeId>,
    // Weak cache in the parent heap. A reachable wrapper keeps its ticket
    // alive in the child even after the corresponding property changes.
    methods: HashMap<u32, (ObjId, Rc<u32>)>,
}

// Only tickets cross the realm boundary. The child alone owns its heap IDs.
#[derive(Default)]
pub(super) struct Functions {
    next: u32,
    keys: HashMap<ObjId, u32>,
    pub(super) targets: HashMap<u32, (ObjId, Weak<u32>)>,
}

impl Functions {
    pub(super) fn capture(&mut self, target: ObjId) -> Option<Rc<u32>> {
        let key = match self.keys.get(&target) {
            Some(&key) => key,
            None => {
                self.next = self.next.checked_add(1)?;
                self.keys.insert(target, self.next);
                self.next
            }
        };
        if let Some(ticket) = self.targets.get(&key).and_then(|(_, weak)| weak.upgrade()) {
            return Some(ticket);
        }
        let ticket = Rc::new(key);
        self.targets.insert(key, (target, Rc::downgrade(&ticket)));
        Some(ticket)
    }
}

pub(crate) fn trace_functions(frames: &mut FrameState, mut mark: impl FnMut(ObjId)) {
    let Functions { keys, targets, .. } = &mut frames.functions;
    targets.retain(|_, (id, ticket)| {
        if ticket.strong_count() == 0 {
            keys.remove(id);
            false
        } else {
            mark(*id);
            true
        }
    });
}

pub(crate) fn sweep_functions(frames: &mut FrameState, marked: &[bool]) {
    for mirror in frames.mirrors.values_mut() {
        mirror.methods.retain(|_, (id, _)| marked[id.0]);
    }
    frames.parent_methods.retain(|_, (id, _)| marked[id.0]);
}

fn permitted(parent: &JsRuntime, frame: NodeId, child: &JsRuntime) -> bool {
    let Some(parent_realm) = crate::realms::connected_active_realm(parent, frame) else {
        return false;
    };
    !parent.frames.opaque
        && !child.frames.opaque
        && !parent.frames.restricted.contains(&frame)
        && matches!(parent.base_url.scheme.as_str(), "http" | "https")
        && parent.base_url.same_origin(&child.base_url)
        && (parent_realm == 0
            || (crate::realms::sandbox_allows_chain(parent, parent_realm, "allow-same-origin")
                && parent.realms.scripts_allowed(parent_realm)))
        && parent.doc.as_element(frame).is_some_and(|el| {
            el.tag_name == "iframe"
                && el.get_attr("sandbox").is_none_or(|flags| {
                    flags
                        .split_ascii_whitespace()
                        .any(|s| s.eq_ignore_ascii_case("allow-same-origin"))
                        && flags
                            .split_ascii_whitespace()
                            .any(|s| s.eq_ignore_ascii_case("allow-scripts"))
                })
        })
}

impl Mirror {
    pub(super) fn pinned_nodes(&self, out: &mut std::collections::HashSet<NodeId>) {
        out.insert(self.frame);
        if let Some(node) = self.focused {
            out.insert(node);
        }
        out.extend(self.local.keys().copied());
        out.extend(self.local.values().copied());
        out.extend(self.remote.keys().copied());
        out.extend(self.remote.values().copied());
    }

    pub(super) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.local
            .retain(|source, local| !freed.contains(source) && !freed.contains(local));
        self.remote
            .retain(|local, remote| !freed.contains(local) && !freed.contains(remote));
        if self.focused.is_some_and(|node| freed.contains(&node)) {
            self.focused = None;
        }
    }

    fn remember(&mut self, child: NodeId, local: NodeId) {
        self.local.insert(child, local);
        self.remote.insert(local, child);
    }

    // Reconcile in document order. Arena IDs are never recycled. Moving a
    // child reuses its original wrapper, including in a previous NodeList.
    // A replacement with an identical ID attribute is still a new node.
    fn sync(&mut self, outer: &mut Document, inner: &Document, sub: NodeId) {
        outer.set_doc_meta(
            sub,
            inner.doc_content_type(inner.root()),
            self.url.to_string(),
            inner.is_html_doc(inner.root()),
            inner.doc_wrapper_kind(inner.root()),
        );
        // Mirrored documents keep their own source document's resolved
        // compatibility mode instead of recomputing it from the parent's
        // doctype context. The source `about:srcdoc` fixed-mode flag is
        // copied too so `document.open()/write()/close()` on the mirror
        // cannot downgrade it to quirks.
        outer.set_fixed_no_quirks(sub, inner.is_fixed_no_quirks(inner.root()));
        let content_type = inner.doc_content_type(inner.root()).to_owned();
        outer.set_compat_override(
            sub,
            Some(inner.compat_mode(inner.root(), &content_type)),
        );
        if self.generation == Some(inner.dirty_generation) {
            return;
        }
        let mut pending = vec![(inner.root(), sub)];
        while let Some((from, to)) = pending.pop() {
            if let Some(root) = inner.shadow_root(from)
                && let Some(config) = inner.shadow(root)
                && let Some(copy) = outer.shadow_root(to).or_else(|| {
                    outer.attach_shadow(ferrum_html::ShadowRoot {
                        host: to,
                        ..*config
                    })
                })
            {
                self.remember(root, copy);
                pending.push((root, copy));
            }
            if let (Some(content), Some(copy)) =
                (inner.template_contents(from), outer.template_contents(to))
            {
                self.remember(content, copy);
                pending.push((content, copy));
            }
            let mut cursor = outer.nodes[to.0].first_child;
            for id in inner.child_ids(from) {
                let source = &inner.nodes[id.0].kind;
                let local = if let Some(&existing) = self.local.get(&id) {
                    let dst = &mut outer.nodes[existing.0].kind;
                    match (&mut *dst, source) {
                        (NodeKind::Element(a), NodeKind::Element(b))
                            if a.attribute_generation != b.attribute_generation
                                || a.input_value != b.input_value
                                || a.checked != b.checked
                                || a.default_checked != b.default_checked
                                || a.indeterminate != b.indeterminate
                                || a.selected != b.selected
                                || a.selection != b.selection
                                || a.selection_backward != b.selection_backward
                                || a.selection_initialized != b.selection_initialized
                                || a.dirty_value != b.dirty_value
                                || a.user_edited != b.user_edited
                                || a.custom_validity != b.custom_validity
                                || a.dirty_checked != b.dirty_checked
                                || a.disabled != b.disabled
                                || a.default_selected != b.default_selected
                                || a.bad_input != b.bad_input
                                || a.input_segment != b.input_segment
                                || a.input_buffer != b.input_buffer
                                || a.segment_fields != b.segment_fields =>
                        {
                            a.clone_from(b);
                        }
                        (NodeKind::Text(a), NodeKind::Text(b))
                        | (NodeKind::Comment(a), NodeKind::Comment(b))
                            if a != b =>
                        {
                            a.clone_from(b);
                        }
                        _ => {}
                    }
                    outer.set_cdata(existing, inner.is_cdata(id));
                    outer.set_pi_target(existing, inner.pi_target(id).map(str::to_owned));
                    existing
                } else {
                    let copy = outer.alloc_node(source.clone());
                    outer.set_cdata(copy, inner.is_cdata(id));
                    outer.set_pi_target(copy, inner.pi_target(id).map(str::to_owned));
                    if let Some(surface) = inner.canvas_surfaces.get(&id) {
                        outer.canvas_surfaces.insert(
                            copy,
                            ferrum_html::CanvasSurface::new(surface.width, surface.height),
                        );
                    }
                    self.remember(id, copy);
                    copy
                };
                if cursor == Some(local) {
                    cursor = outer.nodes[local.0].next_sibling;
                } else {
                    outer.insert_before(to, local, cursor);
                }
                if inner.nodes[id.0].first_child.is_some()
                    || outer.nodes[local.0].first_child.is_some()
                    || inner.template_contents(id).is_some()
                    || inner.shadow_root(id).is_some()
                {
                    pending.push((id, local));
                }
            }
            while let Some(stale) = cursor {
                cursor = outer.nodes[stale.0].next_sibling;
                outer.detach(stale);
            }
        }
        outer.mark_dirty();
        self.generation = Some(inner.dirty_generation);
    }
}

pub(super) fn install(
    rt: &mut JsRuntime,
    frame: NodeId,
    sub: NodeId,
    doc: &Document,
    url: &Url,
    base_url: &Url,
) {
    rt.doc.set_doc_meta(
        sub,
        doc.doc_content_type(doc.root()),
        url.to_string(),
        doc.is_html_doc(doc.root()),
        doc.doc_wrapper_kind(doc.root()),
    );
    // Mirror keeps the source document's own resolved compatibility mode and
    // `about:srcdoc` fixed-mode flag.
    rt.doc.set_fixed_no_quirks(sub, doc.is_fixed_no_quirks(doc.root()));
    let content_type = doc.doc_content_type(doc.root()).to_owned();
    rt.doc.set_compat_override(
        sub,
        Some(doc.compat_mode(doc.root(), &content_type)),
    );
    let realm = crate::realms::create_mirror_realm(rt, sub, url, base_url);
    let mut mirror = Mirror {
        frame,
        child: Parent::new(),
        realm,
        url: url.clone(),
        local: HashMap::new(),
        remote: HashMap::new(),
        generation: None,
        focused: None,
        methods: HashMap::new(),
    };
    mirror.remember(doc.root(), sub);
    mirror.sync(&mut rt.doc, doc, sub);
    rt.frames.mirrors.insert(sub, mirror);
}

pub(super) fn mirror_frame(rt: &JsRuntime, sub: NodeId) -> Option<NodeId> {
    rt.frames.mirrors.get(&sub).map(|m| m.frame)
}

/// The embedder owns the strong reference for one parent turn only.
pub fn link_child(parent: &mut JsRuntime, frame: NodeId, handle: &Parent) -> bool {
    let Some(&sub) = parent.iframe_docs.get(&frame) else {
        return false;
    };
    let Some(cell) = handle.upgrade() else {
        return false;
    };
    let Ok(mut child) = cell.try_borrow_mut() else {
        return false;
    };
    if !child.scripting_enabled || !permitted(parent, frame, &child) {
        return false;
    }
    let Some(link) = parent.frames.mirrors.get_mut(&sub) else {
        return false;
    };
    link.child = handle.clone();
    child.frames.embedding = Some((frame, sub));
    true
}

/// An event initiated by the child can have listeners on wrappers in
/// the parent. Check the original path first so ordinary child events
/// without external observers do not trigger a tree synchronization.
pub(crate) fn notify_parent(
    child: &JsRuntime,
    target: NodeId,
    path: impl Iterator<Item = NodeId>,
    observes: impl Fn(&JsRuntime, NodeId) -> bool,
    fire: impl FnOnce(&mut JsRuntime, NodeId) -> bool,
) -> Option<bool> {
    let (frame, sub) = child.frames.embedding?;
    if child.doc.nodes[target.0].owner_doc != child.doc.root() {
        return None;
    }
    let slot = same_origin_parent(child)?;
    let mut parent = slot.try_borrow_mut().ok()?;
    if !permitted(&parent, frame, child) || parent.iframe_docs.get(&frame) != Some(&sub) {
        return None;
    }
    let link = parent.frames.mirrors.get(&sub)?;
    if !path
        .filter_map(|n| link.local.get(&n))
        .any(|&n| observes(&parent, n))
    {
        return None;
    }
    // An input value or checked state need not change dirty_generation.
    // A detached target still dispatches along its pre-removal path.
    if child.doc.composed_root(target) == child.doc.root() {
        parent.frames.mirrors.get_mut(&sub)?.generation = None;
        refresh_child(&mut parent, frame, child);
    }
    let local = *parent.frames.mirrors.get(&sub)?.local.get(&target)?;
    Some(fire(&mut parent, local))
}

pub(crate) struct Detail(Data);

impl Detail {
    pub(crate) fn capture(rt: &JsRuntime, value: &JsVal) -> Option<Self> {
        copy_data(rt, value, 0, &mut 1_048_576, &mut HashSet::new()).map(Self)
    }

    pub(crate) fn restore(self, rt: &mut JsRuntime) -> JsVal {
        restore(rt, self.0)
    }
}

pub fn refresh_child(parent: &mut JsRuntime, frame: NodeId, child: &JsRuntime) {
    if let Some(&sub) = parent.iframe_docs.get(&frame)
        && permitted(parent, frame, child)
    {
        let mut realm_to_update = None;
        if let Some(link) = parent.frames.mirrors.get_mut(&sub) {
            link.url = child.base_url.clone();
            link.sync(&mut parent.doc, &child.doc, sub);
            link.focused = child.focused_node.and_then(|n| link.local.get(&n).copied());
            realm_to_update = link.realm;
        }
        if let Some(r) = realm_to_update {
            crate::realms::update_mirror_realm_url(parent, r, &child.base_url);
            if let Some(&doc_obj) = parent.dom_wrappers.get(&sub) {
                parent.with_realm(r, |rt| {
                    let proto = Some(crate::interfaces::prototype_for(rt, sub));
                    rt.heap[doc_obj.0].set_proto(proto);
                });
            }
        }
    }
}

pub(crate) fn refresh(rt: &mut JsRuntime, node: NodeId) {
    if rt.frames.mirrors.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[node.0].owner_doc;
    if let Some(link) = rt.frames.mirrors.get(&sub)
        && let Some(cell) = link.child.upgrade()
        && let Ok(child) = cell.try_borrow()
    {
        refresh_child(rt, link.frame, &child);
    }
}

pub(crate) fn focused(rt: &JsRuntime, doc: NodeId) -> Option<NodeId> {
    rt.frames.mirrors.get(&doc)?.focused
}

/// A connected frame document keeps wrapper expandos and listeners alive
/// even between host turns, when its temporary VM link is absent.
pub(crate) fn connected(rt: &JsRuntime, node: NodeId) -> bool {
    if rt.frames.mirrors.is_empty() {
        return false;
    }
    let doc = rt.doc.nodes[node.0].owner_doc;
    rt.frames.mirrors.get(&doc).is_some_and(|m| {
        rt.iframe_docs.get(&m.frame) == Some(&doc)
            && !rt.frames.restricted.contains(&m.frame)
            && rt.doc.composed_root(node) == doc
            && crate::realms::connected_active_realm(rt, m.frame).is_some()
    })
}

// A parent can still dispatch an event through a detached button in a
// previously returned NodeList. During child GC the parent may be suspended
// mid-call, so conservatively include its allocated objects until its next
// sweep. Only already mirrored nodes of the current document can match.
pub(crate) fn trace_parent_nodes(child: &JsRuntime, mut visit: impl FnMut(NodeId)) {
    let Some((frame, sub)) = child.frames.embedding else { return };
    let Some(slot) = same_origin_parent(child) else { return };
    let Ok(parent) = slot.try_borrow() else { return };
    if !permitted(&parent, frame, child) || parent.iframe_docs.get(&frame) != Some(&sub) {
        return;
    }
    let Some(link) = parent.frames.mirrors.get(&sub) else { return };
    let mut mapped = |id| {
        if let Some(&remote) = link.remote.get(&id) {
            visit(remote);
        }
    };
    for obj in &parent.heap {
        if obj.alive {
            parent.trace_dom_nodes(&obj.kind, &mut mapped);
        }
    }
    parent.doc.mutations.trace_nodes(mapped);
}

// Suspend the embedding VM in the borrowed slot while its child runs.
// A child handler may call a same-origin parent function synchronously.
// Recursive attempts to enter a busy slot fail try_borrow_mut. The guard
// restores both runtimes even if the embedder unwinds.
struct Turn<'a> {
    active: &'a mut JsRuntime,
    slot: Rc<RefCell<JsRuntime>>,
    previous: Parent,
    saved_passive_realm: Option<u16>,
}
impl<'a> Turn<'a> {
    fn enter(
        rt: &'a mut JsRuntime,
        frame: NodeId,
        slot: &Rc<RefCell<JsRuntime>>,
        mut child: std::cell::RefMut<'_, JsRuntime>,
    ) -> Self {
        let saved_passive_realm =
            (rt.realms.current != 0 && !rt.realms.is_active(rt.realms.current)).then(|| {
                let prev = rt.realms.current;
                let owner = crate::realms::connected_active_realm(rt, frame).unwrap_or(0);
                rt.switch_realm(owner);
                prev
            });
        let previous = std::mem::replace(&mut child.frames.parent, Rc::downgrade(slot));
        std::mem::swap(rt, &mut *child);
        drop(child);
        Self {
            active: rt,
            slot: Rc::clone(slot),
            previous,
            saved_passive_realm,
        }
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.active.frames.parent = std::mem::take(&mut self.previous);
        std::mem::swap(self.active, &mut *self.slot.borrow_mut());
        if let Some(prev) = self.saved_passive_realm {
            self.active.switch_realm(prev);
        }
    }
}

pub(crate) fn invoke<T>(
    rt: &mut JsRuntime,
    node: NodeId,
    call: impl FnOnce(&mut JsRuntime, NodeId) -> T,
) -> Option<T> {
    if rt.frames.mirrors.is_empty() {
        return None;
    }
    let sub = rt.doc.nodes[node.0].owner_doc;
    let link = rt.frames.mirrors.get(&sub)?;
    let frame = link.frame;
    let foreign = *link.remote.get(&node)?;
    let slot = link.child.upgrade()?;
    let child = slot.try_borrow_mut().ok()?;
    if !permitted(rt, frame, &child)
        || !child.scripting_enabled
        || rt.iframe_docs.get(&frame) != Some(&sub)
        || child.doc.get(foreign).is_none()
        || ferrum_platform::stack_is_low()
    {
        return None;
    }
    let parent_idle = rt.is_checkpoint_idle();
    let turn = Turn::enter(rt, frame, &slot, child);
    turn.active.begin_task();
    let result = turn.active.with_canvas_batch(|inner| call(inner, foreign));
    // Per HTML §8.1.6, only perform a microtask checkpoint when returning to an
    // empty JS execution stack. When the parent is mid-stack, mark any queued
    // child microtasks pending so the enclosing checkpoint drains them before
    // any macrotask in the similar-origin agent runs.
    if parent_idle
        && turn.active.is_checkpoint_idle()
        && !crate::interrupt::requested()
        && turn.active.has_pending_microtasks()
    {
        turn.active.drain_microtasks_reclaiming();
    } else {
        turn.active.mark_pending_microtasks();
    }
    // A child driven exclusively by calls from the parent may never run an
    // independent timer. Once the call has returned, only copied data and
    // stable DOM IDs can leave this realm. Reuse normal GC thresholds here.
    if !turn.active.checkpoint_pending && !turn.active.doc.mutations.busy() {
        turn.active.maybe_collect_garbage();
    }
    let dirty = turn.active.dom_mutated || turn.active.focus_changed;
    drop(turn);
    if dirty && let Some(link) = rt.frames.mirrors.get_mut(&sub) {
        link.generation = None;
    }
    Some(result)
}

pub(crate) fn any_child_microtasks_pending(rt: &JsRuntime) -> bool {
    if rt.frames.mirrors.is_empty() {
        return false;
    }
    rt.frames.mirrors.iter().any(|(&sub, link)| {
        rt.iframe_docs.get(&link.frame) == Some(&sub)
            && link.child.upgrade().is_some_and(|cell| {
                cell.try_borrow().is_ok_and(|child| {
                    child.scripting_enabled
                        && child.is_checkpoint_idle()
                        && permitted(rt, link.frame, &child)
                        && child.has_pending_microtasks()
                })
            })
    })
}

pub(crate) fn drain_child_microtasks(
    rt: &mut JsRuntime,
    limit: usize,
    remaining: &mut usize,
    jobs_left: &mut usize,
    time_budget_ms: &mut f64,
    ran_any: &mut bool,
) -> bool {
    if rt.frames.mirrors.is_empty() || *jobs_left == 0 || *remaining == 0 {
        return false;
    }
    let candidates: Vec<(NodeId, NodeId)> = rt
        .frames
        .mirrors
        .iter()
        .filter_map(|(&sub, link)| {
            if rt.iframe_docs.get(&link.frame) != Some(&sub) {
                return None;
            }
            let cell = link.child.upgrade()?;
            let child = cell.try_borrow().ok()?;
            (child.scripting_enabled
                && child.is_checkpoint_idle()
                && permitted(rt, link.frame, &child)
                && child.has_pending_microtasks())
            .then_some((sub, link.frame))
        })
        .collect();
    if candidates.is_empty() {
        return false;
    }
    let before_jobs = *jobs_left;
    for (sub, frame) in candidates {
        if *jobs_left == 0
            || *remaining == 0
            || crate::interrupt::requested()
            || (*ran_any && *time_budget_ms <= 0.0)
            || ferrum_platform::stack_is_low()
        {
            break;
        }
        let Some(slot) = rt
            .frames
            .mirrors
            .get(&sub)
            .filter(|link| link.frame == frame && rt.iframe_docs.get(&frame) == Some(&sub))
            .and_then(|link| link.child.upgrade())
        else {
            continue;
        };
        let Ok(child) = slot.try_borrow_mut() else {
            continue;
        };
        if !child.scripting_enabled
            || !child.is_checkpoint_idle()
            || !permitted(rt, frame, &child)
            || !child.has_pending_microtasks()
        {
            continue;
        }
        let turn = Turn::enter(rt, frame, &slot, child);
        turn.active.with_canvas_batch(|inner| {
            inner.checkpoint_budgeted(limit, remaining, jobs_left, time_budget_ms, ran_any, true);
        });
        let dirty = turn.active.dom_mutated || turn.active.focus_changed;
        drop(turn);
        if dirty && let Some(link) = rt.frames.mirrors.get_mut(&sub) {
            link.generation = None;
        }
    }
    *jobs_left != before_jobs
}

fn primitive(value: &JsVal) -> Option<JsVal> {
    (!matches!(value, JsVal::Object(_) | JsVal::Symbol(_))).then(|| value.clone())
}

pub(crate) fn read(rt: &mut JsRuntime, node: NodeId, key: &str) -> Option<Result<JsVal, JsVal>> {
    if rt.frames.mirrors.is_empty() || rt.doc.nodes[node.0].owner_doc == rt.doc.root() {
        return None;
    }
    if matches!(
        key,
        "value"
            | "defaultValue"
            | "defaultChecked"
            | "valueAsNumber"
            | "max"
            | "min"
            | "low"
            | "high"
            | "optimum"
            | "position"
            | "checked"
            | "indeterminate"
            | "selected"
            | "selectedIndex"
            | "disabled"
            | "willValidate"
            | "validationMessage"
            | "selectionStart"
            | "selectionEnd"
            | "selectionDirection"
            | "offsetWidth"
            | "offsetHeight"
            | "offsetLeft"
            | "offsetTop"
            | "clientWidth"
            | "clientHeight"
            | "scrollWidth"
            | "scrollHeight"
            | "scrollLeft"
            | "scrollTop"
            | "baseURI"
            | "URL"
            | "documentURI"
            | "visibilityState"
    ) {
        return invoke(rt, node, |inner, id| {
            let receiver = wrap_dom_node(inner, id);
            inner
                .get_prop(&receiver, key)
                .map(|v| primitive(&v).unwrap_or(JsVal::Undefined))
                .map_err(|e| inner.format_console_val(&e, 0))
        })
        .map(|result| result.map_err(|e| rt.throw_str(e)));
    }
    if matches!(
        key,
        "innerHTML"
            | "outerHTML"
            | "innerText"
            | "textContent"
            | "className"
            | "id"
            | "activeElement"
            | "body"
            | "head"
            | "documentElement"
            | "children"
            | "childNodes"
            | "childElementCount"
            | "firstChild"
            | "lastChild"
            | "firstElementChild"
            | "lastElementChild"
            | "nextSibling"
            | "previousSibling"
            | "nextElementSibling"
            | "previousElementSibling"
            | "parentNode"
            | "parentElement"
            | "isConnected"
            | "validity"
            | "valueAsDate"
            | "form"
            | "control"
            | "labels"
    ) {
        refresh(rt, node);
    }
    None
}

pub(crate) fn write(
    rt: &mut JsRuntime,
    node: NodeId,
    key: &str,
    value: &JsVal,
) -> Option<Result<bool, JsVal>> {
    if rt.frames.mirrors.is_empty()
        || rt.doc.nodes[node.0].owner_doc == rt.doc.root()
        || !matches!(
            key,
            "value"
                | "defaultValue"
                | "defaultChecked"
                | "valueAsNumber"
                | "max"
                | "min"
                | "low"
                | "high"
                | "optimum"
                | "checked"
                | "indeterminate"
                | "selected"
                | "selectedIndex"
                | "disabled"
                | "readOnly"
                | "hidden"
                | "id"
                | "className"
                | "innerText"
                | "textContent"
                | "innerHTML"
                | "outerHTML"
                | "selectionStart"
                | "selectionEnd"
                | "selectionDirection"
                | "scrollTop"
                | "scrollLeft"
                | "title"
        )
    {
        return None;
    }
    let value = primitive(value)?;
    invoke(rt, node, |inner, id| {
        let receiver = wrap_dom_node(inner, id);
        inner
            .set_prop(&receiver, key, value)
            .map(|_| true)
            .map_err(|e| inner.format_console_val(&e, 0))
    })
    .map(|result| result.map_err(|e| rt.throw_str(e)))
}

pub(crate) fn method(
    rt: &mut JsRuntime,
    node: NodeId,
    name: &str,
    args: &[JsVal],
) -> Option<Result<JsVal, JsVal>> {
    if rt.frames.mirrors.is_empty() || rt.doc.nodes[node.0].owner_doc == rt.doc.root() {
        return None;
    }
    let values = args.iter().map(primitive).collect::<Option<Vec<_>>>()?;
    let outcome = invoke(rt, node, |inner, id| {
        let receiver = wrap_dom_node(inner, id);
        let method = inner
            .get_prop(&receiver, name)
            .map_err(|e| inner.format_console_val(&e, 0))?;
        let JsVal::Object(f) = method else {
            return Err(format!("TypeError: {name} is not callable"));
        };
        inner
            .call_function(f, receiver, &values)
            .map(|v| primitive(&v).unwrap_or(JsVal::Undefined))
            .map_err(|e| inner.format_console_val(&e, 0))
    })?;
    if outcome.is_ok() && matches!(name, "focus" | "blur") {
        let frame = rt
            .frames
            .mirrors
            .get(&rt.doc.nodes[node.0].owner_doc)
            .map(|link| link.frame);
        if let Some(frame) = frame {
            let previous = rt.focused_node;
            if name == "focus" {
                if previous != Some(frame) {
                    if let Some(old) = previous {
                        rt.doc.mark_tree_mutated(old);
                    }
                    rt.focused_node = Some(frame);
                    rt.focus_changed = true;
                    rt.doc.mark_tree_mutated(frame);
                    rt.doc.mark_dirty();
                    rt.view.invalidate_interaction_styles();
                }
            } else if previous == Some(frame) {
                rt.doc.mark_tree_mutated(frame);
                rt.focused_node = None;
                rt.focus_changed = true;
                rt.doc.mark_dirty();
                rt.view.invalidate_interaction_styles();
            }
        }
    }
    Some(outcome.map_err(|e| rt.throw_str(e)))
}

pub(crate) fn rect(rt: &mut JsRuntime, node: NodeId) -> Option<(f32, f32, f32, f32)> {
    invoke(rt, node, |inner, id| {
        inner.flush_element_layout(id);
        crate::view::rect(inner, id)
    })
    .flatten()
}

pub(crate) fn range<T>(
    rt: &mut JsRuntime,
    r: &crate::dom_traversal_range::RangeState,
    measure: impl FnOnce(&mut JsRuntime, &crate::dom_traversal_range::RangeState) -> T,
) -> Option<T> {
    let doc = rt.doc.nodes[r.start_container.0].owner_doc;
    let end = *rt.frames.mirrors.get(&doc)?.remote.get(&r.end_container)?;
    invoke(rt, r.start_container, |child, start| {
        let mapped = crate::dom_traversal_range::RangeState {
            start_container: start,
            end_container: end,
            ..r.clone()
        };
        measure(child, &mapped)
    })
}

enum Export {
    Value(Data),
    Node(NodeId),
    Function(Rc<u32>),
    ParentFunction(u32),
}

fn export(child: &mut JsRuntime, value: &JsVal) -> Option<Export> {
    if let JsVal::Object(o) = value {
        if let ObjectKind::DomNode(id) = child.heap[o.0].kind {
            return Some(Export::Node(id));
        }
        if let Some((&ticket_id, _)) = child
            .frames
            .parent_methods
            .iter()
            .find(|(_, (id, _))| *id == *o)
        {
            return Some(Export::ParentFunction(ticket_id));
        }
        if matches!(
            child.heap[o.0].kind,
            ObjectKind::Function(JsFunction::Native { name: "eval", .. })
        ) {
            return child.frames.functions.capture(*o).map(Export::Function);
        }
        if let ObjectKind::Function(JsFunction::Native { name, .. }) = &child.heap[o.0].kind
            && (child.heap[o.0].constructible
                || child.heap[o.0].props.contains_key("prototype")
                || matches!(*name, "Symbol" | "BigInt"))
        {
            // Built-in ES constructors & WebIDL interface constructors are served from
            // `mirror_realm` so `new win.Document()`, `elt instanceof win.Element`,
            // `Object.getPrototypeOf(win.TypeError) === win.Error`, and cross-realm
            // `DOMException`/`TypeError` matching preserve full realm constructor identity.
            return None;
        }
        if callable(child, *o) {
            return child.frames.functions.capture(*o).map(Export::Function);
        }
    }
    copy_data(child, value, 0, &mut 1_048_576, &mut HashSet::new()).map(Export::Value)
}

fn returned(rt: &mut JsRuntime, sub: NodeId, value: Export) -> Result<JsVal, JsVal> {
    match value {
        Export::Value(data) => Ok(restore(rt, data)),
        Export::Node(remote) => {
            refresh(rt, sub);
            let id = rt
                .frames
                .mirrors
                .get(&sub)
                .and_then(|m| m.local.get(&remote))
                .copied();
            Ok(id.map_or(JsVal::Null, |n| wrap_dom_node(rt, n)))
        }
        Export::ParentFunction(ticket_id) => rt
            .frames
            .functions
            .targets
            .get(&ticket_id)
            .map(|&(f, _)| JsVal::Object(f))
            .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError")),
        Export::Function(_) => Err(throw_dom_exception(rt, 25, "DataCloneError")),
    }
}

enum ChildCallArg {
    Data(Data),
    RemoteNode(NodeId),
}

/// Bind to the function read from this document. Do not run the property
/// getter again, or redirect a saved method after navigation.
fn call_child(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (JsVal::Number(doc), Some((JsVal::Number(key), args))) = (this, args.split_first()) else {
        return Err(rt.throw_str("TypeError: invalid child method"));
    };
    let sub = NodeId(doc as usize);
    let ticket = rt
        .frames
        .mirrors
        .get(&sub)
        .and_then(|m| m.methods.get(&(*key as u32)))
        .map(|(_, ticket)| Rc::clone(ticket))
        .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError"))?;
    let mut limit = 1_048_576;
    let mut params = Vec::with_capacity(args.len());
    for arg in args {
        if let JsVal::Object(o) = arg
            && let ObjectKind::DomNode(local_nid) = rt.heap[o.0].kind
            && let Some(&remote_nid) = rt
                .frames
                .mirrors
                .get(&sub)
                .and_then(|m| m.remote.get(&local_nid))
        {
            params.push(ChildCallArg::RemoteNode(remote_nid));
            continue;
        }
        params.push(ChildCallArg::Data(
            copy_data(rt, arg, 0, &mut limit, &mut HashSet::new())
                .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?,
        ));
    }
    let result = invoke(rt, sub, |child, _| {
        let global = JsVal::Object(child.global_obj);
        let Some(&(f, ref weak)) = child.frames.functions.targets.get(&*ticket) else {
            return Err("TypeError: child method is no longer available".to_owned());
        };
        if !weak.ptr_eq(&Rc::downgrade(&ticket))
            || !(callable(child, f)
                || matches!(
                    child.heap[f.0].kind,
                    ObjectKind::Function(JsFunction::Native { name: "eval", .. })
                ))
        {
            return Err("TypeError: not a page function".to_owned());
        }
        let values: Vec<_> = params
            .into_iter()
            .map(|param| match param {
                ChildCallArg::Data(data) => restore(child, data),
                ChildCallArg::RemoteNode(nid) => wrap_dom_node(child, nid),
            })
            .collect();
        let value = child
            .call_function(f, global, &values)
            .map_err(|e| child.format_console_val(&e, 0))?;
        Ok(export(child, &value))
    })
    .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError"))?
    .map_err(|e| rt.throw_str(e))?
    .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?;
    returned(rt, sub, result)
}

enum ParentCallArg {
    Data(Data),
    ChildNode(NodeId),
    Error {
        name: String,
        message: String,
    },
    Event {
        child_ev: ObjId,
        event_type: String,
        bubbles: bool,
        cancelable: bool,
        message: Option<String>,
        target_remote: Option<NodeId>,
    },
}

struct ParentTurn<'a> {
    active: &'a mut JsRuntime,
    slot: Rc<RefCell<JsRuntime>>,
}

impl Drop for ParentTurn<'_> {
    fn drop(&mut self) {
        std::mem::swap(self.active, &mut *self.slot.borrow_mut());
    }
}

fn marshal_arg_for_parent(child: &mut JsRuntime, arg: &JsVal, limit: &mut usize) -> ParentCallArg {
    if let JsVal::Object(oid) = *arg {
        if let ObjectKind::DomNode(nid) = child.heap[oid.0].kind {
            return ParentCallArg::ChildNode(nid);
        }
        if matches!(child.heap[oid.0].kind, ObjectKind::Error(_)) {
            let name = child
                .get_prop(arg, "name")
                .ok()
                .map(|v| child.val_to_string(&v))
                .unwrap_or_else(|| String::from("Error"));
            let message = child
                .get_prop(arg, "message")
                .ok()
                .map(|v| child.val_to_string(&v))
                .unwrap_or_default();
            return ParentCallArg::Error { name, message };
        }
        if child.events.is_event_or_signal(oid) {
            let prop = |child: &JsRuntime, k: &str| {
                child.heap[oid.0].props.get(k).map(|s| s.value.clone())
            };
            let event_type = match prop(child, "type") {
                Some(JsVal::Str(s)) => s.to_string(),
                _ => String::from("event"),
            };
            let bubbles = prop(child, "bubbles").is_some_and(|v| v.to_bool());
            let cancelable = prop(child, "cancelable").is_some_and(|v| v.to_bool());
            let message = match prop(child, "message") {
                Some(JsVal::Str(s)) => Some(s.to_string()),
                _ => None,
            };
            let target_remote = prop(child, "target").and_then(|v| {
                if let JsVal::Object(to) = v
                    && let ObjectKind::DomNode(nid) = child.heap[to.0].kind
                {
                    Some(nid)
                } else {
                    None
                }
            });
            return ParentCallArg::Event {
                child_ev: oid,
                event_type,
                bubbles,
                cancelable,
                message,
                target_remote,
            };
        }
    }
    if let Some(d) = copy_data(child, arg, 0, limit, &mut HashSet::new()) {
        return ParentCallArg::Data(d);
    }
    let JsVal::Object(oid) = *arg else {
        return ParentCallArg::Data(Data::Undefined);
    };
    // Shallow best-effort fallback for non-clonable objects so cross-frame callbacks
    // never fail with a spurious DataCloneError.
    let mut fields = Vec::new();
    let keys: Vec<(String, JsVal)> = child.heap[oid.0]
        .props
        .iter()
        .filter(|(k, s)| !k.starts_with("@@") && !s.accessor)
        .map(|(k, s)| (k.as_ref().to_owned(), s.value.clone()))
        .collect();
    for (k, v) in keys {
        if let Some(d) = copy_data(child, &v, 1, limit, &mut HashSet::new()) {
            fields.push((k, d));
        }
    }
    ParentCallArg::Data(Data::Fields(fields))
}

fn call_parent(child: &mut JsRuntime, _this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some((JsVal::Number(key), call_args)) = args.split_first() else {
        return Err(child.throw_str("TypeError: invalid parent callback"));
    };
    let ticket_id = *key as u32;
    let ticket = child
        .frames
        .parent_methods
        .get(&ticket_id)
        .map(|(_, t)| Rc::clone(t))
        .ok_or_else(|| throw_dom_exception(child, 18, "SecurityError"))?;
    let (frame, sub) = child
        .frames
        .embedding
        .ok_or_else(|| throw_dom_exception(child, 18, "SecurityError"))?;
    let slot =
        same_origin_parent(child).ok_or_else(|| throw_dom_exception(child, 18, "SecurityError"))?;
    if ferrum_platform::stack_is_low() || slot.try_borrow_mut().is_err() {
        return Err(throw_dom_exception(child, 18, "SecurityError"));
    }
    let mut limit = 1_048_576;
    let params: Vec<ParentCallArg> = call_args
        .iter()
        .map(|a| marshal_arg_for_parent(child, a, &mut limit))
        .collect();

    let mut event_propagation: Vec<(ObjId, bool, bool, bool)> = Vec::new();
    let outcome: Result<Option<Data>, String> = {
        std::mem::swap(child, &mut *slot.borrow_mut());
        let turn = ParentTurn {
            active: child,
            slot: Rc::clone(&slot),
        };
        let parent = &mut *turn.active;
        let allowed = {
            let child_ref = turn.slot.borrow();
            permitted(parent, frame, &child_ref) && parent.iframe_docs.get(&frame) == Some(&sub)
        };
        if !allowed {
            Err(String::from("SecurityError: cross-origin access denied"))
        } else {
            let fn_target = parent
                .frames
                .functions
                .targets
                .get(&*ticket)
                .filter(|(_, weak)| weak.ptr_eq(&Rc::downgrade(&ticket)))
                .map(|&(f, _)| f);
            if let Some(f) = fn_target
                && callable(parent, f)
            {
                let mut parent_args = Vec::with_capacity(params.len());
                let mut tracked_events: Vec<(ObjId, ObjId)> = Vec::new();
                for p in params {
                    match p {
                        ParentCallArg::Data(d) => parent_args.push(restore(parent, d)),
                        ParentCallArg::ChildNode(remote_nid) => {
                            let local = parent
                                .frames
                                .mirrors
                                .get(&sub)
                                .and_then(|m| m.local.get(&remote_nid))
                                .copied();
                            parent_args
                                .push(local.map_or(JsVal::Null, |n| wrap_dom_node(parent, n)));
                        }
                        ParentCallArg::Error { name, message } => {
                            parent_args
                                .push(crate::errors::exception(parent, &format!("{name}: {message}")));
                        }
                        ParentCallArg::Event {
                            child_ev,
                            event_type,
                            bubbles,
                            cancelable,
                            message,
                            target_remote,
                        } => {
                            let pev = crate::events::create(parent, &event_type, true);
                            parent.set_prop_raw(pev, "bubbles", JsVal::Bool(bubbles));
                            parent.set_prop_raw(pev, "cancelable", JsVal::Bool(cancelable));
                            if let Some(msg) = message {
                                parent.set_prop_raw(pev, "message", JsVal::str(msg));
                            }
                            if let Some(rem) = target_remote {
                                let local = parent
                                    .frames
                                    .mirrors
                                    .get(&sub)
                                    .and_then(|m| m.local.get(&rem))
                                    .copied();
                                let tv = local.map_or(JsVal::Null, |n| wrap_dom_node(parent, n));
                                parent.set_prop_raw(pev, "target", tv.clone());
                                parent.set_prop_raw(pev, "currentTarget", tv);
                            }
                            tracked_events.push((child_ev, pev));
                            parent_args.push(JsVal::Object(pev));
                        }
                    }
                }
                let global = JsVal::Object(parent.global_obj);
                let call_res = parent.call_function(f, global, &parent_args);
                for (cev, pev) in tracked_events {
                    let flag = |parent: &JsRuntime, k: &str| {
                        parent.heap[pev.0]
                            .props
                            .get(k)
                            .is_some_and(|s| s.value.to_bool())
                    };
                    event_propagation.push((
                        cev,
                        flag(parent, "_stopped"),
                        flag(parent, "_imm_stopped"),
                        flag(parent, "defaultPrevented"),
                    ));
                }
                match call_res {
                    Ok(ret) => {
                        let ret_data =
                            copy_data(parent, &ret, 0, &mut 1_048_576, &mut HashSet::new());
                        Ok(ret_data)
                    }
                    Err(e) => Err(parent.format_console_val(&e, 0)),
                }
            } else {
                Err(String::from("TypeError: parent callback is no longer available"))
            }
        }
    };

    for (cev, stopped, imm_stopped, prevented) in event_propagation {
        if stopped {
            child.set_prop_raw(cev, "_stopped", JsVal::Bool(true));
            child.set_prop_raw(cev, "cancelBubble", JsVal::Bool(true));
        }
        if imm_stopped {
            child.set_prop_raw(cev, "_imm_stopped", JsVal::Bool(true));
        }
        if prevented {
            child.set_prop_raw(cev, "defaultPrevented", JsVal::Bool(true));
            child.set_prop_raw(cev, "returnValue", JsVal::Bool(false));
        }
    }

    match outcome {
        Ok(Some(d)) => Ok(restore(child, d)),
        Ok(None) => Ok(JsVal::Undefined),
        Err(msg) => Err(child.throw_str(msg)),
    }
}

fn wrap_parent_function_in_child(child: &mut JsRuntime, ticket: Rc<u32>) -> ObjId {
    if let Some((id, saved)) = child.frames.parent_methods.get(&*ticket)
        && Rc::ptr_eq(saved, &ticket)
    {
        return *id;
    }
    let target = child.alloc_native_fn("Window", call_parent);
    child.heap[target.0].constructible = false;
    let bound = child.alloc_obj(
        Some(child.function_proto),
        ObjectKind::Function(JsFunction::bound(
            target,
            JsVal::Undefined,
            vec![JsVal::Number(f64::from(*ticket))],
        )),
    );
    child.heap[bound.0].constructible = false;
    child
        .frames
        .parent_methods
        .insert(*ticket, (bound, ticket));
    bound
}

pub(super) fn window_get(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
) -> Option<Result<JsVal, JsVal>> {
    let sub = *rt.iframe_docs.get(&frame)?;
    let value = invoke(rt, sub, |child, _| {
        let global = JsVal::Object(child.global_obj);
        let v = child
            .get_prop(&global, key)
            .map_err(|e| child.format_console_val(&e, 0))?;
        Ok::<_, String>(export(child, &v))
    })?;
    let value = match value {
        Ok(Some(value)) => value,
        Ok(None) => return None, // native interfaces are constructed locally
        Err(e) => return Some(Err(rt.throw_str(e))),
    };
    let Export::Function(ticket) = value else {
        return Some(returned(rt, sub, value));
    };
    if let Some((id, saved)) = rt.frames.mirrors.get(&sub)?.methods.get(&*ticket)
        && Rc::ptr_eq(saved, &ticket)
    {
        return Some(Ok(JsVal::Object(*id)));
    }
    let target = rt.alloc_native_fn("Window", call_child);
    rt.heap[target.0].constructible = false;
    let bound = rt.alloc_obj(
        Some(rt.function_proto),
        ObjectKind::Function(JsFunction::bound(
            target,
            JsVal::Number(sub.0 as f64),
            vec![JsVal::Number(f64::from(*ticket))],
        )),
    );
    rt.heap[bound.0].constructible = false;
    rt.frames.mirrors.get_mut(&sub)?.methods.insert(*ticket, (bound, ticket));
    Some(Ok(JsVal::Object(bound)))
}

pub(super) fn wrap_child_function_in_parent(
    parent: &mut JsRuntime,
    frame: NodeId,
    ticket: Rc<u32>,
) -> Option<ObjId> {
    let sub = *parent.iframe_docs.get(&frame)?;
    if !parent.frames.mirrors.contains_key(&sub) {
        return None;
    }
    if let Some((id, saved)) = parent.frames.mirrors.get(&sub)?.methods.get(&*ticket)
        && Rc::ptr_eq(saved, &ticket)
    {
        return Some(*id);
    }
    let target = parent.alloc_native_fn("Window", call_child);
    parent.heap[target.0].constructible = false;
    let bound = parent.alloc_obj(
        Some(parent.function_proto),
        ObjectKind::Function(JsFunction::bound(
            target,
            JsVal::Number(sub.0 as f64),
            vec![JsVal::Number(f64::from(*ticket))],
        )),
    );
    parent.heap[bound.0].constructible = false;
    parent
        .frames
        .mirrors
        .get_mut(&sub)?
        .methods
        .insert(*ticket, (bound, ticket));
    Some(bound)
}

pub(super) fn unwrap_child_function_ticket(
    parent: &JsRuntime,
    frame: NodeId,
    parent_func: ObjId,
) -> Option<Rc<u32>> {
    let sub = *parent.iframe_docs.get(&frame)?;
    let mirror = parent.frames.mirrors.get(&sub)?;
    mirror
        .methods
        .values()
        .find_map(|(id, ticket)| (*id == parent_func).then(|| Rc::clone(ticket)))
}

enum WindowSetPayload {
    Data(Data),
    ChildFnTicket(Rc<u32>),
    ParentFnTicket(Rc<u32>),
}

fn prepare_window_set_payload(
    rt: &mut JsRuntime,
    frame: NodeId,
    value: &JsVal,
) -> Option<WindowSetPayload> {
    if let JsVal::Object(fn_oid) = *value
        && callable(rt, fn_oid)
    {
        if let Some(child_ticket) = unwrap_child_function_ticket(rt, frame, fn_oid) {
            return Some(WindowSetPayload::ChildFnTicket(child_ticket));
        }
        let ticket = rt.frames.functions.capture(fn_oid)?;
        return Some(WindowSetPayload::ParentFnTicket(ticket));
    }
    copy_data(rt, value, 0, &mut 1_048_576, &mut HashSet::new()).map(WindowSetPayload::Data)
}

fn materialize_window_set_payload(child: &mut JsRuntime, payload: WindowSetPayload) -> JsVal {
    match payload {
        WindowSetPayload::Data(data) => restore(child, data),
        WindowSetPayload::ChildFnTicket(ticket) => child
            .frames
            .functions
            .targets
            .get(&*ticket)
            .map_or(JsVal::Undefined, |&(f, _)| JsVal::Object(f)),
        WindowSetPayload::ParentFnTicket(ticket) => {
            JsVal::Object(wrap_parent_function_in_child(child, ticket))
        }
    }
}

pub(super) fn window_set(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
    value: &JsVal,
) -> Option<Result<JsVal, JsVal>> {
    let sub = *rt.iframe_docs.get(&frame)?;
    let payload = prepare_window_set_payload(rt, frame, value)?;
    invoke(rt, sub, |child, _| {
        if let Some(slot) = child.own_slot(child.global_obj, key)
            && ((slot.accessor && slot.setter().is_none()) || (!slot.accessor && !slot.writable))
        {
            return Ok(JsVal::Bool(false));
        }
        let v = materialize_window_set_payload(child, payload);
        child
            .set_prop(&JsVal::Object(child.global_obj), key, v)
            .map(|_| JsVal::Bool(true))
            .map_err(|e| child.format_console_val(&e, 0))
    })
    .map(|result| result.map_err(|e| rt.throw_str(e)))
}

pub(super) fn window_define_data(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
    enumerable: Option<bool>,
    configurable: Option<bool>,
    writable: Option<bool>,
    value: Option<&JsVal>,
) -> Option<Result<(bool, Option<(bool, bool, bool)>), JsVal>> {
    let sub = *rt.iframe_docs.get(&frame)?;
    let payload = match value {
        Some(v) => Some(prepare_window_set_payload(rt, frame, v)?),
        None => None,
    };
    invoke(rt, sub, |child, _| {
        let desc = child.alloc_plain_obj();
        if let Some(b) = enumerable {
            child.set_prop_raw(desc, "enumerable", JsVal::Bool(b));
        }
        if let Some(b) = configurable {
            child.set_prop_raw(desc, "configurable", JsVal::Bool(b));
        }
        if let Some(b) = writable {
            child.set_prop_raw(desc, "writable", JsVal::Bool(b));
        }
        if let Some(p) = payload {
            let v = materialize_window_set_payload(child, p);
            child.set_prop_raw(desc, "value", v);
        }
        let global = child.global_obj;
        let ok = child
            .ordinary_define_from_desc(global, key, desc)
            .map_err(|e| child.format_console_val(&e, 0))?;
        let flags = ok
            .then(|| child.own_slot(global, key))
            .flatten()
            .map(|s| (s.writable, s.enumerable, s.configurable));
        Ok::<_, String>((ok, flags))
    })
    .map(|result| result.map_err(|e| rt.throw_str(e)))
}

/// Propagates `removeChild` / `remove` on a mirrored child-`Tab` node back into `child.doc`.
pub(crate) fn detach_in_mirror(rt: &mut JsRuntime, node: NodeId) {
    if rt.frames.mirrors.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[node.0].owner_doc;
    if !rt
        .frames
        .mirrors
        .get(&sub)
        .is_some_and(|m| m.remote.contains_key(&node))
    {
        return;
    }
    let _ = invoke(rt, node, |child, remote_id| {
        if child.doc.nodes[remote_id.0].parent.is_some() {
            crate::dom_traversal_range::notify_dom_pre_remove(child, remote_id);
            child.doc.detach(remote_id);
            child.dom_mutated = true;
        }
    });
}

/// Propagates cross-document adoption (`adoptNode` / `appendChild` into another document)
/// of a mirrored child-`Tab` node back into `source_child.doc`, detaching `remote_id` and
/// moving its `owner_doc` in `source_child.doc` onto a fresh inert `Document` so any
/// in-flight `<script>` inside `remote_id` aborts at HTML §4.12.1.1 Step 2!
pub(crate) fn adopt_out_of_mirror(rt: &mut JsRuntime, node: NodeId, _new_owner: NodeId) {
    if rt.frames.mirrors.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[node.0].owner_doc;
    if !rt
        .frames
        .mirrors
        .get(&sub)
        .is_some_and(|m| m.remote.contains_key(&node))
    {
        return;
    }
    let _ = invoke(rt, node, |source_child, remote_id| {
        if source_child.doc.nodes[remote_id.0].parent.is_some() {
            crate::dom_traversal_range::notify_dom_pre_remove(source_child, remote_id);
            source_child.doc.detach(remote_id);
        }
        let adopted_doc = source_child.doc.alloc_node(NodeKind::Document);
        source_child
            .doc
            .set_subtree_owner_doc(remote_id, adopted_doc);
        source_child.dom_mutated = true;
    });
    let subtree = rt.doc.including_shadow(node);
    if let Some(mirror) = rt.frames.mirrors.get_mut(&sub) {
        for local_id in subtree {
            if let Some(remote_id) = mirror.remote.remove(&local_id) {
                mirror.local.remove(&remote_id);
            }
        }
    }
}

/// Propagates a CharacterData replacement on a mirrored node into the owning
/// child-`Tab` runtime so its live ranges and observers stay in sync.
pub(crate) fn replace_data_in_mirror(
    rt: &mut JsRuntime,
    node_local: NodeId,
    offset: usize,
    count: usize,
    data: &str,
) {
    if rt.frames.mirrors.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[node_local.0].owner_doc;
    if !rt
        .frames
        .mirrors
        .get(&sub)
        .is_some_and(|m| m.remote.contains_key(&node_local))
    {
        return;
    }
    let data = data.to_owned();
    let _ = invoke(rt, node_local, |dest_child, remote| {
        let _ = crate::character_data::replace_data_raw(
            dest_child,
            remote,
            offset,
            count,
            &data,
            false,
        );
    });
}

/// Propagates a `Text` node merge (`Node.normalize()` or contenteditable
/// coalescing) into the owning child-`Tab` runtime in one turn: appends `data`
/// to the remote previous `Text`, moves the child runtime's live range
/// endpoints onto that node (`merged` -> `previous` with `+previous_len`, and
/// `(parent, merged_index)` -> `(previous, previous_len)`), then runs
/// `notify_dom_pre_remove` and detaches the merged node. Doing all three in a
/// single `invoke` keeps the child's ranges in step with the embedding runtime
/// instead of letting the removal hook collapse them onto the parent boundary.
/// Returns `true` when a mirrored child runtime was entered and updated.
pub(crate) fn merge_text_in_mirror(
    rt: &mut JsRuntime,
    previous_local: NodeId,
    merged_local: NodeId,
    data: &str,
) -> bool {
    if rt.frames.mirrors.is_empty() {
        return false;
    }
    let sub = rt.doc.nodes[previous_local.0].owner_doc;
    // Only a guard: `invoke` below resolves the same remote node for
    // `previous_local` and passes it to the closure.
    let Some(_) = rt
        .frames
        .mirrors
        .get(&sub)
        .and_then(|m| m.remote.get(&previous_local).copied())
    else {
        return false;
    };
    let remote_merged = rt
        .frames
        .mirrors
        .get(&sub)
        .and_then(|m| m.remote.get(&merged_local).copied());
    let data = data.to_owned();
    let updated = invoke(rt, previous_local, |dest_child, remote| {
        let remote_previous = remote;
        let previous_len = match dest_child.doc.nodes.get(remote_previous.0).map(|n| &n.kind) {
            Some(NodeKind::Text(t)) => crate::value::JsString::utf16_len_str(t),
            _ => return false,
        };
        let _ = crate::character_data::replace_data_raw(
            dest_child,
            remote_previous,
            previous_len,
            0,
            &data,
            false,
        );
        let Some(remote_merged) = remote_merged else {
            return true;
        };
        if dest_child.doc.get(remote_merged).is_none() {
            return true;
        }
        let remote_parent = dest_child.doc.nodes[remote_merged.0].parent;
        let merged_index = remote_parent.and_then(|parent| {
            dest_child
                .doc
                .children(parent)
                .iter()
                .position(|&child| child == remote_merged)
        });
        let mut changed = Vec::new();
        for (range_idx, r) in dest_child.ranges.iter_mut().enumerate() {
            if r.released {
                continue;
            }
            let mut moved = false;
            if r.start_container == remote_merged {
                r.start_container = remote_previous;
                r.start_offset += previous_len;
                moved = true;
            }
            if r.end_container == remote_merged {
                r.end_container = remote_previous;
                r.end_offset += previous_len;
                moved = true;
            }
            if let (Some(parent), Some(index)) = (remote_parent, merged_index) {
                if r.start_container == parent && r.start_offset == index {
                    r.start_container = remote_previous;
                    r.start_offset = previous_len;
                    moved = true;
                }
                if r.end_container == parent && r.end_offset == index {
                    r.end_container = remote_previous;
                    r.end_offset = previous_len;
                    moved = true;
                }
            }
            if moved {
                changed.push(range_idx);
            }
        }
        for range_idx in changed {
            crate::selection::notify_range_changed(dest_child, range_idx);
        }
        if remote_parent.is_some() {
            crate::dom_traversal_range::notify_dom_pre_remove(dest_child, remote_merged);
            dest_child.doc.detach(remote_merged);
            dest_child.dom_mutated = true;
        }
        true
    });
    updated == Some(true)
}

/// Propagates a `Text` node split (`Text.splitText` or `Range.prototype.insertNode`
/// inside a mirrored `Text` node) into `dest_child.doc` and binds
/// `(remote_right, right_local)` before inserting at the split.
pub(crate) fn split_text_in_mirror(
    rt: &mut JsRuntime,
    text_local: NodeId,
    left_part: &str,
    right_local: NodeId,
    right_part: &str,
) {
    if rt.frames.mirrors.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[text_local.0].owner_doc;
    if !rt
        .frames
        .mirrors
        .get(&sub)
        .is_some_and(|m| m.remote.contains_key(&text_local))
    {
        return;
    }
    let left = left_part.to_owned();
    let right = right_part.to_owned();
    let remote_right = invoke(rt, text_local, |dest_child, remote_text| {
        let old_len = match &dest_child.doc.nodes[remote_text.0].kind {
            NodeKind::Text(t) => crate::value::JsString::utf16_len_str(t),
            _ => 0,
        };
        let split_offset = crate::value::JsString::utf16_len_str(&left).min(old_len);
        let count = old_len - split_offset;
        let owner = dest_child.doc.nodes[remote_text.0].owner_doc;
        // DOM Standard "split a Text node": create the new Text node, insert
        // it after the original, adjust live ranges, then replace data.
        let rr = dest_child.doc.create_text(&right);
        dest_child.doc.nodes[rr.0].owner_doc = owner;
        if let Some(remote_parent) = dest_child.doc.nodes[remote_text.0].parent {
            let remote_after = dest_child.doc.nodes[remote_text.0].next_sibling;
            let kids = dest_child.doc.children(remote_parent);
            let node_index = kids
                .iter()
                .position(|&child| child == remote_text)
                .unwrap_or(0);
            let index = node_index + 1;
            dest_child.doc.mutations.begin_children(remote_parent);
            dest_child
                .doc
                .insert_before(remote_parent, rr, remote_after);
            crate::dom_traversal_range::notify_dom_post_insert(
                dest_child,
                remote_parent,
                index,
            );
            dest_child.doc.end_children(remote_parent);
            let mut changed = Vec::new();
            for (range_idx, r) in dest_child.ranges.iter_mut().enumerate() {
                if r.released {
                    continue;
                }
                let mut moved = false;
                if r.start_container == remote_text && r.start_offset > split_offset {
                    r.start_container = rr;
                    r.start_offset -= split_offset;
                    moved = true;
                }
                if r.end_container == remote_text && r.end_offset > split_offset {
                    r.end_container = rr;
                    r.end_offset -= split_offset;
                    moved = true;
                }
                if r.start_container == remote_parent && r.start_offset == index {
                    r.start_offset += 1;
                    moved = true;
                }
                if r.end_container == remote_parent && r.end_offset == index {
                    r.end_offset += 1;
                    moved = true;
                }
                if moved {
                    changed.push(range_idx);
                }
            }
            for range_idx in changed {
                crate::selection::notify_range_changed(dest_child, range_idx);
            }
        }
        let _ = crate::character_data::replace_data_raw(
            dest_child,
            remote_text,
            split_offset,
            count,
            "",
            false,
        );
        dest_child.doc.mark_dirty();
        dest_child.dom_mutated = true;
        rr
    });
    if let Some(rr) = remote_right
        && let Some(mirror) = rt.frames.mirrors.get_mut(&sub)
    {
        mirror.remember(rr, right_local);
    }
}

/// Propagates DOM node insertion into a mirrored child-`Tab` document `sub` back into
/// `dest_child.doc`, preserving `Mirror.{local, remote}` identity mappings and preparing
/// any unstarted dynamically created `<script>` elements in `dest_child`.
pub(crate) fn insert_into_mirror(
    rt: &mut JsRuntime,
    parent_local: NodeId,
    node_local: NodeId,
    before_local: Option<NodeId>,
) {
    insert_batch_into_mirror(rt, parent_local, &[node_local], before_local);
}

enum MirrorBatchItem {
    Existing(NodeId),
    Imported {
        snap_root: NodeId,
        snap_to_local: HashMap<NodeId, NodeId>,
        unstarted_snap: HashSet<NodeId>,
        force_async_snap: HashSet<NodeId>,
    },
}

/// Propagates a multi-node insertion batch (e.g. `append(script, marker)` or `DocumentFragment`
/// children) into a mirrored child-`Tab` document `sub`, inserting the entire batch into
/// `dest_child.doc` BEFORE running `process_connected_nodes` on each inserted node.
pub(crate) fn insert_batch_into_mirror(
    rt: &mut JsRuntime,
    parent_local: NodeId,
    nodes_local: &[NodeId],
    before_local: Option<NodeId>,
) {
    if nodes_local.is_empty() {
        return;
    }
    let sub = rt.doc.nodes[parent_local.0].owner_doc;
    let Some(remote_before) = rt.frames.mirrors.get(&sub).and_then(|m| {
        if !m.remote.contains_key(&parent_local) {
            return None;
        }
        Some(before_local.and_then(|b| m.remote.get(&b).copied()))
    }) else {
        return;
    };

    let mut snap = Document::new();
    let mut batch = Vec::with_capacity(nodes_local.len());
    for &node_local in nodes_local {
        let existing_remote = rt
            .frames
            .mirrors
            .get(&sub)
            .and_then(|m| m.remote.get(&node_local).copied());
        if let Some(rem_node) = existing_remote {
            batch.push(MirrorBatchItem::Existing(rem_node));
        } else {
            let mut snap_to_local = HashMap::new();
            let snap_root = snap.import_mirror_subtree(&rt.doc, node_local, &mut snap_to_local);
            let mut unstarted_snap = HashSet::new();
            let mut force_async_snap = HashSet::new();
            for (&s_id, &l_id) in &snap_to_local {
                if rt.created_scripts.remove(&l_id) {
                    unstarted_snap.insert(s_id);
                }
                if rt.force_async_scripts.contains(&l_id) {
                    force_async_snap.insert(s_id);
                }
            }
            batch.push(MirrorBatchItem::Imported {
                snap_root,
                snap_to_local,
                unstarted_snap,
                force_async_snap,
            });
        }
    }

    // Phase 1: Insert the entire batch into `dest_child.doc` without running script
    // connection steps yet, so identity mappings can be registered on `mirror` first.
    let inserted = invoke(rt, parent_local, |dest_child, remote_parent| {
        let child_doc_root = dest_child.doc.root();
        let mut pairs = Vec::new();
        let mut connected_roots = Vec::with_capacity(batch.len());
        for item in batch {
            match item {
                MirrorBatchItem::Existing(rem_node) => {
                    dest_child
                        .doc
                        .insert_before(remote_parent, rem_node, remote_before);
                    connected_roots.push(rem_node);
                }
                MirrorBatchItem::Imported {
                    snap_root,
                    snap_to_local,
                    unstarted_snap,
                    force_async_snap,
                } => {
                    let mut child_to_snap = HashMap::new();
                    let imported_root =
                        dest_child
                            .doc
                            .import_mirror_subtree(&snap, snap_root, &mut child_to_snap);
                    dest_child
                        .doc
                        .set_subtree_owner_doc(imported_root, child_doc_root);
                    for (&child_id, &s_id) in &child_to_snap {
                        if let Some(&local_id) = snap_to_local.get(&s_id) {
                            pairs.push((child_id, local_id));
                        }
                        if unstarted_snap.contains(&s_id) {
                            dest_child.created_scripts.insert(child_id);
                            if force_async_snap.contains(&s_id) {
                                dest_child.force_async_scripts.insert(child_id);
                            }
                        }
                    }
                    dest_child
                        .doc
                        .insert_before(remote_parent, imported_root, remote_before);
                    connected_roots.push(imported_root);
                }
            }
        }
        dest_child.dom_mutated = true;
        (pairs, connected_roots)
    });

    let Some((pairs, connected_roots)) = inserted else {
        return;
    };

    // Register identity mappings BEFORE executing connection steps so synchronous
    // callbacks from an inserted script (e.g. `capture(document.currentScript)`)
    // resolve newly inserted nodes in `mirror.local`.
    if let Some(mirror) = rt.frames.mirrors.get_mut(&sub) {
        for (child_id, local_id) in pairs {
            mirror.remember(child_id, local_id);
        }
    }

    // Phase 2: Run connection steps on all inserted roots (both existing and imported).
    let _ = invoke(rt, parent_local, |dest_child, _| {
        for root_id in connected_roots {
            crate::web_apis::process_connected_nodes(dest_child, root_id);
        }
    });

    if let Some(mirror) = rt.frames.mirrors.get_mut(&sub) {
        mirror.generation = None;
        if let Some(cell) = mirror.child.upgrade()
            && let Ok(c) = cell.try_borrow()
        {
            mirror.sync(&mut rt.doc, &c.doc, sub);
        }
    }
}

pub(super) fn window_slot_flags(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
) -> Option<Option<(bool, bool, bool)>> {
    let sub = *rt.iframe_docs.get(&frame)?;
    invoke(rt, sub, |child, _| {
        child
            .own_slot(child.global_obj, key)
            .map(|s| (s.writable, s.enumerable, s.configurable))
    })
}

pub(super) fn location_get(rt: &mut JsRuntime, frame: NodeId, key: &str) -> Option<JsVal> {
    if !crate::url_api::supported(key) {
        return None;
    }
    let sub = *rt.iframe_docs.get(&frame)?;
    if let Some(url) = invoke(rt, sub, |child, _| child.base_url.clone()) {
        if let Some(link) = rt.frames.mirrors.get_mut(&sub) {
            link.url = url.clone();
        }
        return Some(crate::url_api::field(&url, key));
    }
    let mirror = rt.frames.mirrors.get(&sub)?;
    Some(crate::url_api::field(&mirror.url, key))
}

fn resolve_frame_nav_url(
    rt: &mut JsRuntime,
    raw: &str,
    restricted: bool,
) -> Result<Option<Url>, JsVal> {
    let trimmed = raw.trim();
    if trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"javascript:"))
    {
        return if restricted {
            Err(throw_dom_exception(rt, 18, "SecurityError"))
        } else {
            Ok(None)
        };
    }
    let resolved = Url::parse_web(trimmed, Some(&rt.document_base_url))
        .map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?;
    if resolved.scheme == "javascript" {
        return if restricted {
            Err(throw_dom_exception(rt, 18, "SecurityError"))
        } else {
            Ok(None)
        };
    }
    Ok(Some(resolved))
}

fn queue_frame_nav_override(
    rt: &mut JsRuntime,
    frame: NodeId,
    resolved: Url,
    restricted: bool,
) {
    rt.frames.nav_seq = rt.frames.nav_seq.wrapping_add(1).max(1);
    let seq = rt.frames.nav_seq;
    let next_restricted = rt.frames.opaque
        || !crate::realms::sandbox_allows(&rt.doc, frame, "allow-same-origin")
        || !matches!(resolved.scheme.as_str(), "http" | "https")
        || !rt.base_url.same_origin(&resolved);
    rt.frames.pending_child_ops.retain(|(id, _)| *id != frame);
    rt.frames
        .nav_overrides
        .insert(frame, (seq, FrameNav::Url(resolved, None)));
    // Never lift `restricted` early before the new document commits.
    if restricted || next_restricted {
        rt.frames.restricted.insert(frame);
    }
    rt.doc.mark_dirty();
    rt.dom_mutated = true;
}

pub(super) fn location_set(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
    value: &JsVal,
) -> Result<bool, JsVal> {
    if !crate::url_api::supported(key) || key == "origin" {
        return Ok(false);
    }
    let raw = rt.checked_text(value)?.to_string();
    if key == "href" {
        location_navigate(rt, frame, raw, false, false)?;
        return Ok(true);
    }
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some((result, url)) = invoke(rt, sub, |child, _| {
            let res = crate::url_api::location_target(child, key, &JsVal::str(raw.clone()))
                .map_err(|e| child.format_console_val(&e, 0));
            (res, child.base_url.clone())
        })
    {
        if let Some(link) = rt.frames.mirrors.get_mut(&sub) {
            link.url = url;
        }
        result.map_err(|e| rt.throw_str(e))?;
        return Ok(true);
    }
    // Fallback for scriptless same-origin iframes (e.g. `sandbox="allow-same-origin"`
    // without `allow-scripts`) or calls outside `with_children`.
    if let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(mirror) = rt.frames.mirrors.get_mut(&sub)
    {
        let mut u = mirror.url.clone();
        u.set_component(key, &raw);
        if key == "hash" {
            if u.fragment != mirror.url.fragment {
                mirror.url = u.clone();
                rt.frames.pending_child_ops.push_back((
                    frame,
                    super::ChildLocationOp::Fragment {
                        url: u,
                        replace: false,
                    },
                ));
            }
        } else if u != mirror.url {
            queue_frame_nav_override(rt, frame, u, false);
        }
    }
    Ok(true)
}

pub(super) fn location_navigate(
    rt: &mut JsRuntime,
    frame: NodeId,
    raw: String,
    replace: bool,
    restricted: bool,
) -> Result<(), JsVal> {
    // Per HTML §7.4.2.3, resolve relative URLs against the initiating
    // document's base URL before switching to the target browsing context.
    let Some(resolved) = resolve_frame_nav_url(rt, &raw, restricted)? else {
        return Ok(());
    };
    if !restricted
        && let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some((result, url)) = invoke(rt, sub, |child, _| {
            let res = crate::realms::navigate_location(child, 0, resolved.to_string(), replace)
                .map_err(|e| child.format_console_val(&e, 0));
            (res, child.base_url.clone())
        })
    {
        if let Some(link) = rt.frames.mirrors.get_mut(&sub) {
            link.url = url;
        }
        result.map_err(|e| rt.throw_str(e))?;
        return Ok(());
    }
    if !restricted
        && let Some(&sub) = rt.iframe_docs.get(&frame)
        && let Some(mirror) = rt.frames.mirrors.get_mut(&sub)
        && crate::realms::is_same_document_fragment(&mirror.url, &resolved)
    {
        mirror.url = resolved.clone();
        rt.frames.pending_child_ops.push_back((
            frame,
            super::ChildLocationOp::Fragment {
                url: resolved,
                replace,
            },
        ));
        return Ok(());
    }
    queue_frame_nav_override(rt, frame, resolved, restricted);
    Ok(())
}

pub(super) fn location_reload(rt: &mut JsRuntime, frame: NodeId) -> Result<(), JsVal> {
    let Some(&sub) = rt.iframe_docs.get(&frame) else {
        return Ok(());
    };
    if invoke(rt, sub, |child, _| {
        child.pending_reload = true;
    })
    .is_none()
    {
        rt.frames
            .pending_child_ops
            .push_back((frame, super::ChildLocationOp::Reload));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::{CompatMode, DocWrapperKind, parse_html};
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn mirrored_document_keeps_source_compat_mode_instead_of_parent_context() {
        // A host-managed same-origin iframe document with its own doctype must
        // keep its own resolved mode in the parent-side mirror, even when the
        // parent document is in a different mode.
        let mut inner = parse_html("<!doctype html><html><body><p>x</p></body></html>");
        inner.set_doc_meta(
            inner.root(),
            "text/html",
            "https://example.test/child.html",
            true,
            DocWrapperKind::HtmlDocument,
        );
        let url = Url::parse("https://example.test/child.html").unwrap();
        let mut outer = parse_html("<html><body></body></html>");
        let frame = outer.create_element("iframe", ferrum_html::Namespace::Html, Vec::new());
        let outer_body = outer.body().unwrap();
        outer.append_child(outer_body, frame);
        let sub = outer.alloc_node(ferrum_html::NodeKind::Document);
        let mut mirror = Mirror {
            frame,
            child: Parent::new(),
            realm: None,
            url: url.clone(),
            local: HashMap::new(),
            remote: HashMap::new(),
            generation: None,
            focused: None,
            methods: HashMap::new(),
        };
        mirror.remember(inner.root(), sub);
        mirror.sync(&mut outer, &inner, sub);
        assert_eq!(
            outer.compat_mode(sub, "text/html"),
            CompatMode::Standards,
            "mirrored child keeps its own standards doctype mode while parent is quirks"
        );

        // A quirks child document (no doctype) mirrored into a standards
        // parent must stay quirks, not inherit the parent's standards mode.
        let mut quirks_inner = parse_html("<html><body><p>x</p></body></html>");
        quirks_inner.set_doc_meta(
            quirks_inner.root(),
            "text/html",
            "https://example.test/quirks.html",
            true,
            DocWrapperKind::HtmlDocument,
        );
        let mut standards_outer = parse_html("<!doctype html><html><body></body></html>");
        let frame2 = standards_outer.create_element("iframe", ferrum_html::Namespace::Html, Vec::new());
        let outer_body2 = standards_outer.body().unwrap();
        standards_outer.append_child(outer_body2, frame2);
        let sub2 = standards_outer.alloc_node(ferrum_html::NodeKind::Document);
        let mut mirror2 = Mirror {
            frame: frame2,
            child: Parent::new(),
            realm: None,
            url: Url::parse("https://example.test/quirks.html").unwrap(),
            local: HashMap::new(),
            remote: HashMap::new(),
            generation: None,
            focused: None,
            methods: HashMap::new(),
        };
        mirror2.remember(quirks_inner.root(), sub2);
        mirror2.sync(&mut standards_outer, &quirks_inner, sub2);
        assert_eq!(
            standards_outer.compat_mode(sub2, "text/html"),
            CompatMode::Quirks,
            "mirrored child keeps its own quirks mode while parent is standards"
        );
        // A mirrored srcdoc source is fixed to no-quirks even without a DOCTYPE
        // and even under a quirks parent; its fixed flag is copied with it.
        let mut srcdoc_inner = parse_html("<p>no doctype</p>");
        srcdoc_inner.set_doc_meta(
            srcdoc_inner.root(),
            "text/html",
            "about:srcdoc",
            true,
            DocWrapperKind::HtmlDocument,
        );
        srcdoc_inner.set_fixed_no_quirks(srcdoc_inner.root(), true);
        let mut srcdoc_mirror = Mirror {
            frame,
            child: Parent::new(),
            realm: None,
            url,
            local: HashMap::new(),
            remote: HashMap::new(),
            generation: None,
            focused: None,
            methods: HashMap::new(),
        };
        // Parent document is standards here, srcdoc stays standards, and after
        // clearing the mirror's source-doctype override the fixed flag remains.
        srcdoc_mirror.remember(inner.root(), sub);
        srcdoc_mirror.sync(&mut outer, &srcdoc_inner, sub);
        outer.set_compat_override(sub, None);
        assert_eq!(
            outer.compat_mode(sub, "text/html"),
            CompatMode::Standards,
            "mirrored about:srcdoc keeps fixed no-quirks after its override is cleared"
        );
        // Parent document mode itself is unchanged by mirror metadata.
        assert_eq!(
            standards_outer.compat_mode(standards_outer.root(), "text/html"),
            CompatMode::Standards
        );
    }

    #[test]
    fn install_copies_source_compat_mode_into_parent_mirror() {
        let mut rt = JsRuntime::new(
            parse_html("<html><body></body></html>"),
            Url::parse("https://example.test/parent.html").unwrap(),
            HttpClient::new(),
        );
        let frame = rt.doc.create_element("iframe", ferrum_html::Namespace::Html, Vec::new());
        let body = rt.doc.body().unwrap();
        rt.doc.append_child(body, frame);
        let mut child = parse_html("<!doctype html><html><body><p>child</p></body></html>");
        child.set_doc_meta(
            child.root(),
            "text/html",
            "https://example.test/child.html",
            true,
            DocWrapperKind::HtmlDocument,
        );
        let url = Url::parse("https://example.test/child.html").unwrap();
        crate::frames::set_document_with_base(
            &mut rt,
            frame,
            Some((&child, &url, &url)),
        );
        let sub = *rt.iframe_docs.get(&frame).expect("mirror sub document");
        assert_eq!(
            rt.doc.compat_mode(sub, "text/html"),
            CompatMode::Standards,
            "contentDocument.compatMode in the parent reflects the child's own doctype"
        );
        // `null` document passed to set_document clears the mirror cleanly.
        crate::frames::set_document_with_base(&mut rt, frame, None);
        assert!(rt.iframe_docs.get(&frame).is_none());
    }

    #[test]
    fn live_mirror_forwards_indeterminate_and_default_checked() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let url = Url::parse("https://example.test/app/").unwrap();
        let mut parent = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        let frame = parent.doc.get_element_by_id("f").unwrap();
        let child = JsRuntime::new(
            parse_html(
                "<!doctype html><html><body>\
                 <input id='cb' type='checkbox'>\
                 <input id='ra' type='radio' name='r' checked>\
                 <input id='rb' type='radio' name='r'></body></html>",
            ),
            url.clone(),
            HttpClient::new(),
        );
        let cell = Rc::new(RefCell::new(child));
        {
            let child_ref = cell.borrow();
            crate::frames::set_document_with_base(
                &mut parent,
                frame,
                Some((&child_ref.doc, &url, &url)),
            );
        }
        let handle = Rc::downgrade(&cell);
        assert!(crate::frames::link_child(&mut parent, frame, &handle));

        let out = parent
            .eval_script(
                r#"(function(){
                    var cd = document.getElementById('f').contentDocument;
                    var cb = cd.getElementById('cb');
                    var ra = cd.getElementById('ra');
                    var rb = cd.getElementById('rb');
                    var out = [];
                    out.push([cb.indeterminate, rb.defaultChecked, rb.checked, ra.checked].join(':'));
                    cb.indeterminate = true;
                    rb.defaultChecked = true;
                    out.push([cb.indeterminate, rb.defaultChecked, rb.checked, ra.checked].join(':'));
                    return out.join('|');
                })()"#,
            )
            .unwrap();
        assert_eq!(
            parent.val_to_string(&out),
            "false:false:false:true|true:true:true:false"
        );

        let child_state = {
            let mut child = cell.borrow_mut();
            let out = child
                .eval_script(
                    "[document.getElementById('cb').indeterminate, \
                      document.getElementById('rb').defaultChecked, \
                      document.getElementById('rb').checked, \
                      document.getElementById('ra').checked].join(':')",
                )
                .unwrap();
            child.val_to_string(&out)
        };
        assert_eq!(
            child_state, "true:true:true:false",
            "parent writes must change the actual child controls"
        );

        // Mirror synchronization must copy property-only `indeterminate` and
        // `defaultChecked` changes into the parent-side mirrored element.
        {
            let child = cell.borrow();
            crate::frames::refresh_child(&mut parent, frame, &child);
        }
        {
            let sub = *parent.iframe_docs.get(&frame).expect("mirror document");
            let nodes = parent.doc.descendants(sub);
            let find = |id: &str| {
                nodes
                    .iter()
                    .copied()
                    .find(|&n| {
                        parent
                            .doc
                            .as_element(n)
                            .is_some_and(|e| e.id.as_deref() == Some(id))
                    })
                    .unwrap_or_else(|| panic!("missing mirrored {id}"))
            };
            let cb = find("cb");
            let rb = find("rb");
            let ra = find("ra");
            assert!(parent.doc.as_element(cb).unwrap().indeterminate);
            let rb_el = parent.doc.as_element(rb).unwrap();
            assert!(rb_el.default_checked && rb_el.checked);
            assert!(!parent.doc.as_element(ra).unwrap().checked);
        }

        // Child-side changes flow back through parent property reads.
        {
            let mut child = cell.borrow_mut();
            child
                .eval_script(
                    "document.getElementById('cb').indeterminate = false; \
                     document.getElementById('rb').defaultChecked = false;",
                )
                .unwrap();
        }
        let out = parent
            .eval_script(
                r#"(() => {
                    var cd = document.getElementById('f').contentDocument;
                    return [cd.getElementById('cb').indeterminate,
                            cd.getElementById('rb').defaultChecked].join(':');
                })()"#,
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&out), "false:false");
    }

    #[test]
    fn collapsed_selection_direction_syncs_and_forwards_across_iframe_mirror() {
        let url = Url::parse("https://example.com/").unwrap();
        let mut parent = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        let frame = parent.doc.get_element_by_id("f").unwrap();
        let child = JsRuntime::new(
            parse_html(
                "<!doctype html><html><body>\
                 <input id='inp' value='hello'>\
                 <textarea id='ta'>hello</textarea></body></html>",
            ),
            url.clone(),
            HttpClient::new(),
        );
        let cell = Rc::new(RefCell::new(child));
        {
            let child_ref = cell.borrow();
            crate::frames::set_document_with_base(
                &mut parent,
                frame,
                Some((&child_ref.doc, &url, &url)),
            );
        }
        let handle = Rc::downgrade(&cell);
        assert!(crate::frames::link_child(&mut parent, frame, &handle));

        let find_mirrored = |rt: &JsRuntime, id: &str| {
            let sub = *rt.iframe_docs.get(&frame).expect("mirror document");
            rt.doc
                .descendants(sub)
                .into_iter()
                .find(|&n| {
                    rt.doc
                        .as_element(n)
                        .is_some_and(|e| e.id.as_deref() == Some(id))
                })
                .unwrap_or_else(|| panic!("missing mirrored {id}"))
        };

        // Child sets collapsed forward selection -> refresh mirror.
        {
            let mut child = cell.borrow_mut();
            child
                .eval_script(
                    "document.getElementById('inp').setSelectionRange(1, 1, 'forward'); \
                     document.getElementById('ta').setSelectionRange(1, 1, 'forward');",
                )
                .unwrap();
            crate::frames::refresh_child(&mut parent, frame, &child);
        }
        let inp_m = find_mirrored(&parent, "inp");
        let ta_m = find_mirrored(&parent, "ta");
        assert!(!parent.doc.as_element(inp_m).unwrap().selection_backward);
        assert!(!parent.doc.as_element(ta_m).unwrap().selection_backward);
        let out = parent
            .eval_script(
                "var cd = document.getElementById('f').contentDocument; \
                 [cd.getElementById('inp').selectionDirection, \
                  cd.getElementById('ta').selectionDirection].join(':')",
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&out), "forward:forward");

        // Child flips ONLY the collapsed direction -> parent reads immediately
        // AND mirror sync copies `selection_backward`.
        {
            let mut child = cell.borrow_mut();
            child
                .eval_script(
                    "document.getElementById('inp').setSelectionRange(1, 1, 'backward'); \
                     document.getElementById('ta').setSelectionRange(1, 1, 'backward');",
                )
                .unwrap();
        }
        let out = parent
            .eval_script(
                "var cd = document.getElementById('f').contentDocument; \
                 [cd.getElementById('inp').selectionDirection, \
                  cd.getElementById('ta').selectionDirection].join(':')",
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&out), "backward:backward");
        {
            let child = cell.borrow();
            crate::frames::refresh_child(&mut parent, frame, &child);
        }
        assert!(parent.doc.as_element(find_mirrored(&parent, "inp")).unwrap().selection_backward);
        assert!(parent.doc.as_element(find_mirrored(&parent, "ta")).unwrap().selection_backward);

        // Parent writes `selectionDirection` and calls `setSelectionRange`.
        parent
            .eval_script(
                "var cd = document.getElementById('f').contentDocument; \
                 cd.getElementById('inp').selectionDirection = 'forward';",
            )
            .unwrap();
        {
            let mut child = cell.borrow_mut();
            let dir = child
                .eval_script("document.getElementById('inp').selectionDirection")
                .unwrap();
            assert_eq!(child.val_to_string(&dir), "forward");
            crate::frames::refresh_child(&mut parent, frame, &child);
        }
        assert!(!parent.doc.as_element(find_mirrored(&parent, "inp")).unwrap().selection_backward);

        parent
            .eval_script(
                "var cd = document.getElementById('f').contentDocument; \
                 cd.getElementById('inp').setSelectionRange(1, 1, 'backward');",
            )
            .unwrap();
        {
            let mut child = cell.borrow_mut();
            let dir = child
                .eval_script("document.getElementById('inp').selectionDirection")
                .unwrap();
            assert_eq!(child.val_to_string(&dir), "backward");
            crate::frames::refresh_child(&mut parent, frame, &child);
        }
        assert!(parent.doc.as_element(find_mirrored(&parent, "inp")).unwrap().selection_backward);
    }

    #[test]
    fn custom_validity_syncs_selectors_and_validity_across_iframe_mirror() {
        let url = Url::parse("https://example.com/").unwrap();
        let mut parent = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        let frame = parent.doc.get_element_by_id("f").unwrap();
        let child = JsRuntime::new(
            parse_html("<!doctype html><html><body><form id='cf'><input id='ci'></form></body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        let cell = Rc::new(RefCell::new(child));
        {
            let child_ref = cell.borrow();
            crate::frames::set_document_with_base(
                &mut parent,
                frame,
                Some((&child_ref.doc, &url, &url)),
            );
        }
        let handle = Rc::downgrade(&cell);
        assert!(crate::frames::link_child(&mut parent, frame, &handle));

        // Cache ValidityState wrapper on parent side before child mutates validity.
        parent
            .eval_script(
                "var cd = document.getElementById('f').contentDocument; \
                 window.__v = cd.getElementById('ci').validity;",
            )
            .unwrap();

        // Child sets custom validity -> parent observes selectors, message, and cached ValidityState.
        {
            let mut child = cell.borrow_mut();
            child
                .eval_script("document.getElementById('ci').setCustomValidity('bad');")
                .unwrap();
        }
        let out = parent
            .eval_script(
                "(() => { \
                    var ci = cd.getElementById('ci'); \
                    var cf = cd.getElementById('cf'); \
                    return [ \
                        ci.matches(':invalid'), \
                        cf.matches(':invalid'), \
                        cd.querySelector(':invalid') === cf, \
                        cd.querySelector('input:invalid') === ci, \
                        ci.validationMessage, \
                        window.__v.customError, \
                        window.__v.valid \
                    ].join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(
            parent.val_to_string(&out),
            "true|true|true|true|bad|true|false"
        );

        // Child clears custom validity -> parent stops matching :invalid.
        {
            let mut child = cell.borrow_mut();
            child
                .eval_script("document.getElementById('ci').setCustomValidity('');")
                .unwrap();
        }
        let out = parent
            .eval_script(
                "(() => { \
                    var ci = cd.getElementById('ci'); \
                    var cf = cd.getElementById('cf'); \
                    return [ \
                        ci.matches(':invalid'), \
                        cf.matches(':invalid'), \
                        cd.querySelector(':invalid') === null, \
                        ci.validationMessage, \
                        window.__v.customError, \
                        window.__v.valid \
                    ].join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(
            parent.val_to_string(&out),
            "false|false|true||false|true"
        );

        // Parent calls setCustomValidity -> child and parent both observe it.
        parent
            .eval_script("cd.getElementById('ci').setCustomValidity('from-parent');")
            .unwrap();
        let child_out = {
            let mut child = cell.borrow_mut();
            let v = child
                .eval_script(
                    "[document.getElementById('ci').validationMessage, \
                      document.getElementById('ci').checkValidity()].join('|')",
                )
                .unwrap();
            child.val_to_string(&v)
        };
        assert_eq!(child_out, "from-parent|false");
        let parent_out = parent
            .eval_script(
                "(() => { \
                    var ci = cd.getElementById('ci'); \
                    var cf = cd.getElementById('cf'); \
                    return [ci.matches(':invalid'), cf.matches(':invalid'), ci.checkValidity()].join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&parent_out), "true|true|false");
    }

    #[test]
    fn typed_input_value_as_number_step_and_bad_input_sync_across_iframe_mirror() {
        let url = Url::parse("https://example.com/").unwrap();
        let mut parent = JsRuntime::new(
            parse_html("<!doctype html><html><body><iframe id='f'></iframe></body></html>"),
            url.clone(),
            HttpClient::new(),
        );
        let frame = parent.doc.get_element_by_id("f").unwrap();
        let child = JsRuntime::new(
            parse_html(
                "<!doctype html><html><body><form id='cf'>\
                 <input id='n' type='number' value='10' step='2'>\
                 <input id='d' type='date' value='2024-01-15'>\
                 </form></body></html>",
            ),
            url.clone(),
            HttpClient::new(),
        );
        let cell = Rc::new(RefCell::new(child));
        {
            let child_ref = cell.borrow();
            crate::frames::set_document_with_base(
                &mut parent,
                frame,
                Some((&child_ref.doc, &url, &url)),
            );
        }
        let handle = Rc::downgrade(&cell);
        assert!(crate::frames::link_child(&mut parent, frame, &handle));

        let out = parent
            .eval_script(
                "(() => { \
                    var cd = document.getElementById('f').contentDocument; \
                    var n = cd.getElementById('n'); \
                    var d = cd.getElementById('d'); \
                    var r = [n.valueAsNumber]; \
                    n.valueAsNumber = 14; \
                    r.push(n.value); \
                    n.stepUp(); \
                    r.push(n.value); \
                    n.stepDown(2); \
                    r.push(n.value); \
                    r.push(d.valueAsDate.toISOString()); \
                    d.valueAsDate = new Date('2024-03-01T00:00:00.000Z'); \
                    r.push(d.value); \
                    return r.join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(
            parent.val_to_string(&out),
            "10|14|16|12|2024-01-15T00:00:00.000Z|2024-03-01"
        );
        {
            let mut child = cell.borrow_mut();
            let v = child
                .eval_script(
                    "[document.getElementById('n').value, document.getElementById('d').value].join('|')",
                )
                .unwrap();
            assert_eq!(child.val_to_string(&v), "12|2024-03-01");
            let nid = child.doc.get_element_by_id("n").unwrap();
            child.doc.as_element_mut(nid).unwrap().bad_input = true;
            child.doc.mark_tree_mutated(nid);
        }
        let bad_out = parent
            .eval_script(
                "(() => { \
                    var cd = document.getElementById('f').contentDocument; \
                    var n = cd.getElementById('n'); \
                    var cf = cd.getElementById('cf'); \
                    return [n.matches(':invalid'), cf.matches(':invalid'), n.validity.badInput, n.value].join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&bad_out), "true|true|true|");
        {
            let mut child = cell.borrow_mut();
            let nid = child.doc.get_element_by_id("n").unwrap();
            child.doc.as_element_mut(nid).unwrap().bad_input = false;
            child.doc.mark_tree_mutated(nid);
        }
        let ok_out = parent
            .eval_script(
                "(() => { \
                    var cd = document.getElementById('f').contentDocument; \
                    var n = cd.getElementById('n'); \
                    var cf = cd.getElementById('cf'); \
                    return [n.matches(':invalid'), cf.matches(':invalid'), n.validity.badInput].join('|'); \
                 })()",
            )
            .unwrap();
        assert_eq!(parent.val_to_string(&ok_out), "false|false|false");
    }
}
