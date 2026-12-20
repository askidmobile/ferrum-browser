//! DOM query syntax is reusable. Node IDs belong to one tree generation,
//! and results involving interaction or form state are always recomputed.
use super::*;
use ferrum_css::{InteractionState, selector::DomQuery};
use ferrum_html::Document;
use std::{collections::HashMap, rc::Rc};

const MAX_QUERIES: usize = 512;
const EVICT_BATCH: usize = 128;
const MAX_SELECTOR_BYTES: usize = 256;
const MAX_SNAPSHOT: usize = 2048;

#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<JsString, Entry>,
    clock: u64,
    ids: IdIndex,
}

#[derive(Default)]
struct IdIndex {
    generation: u64,
    reads: u8,
    by_name: Option<HashMap<String, NodeId>>,
}

impl IdIndex {
    fn lookup(&mut self, doc: &Document, name: &str) -> Option<NodeId> {
        if name.is_empty() {
            return None;
        }
        if self.generation != doc.id_generation {
            self.generation = doc.id_generation;
            self.reads = 0;
            self.by_name = None;
        }
        // Avoid building an index for one-off lookups and mutation loops.
        // Index the connected document in tree order, keeping the first
        // occurrence of a duplicate. Oversized documents use the normal walk.
        if self.reads < 4 && doc.nodes.len() >= 64 {
            self.reads += 1;
            if self.reads == 4 {
                self.by_name = Self::build(doc);
            }
        }
        match &self.by_name {
            Some(table) => table.get(name).copied(),
            None => doc.get_element_by_id(name),
        }
    }

    fn build(doc: &Document) -> Option<HashMap<String, NodeId>> {
        let mut table = HashMap::new();
        let mut remaining = 256 * 1024usize;
        for id in doc.descendant_ids(doc.root()) {
            let Some(key) = doc.as_element(id).and_then(|e| e.id.as_ref()) else {
                continue;
            };
            remaining = remaining.checked_sub(key.len())?;
            if table.len() >= 16_384 {
                return None;
            }
            table.entry(key.clone()).or_insert(id);
        }
        Some(table)
    }
}

struct Entry {
    query: DomQuery,
    snapshot: Option<Snapshot>,
    stamp: u64,
}

struct Snapshot {
    generation: u64,
    root: NodeId,
    first: Option<NodeId>,
    all: Option<Rc<Vec<NodeId>>>,
}

impl Entry {
    fn parse(text: &str, stamp: u64) -> Result<Self, String> {
        Ok(Self {
            query: DomQuery::parse(text)?,
            snapshot: None,
            stamp,
        })
    }

    fn current(&self, doc: &Document, root: NodeId) -> Option<&Snapshot> {
        self.snapshot
            .as_ref()
            .filter(|s| s.root == root && s.generation == doc.dirty_generation)
    }

    fn first(&mut self, doc: &Document, root: NodeId, state: &InteractionState) -> Option<NodeId> {
        if let Some(s) = self.current(doc, root) {
            return s.first;
        }
        let first = self.query.first(doc, root, state);
        if !self.query.depends_on_state() {
            self.snapshot = Some(Snapshot {
                generation: doc.dirty_generation,
                root,
                first,
                all: None,
            });
        }
        first
    }

    fn all(&mut self, doc: &Document, root: NodeId, state: &InteractionState) -> Rc<Vec<NodeId>> {
        if let Some(ids) = self.current(doc, root).and_then(|s| s.all.as_ref()) {
            return Rc::clone(ids);
        }
        let ids = Rc::new(self.query.all(doc, root, state));
        if !self.query.depends_on_state() && ids.capacity() <= MAX_SNAPSHOT {
            self.snapshot = Some(Snapshot {
                generation: doc.dirty_generation,
                root,
                first: ids.first().copied(),
                all: Some(Rc::clone(&ids)),
            });
        }
        ids
    }
}

impl Cache {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn document_id(&mut self, doc: &Document, name: &str) -> Option<NodeId> {
        self.ids.lookup(doc, name)
    }

    fn entry<'a>(
        entries: &'a mut HashMap<JsString, Entry>,
        clock: &mut u64,
        text: JsString,
    ) -> Result<&'a mut Entry, String> {
        use std::collections::hash_map::Entry as Slot;
        *clock = clock.wrapping_add(1);
        let stamp = *clock;
        if entries.len() >= MAX_QUERIES && !entries.contains_key(&text) {
            let mut stamps: Vec<u64> = entries.values().map(|e| e.stamp).collect();
            let evict_n = EVICT_BATCH.min(stamps.len());
            if evict_n > 0 {
                let (_, nth, _) = stamps.select_nth_unstable(evict_n - 1);
                let cutoff = *nth;
                entries.retain(|_, e| e.stamp > cutoff);
            }
            if entries.len() >= MAX_QUERIES {
                entries.clear();
            }
        }
        Ok(match entries.entry(text) {
            Slot::Occupied(slot) => {
                let entry = slot.into_mut();
                entry.stamp = stamp;
                entry
            }
            Slot::Vacant(slot) => {
                let entry = Entry::parse(slot.key(), stamp)?;
                slot.insert(entry)
            }
        })
    }
}

fn argument(rt: &mut JsRuntime, args: &[JsVal]) -> Result<JsString, JsVal> {
    let Some(arg) = args.first() else {
        return Err(rt.throw_str("TypeError: missing DOMString argument"));
    };
    rt.checked_text(arg)
}

