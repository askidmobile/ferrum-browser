//! Short-lived links to same-origin child realms. A node in the embedding
//! document has its own wrapper and arena ID. No heap IDs cross the boundary.
use super::*;
use crate::web_apis::wrap_dom_node;

pub(super) struct Mirror {
    frame: NodeId,
    child: Parent,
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
    fn remember(&mut self, child: NodeId, local: NodeId) {
        self.local.insert(child, local);
        self.remote.insert(local, child);
    }

    // Reconcile in document order. Arena IDs are never recycled. Moving a
    // child reuses its original wrapper, including in a previous NodeList.
    // A replacement with an identical ID attribute is still a new node.
    fn sync(&mut self, outer: &mut Document, inner: &Document, sub: NodeId) {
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
                                || a.selected != b.selected
                                || a.selection != b.selection =>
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
                    existing
                } else {
                    let copy = outer.alloc_node(source.clone());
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

pub(super) fn install(rt: &mut JsRuntime, frame: NodeId, sub: NodeId, doc: &Document, url: &Url) {
    let mut mirror = Mirror {
        frame,
        child: Parent::new(),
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
        && let Some(link) = parent.frames.mirrors.get_mut(&sub)
    {
        link.url = child.base_url.clone();
        link.sync(&mut parent.doc, &child.doc, sub);
        link.focused = child.focused_node.and_then(|n| link.local.get(&n).copied());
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
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.active.frames.parent = std::mem::take(&mut self.previous);
        std::mem::swap(self.active, &mut *self.slot.borrow_mut());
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
    let mut child = slot.try_borrow_mut().ok()?;
    if !permitted(rt, frame, &child)
        || !child.scripting_enabled
        || rt.iframe_docs.get(&frame) != Some(&sub)
        || child.doc.get(foreign).is_none()
        || ferrum_platform::stack_is_low()
    {
        return None;
    }
    let parent_idle = rt.is_checkpoint_idle();
    let previous = std::mem::replace(&mut child.frames.parent, Rc::downgrade(&slot));
    std::mem::swap(rt, &mut *child);
    drop(child);
    let turn = Turn {
        active: rt,
        slot,
        previous,
    };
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
        let Ok(mut child) = slot.try_borrow_mut() else {
            continue;
        };
        if !child.scripting_enabled
            || !child.is_checkpoint_idle()
            || !permitted(rt, frame, &child)
            || !child.has_pending_microtasks()
        {
            continue;
        }
        let previous = std::mem::replace(&mut child.frames.parent, Rc::downgrade(&slot));
        std::mem::swap(rt, &mut *child);
        drop(child);
        let turn = Turn {
            active: rt,
            slot,
            previous,
        };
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
            | "checked"
            | "selected"
            | "selectedIndex"
            | "disabled"
            | "selectionStart"
            | "selectionEnd"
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
                | "checked"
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
    if outcome.is_ok()
        && matches!(name, "focus" | "blur")
        && let Some(link) = rt.frames.mirrors.get(&rt.doc.nodes[node.0].owner_doc)
    {
        if name == "focus" {
            rt.focused_node = Some(link.frame);
            rt.focus_changed = true;
        } else if rt.focused_node == Some(link.frame) {
            rt.focused_node = None;
            rt.focus_changed = true;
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
}

fn export(child: &mut JsRuntime, value: &JsVal) -> Option<Export> {
    if let JsVal::Object(o) = value {
        if let ObjectKind::DomNode(id) = child.heap[o.0].kind {
            return Some(Export::Node(id));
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
        Export::Function(_) => Err(throw_dom_exception(rt, 25, "DataCloneError")),
    }
}

/// Bind to the function read from this document. Do not run the property
/// getter again, or redirect a saved method after navigation.
fn call_child(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (JsVal::Number(doc), Some((JsVal::Number(key), args))) = (this, args.split_first()) else {
        return Err(rt.throw_str("TypeError: invalid child method"));
    };
    let sub = NodeId(doc as usize);
    let ticket = rt.frames.mirrors.get(&sub)
        .and_then(|m| m.methods.get(&(*key as u32)))
        .map(|(_, ticket)| Rc::clone(ticket))
        .ok_or_else(|| throw_dom_exception(rt, 18, "SecurityError"))?;
    let mut limit = 1_048_576;
    let mut params = Vec::with_capacity(args.len());
    for arg in args {
        params.push(
            copy_data(rt, arg, 0, &mut limit, &mut HashSet::new())
                .ok_or_else(|| throw_dom_exception(rt, 25, "DataCloneError"))?,
        );
    }
    let result = invoke(rt, sub, |child, _| {
        let global = JsVal::Object(child.global_obj);
        let Some(&(f, ref weak)) = child.frames.functions.targets.get(&*ticket) else {
            return Err("TypeError: child method is no longer available".to_owned());
        };
        if !weak.ptr_eq(&Rc::downgrade(&ticket)) || !callable(child, f) {
            return Err("TypeError: not a page function".to_owned());
        }
        let values: Vec<_> = params
            .into_iter()
            .map(|data| restore(child, data))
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

pub(super) fn window_set(
    rt: &mut JsRuntime,
    frame: NodeId,
    key: &str,
    value: &JsVal,
) -> Option<Result<JsVal, JsVal>> {
    let sub = *rt.iframe_docs.get(&frame)?;
    let data = copy_data(rt, value, 0, &mut 1_048_576, &mut HashSet::new())?;
    invoke(rt, sub, |child, _| {
        if let Some(slot) = child.own_slot(child.global_obj, key)
            && ((slot.accessor && slot.setter().is_none()) || (!slot.accessor && !slot.writable))
        {
            return Ok(JsVal::Bool(false));
        }
        let v = restore(child, data);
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
    let data = match value {
        Some(v) => Some(copy_data(rt, v, 0, &mut 1_048_576, &mut HashSet::new())?),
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
        if let Some(d) = data {
            let v = restore(child, d);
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