pub(crate) fn get_by_id(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(root) = unwrap_dom_node(rt, &this).filter(|id| {
        matches!(
            rt.doc.nodes[id.0].kind,
            NodeKind::Document | NodeKind::DocumentFragment
        )
    }) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let name = argument(rt, args)?;
    crate::frames::live::refresh(rt, root);
    let found = if root == rt.doc.root() {
        rt.dom_queries.document_id(&rt.doc, &name)
    } else {
        rt.doc
            .descendant_ids(root)
            .find(|&n| rt.doc.as_element(n).and_then(|e| e.id.as_deref()) == Some(name.as_ref()))
    };
    Ok(found.map_or(JsVal::Null, |id| wrap_dom_node(rt, id)))
}

enum Method {
    First,
    All,
    Matches,
    Closest,
}

fn run(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], method: Method) -> Result<JsVal, JsVal> {
    let Some(root) = unwrap_dom_node(rt, &this) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let valid_receiver = match method {
        Method::First | Method::All => matches!(
            rt.doc.nodes[root.0].kind,
            NodeKind::Document | NodeKind::DocumentFragment | NodeKind::Element(_)
        ),
        Method::Matches | Method::Closest => {
            matches!(rt.doc.nodes[root.0].kind, NodeKind::Element(_))
        }
    };
    if !valid_receiver {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    // ToString may invoke script and mutate the document. Resolve the
    // selector and consult the generation only after conversion returns.
    let text = argument(rt, args)?;
    crate::frames::live::refresh(rt, root);
    let owner_doc = rt.doc.nodes[root.0].owner_doc;
    let focused = crate::frames::live::focused(rt, owner_doc)
        .or_else(|| crate::realms::focused_node_for_root(rt, owner_doc));
    let mut transient;
    let entry = if text.len() > MAX_SELECTOR_BYTES {
        transient = Entry::parse(&text, 0).map_err(|_| throw_dom_exception(rt, 12, "SyntaxError"))?;
        &mut transient
    } else {
        match Cache::entry(&mut rt.dom_queries.entries, &mut rt.dom_queries.clock, text) {
            Ok(entry) => entry,
            Err(_) => return Err(throw_dom_exception(rt, 12, "SyntaxError")),
        }
    };
    if matches!(method, Method::First)
        && root == rt.doc.root()
        && let Some(name) = entry.query.simple_id()
    {
        let found = rt.dom_queries.ids.lookup(&rt.doc, name);
        return Ok(found.map_or(JsVal::Null, |id| wrap_dom_node(rt, id)));
    }
    // Do not expose navigation history through :visited and :link.
    let mut state = InteractionState::default();
    if entry.query.depends_on_state() {
        let live = &rt.view.sources.interaction;
        state.hovered.clone_from(&live.hovered);
        state.active = live.active;
        state.focused = focused;
    }
    let node = match method {
        Method::First => entry.first(&rt.doc, root, &state),
        Method::All => {
            let ids = entry.all(&rt.doc, root, &state);
            // The IDs are immutable and shareable, the JS NodeList is not.
            return Ok(lists::create(rt, root, Source::Snapshot(ids)));
        }
        Method::Matches => return Ok(JsVal::Bool(entry.query.matches(&rt.doc, root, &state))),
        Method::Closest => entry.query.closest(&rt.doc, root, &state),
    };
    Ok(node.map_or(JsVal::Null, |id| wrap_dom_node(rt, id)))
}

pub(crate) fn install_interfaces(rt: &mut JsRuntime) {
    let el = rt.dom_interfaces["Element"];
    let doc = rt.dom_interfaces["Document"];
    let frag = rt.dom_interfaces["DocumentFragment"];
    let qs = rt.alloc_native_fn("querySelector", |rt, t, a| run(rt, t, a, Method::First));
    rt.heap[qs.0].constructible = false;
    rt.heap[qs.0].native_length = 1;
    let qsa = rt.alloc_native_fn("querySelectorAll", |rt, t, a| run(rt, t, a, Method::All));
    rt.heap[qsa.0].constructible = false;
    rt.heap[qsa.0].native_length = 1;
    for target in [el, doc, frag] {
        rt.set_hidden(target, "querySelector", JsVal::Object(qs));
        rt.set_hidden(target, "querySelectorAll", JsVal::Object(qsa));
    }
    let matches_fn = rt.alloc_native_fn("matches", |rt, t, a| run(rt, t, a, Method::Matches));
    rt.heap[matches_fn.0].constructible = false;
    rt.heap[matches_fn.0].native_length = 1;
    let webkit_matches_fn = rt.alloc_native_fn("webkitMatchesSelector", |rt, t, a| {
        run(rt, t, a, Method::Matches)
    });
    rt.heap[webkit_matches_fn.0].constructible = false;
    rt.heap[webkit_matches_fn.0].native_length = 1;
    let closest_fn = rt.alloc_native_fn("closest", |rt, t, a| run(rt, t, a, Method::Closest));
    rt.heap[closest_fn.0].constructible = false;
    rt.heap[closest_fn.0].native_length = 1;
    rt.set_hidden(el, "matches", JsVal::Object(matches_fn));
    rt.set_hidden(el, "webkitMatchesSelector", JsVal::Object(webkit_matches_fn));
    rt.set_hidden(el, "closest", JsVal::Object(closest_fn));
}
