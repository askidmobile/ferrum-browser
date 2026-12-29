//! Trees attached to a host but not included in its DOM child list.
//! Template contents have an inert owner document until adopted.
use crate::{Document, NodeId, NodeKind};
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub(crate) struct Components {
    templates: HashMap<NodeId, NodeId>,
    shadows: HashMap<NodeId, ShadowRoot>,
    attached: HashMap<NodeId, NodeId>,
    pub(crate) manual: HashMap<NodeId, Vec<NodeId>>,
    slots: Vec<NodeId>,
    hosts: HashMap<NodeId, NodeId>,
    inert: Option<NodeId>,
    registered: std::collections::HashSet<String>,
    registered_by_doc: HashMap<NodeId, std::collections::HashSet<String>>,
    defined_nodes: std::collections::HashSet<NodeId>,
    changes: Vec<Reaction>,
    observed: HashMap<NodeId, std::collections::HashSet<String>>,
    adopted_sheets: HashMap<NodeId, Vec<NodeId>>,
    /// Documents whose scripting is off: `DOMParser` and `createHTMLDocument`
    /// make them, and a `noscript` there keeps its markup (Chrome 159).
    unscripted: std::collections::HashSet<NodeId>,
}
impl Components {
    pub(crate) fn forget_nodes(&mut self, freed: &std::collections::HashSet<NodeId>) {
        self.templates
            .retain(|key, value| !freed.contains(key) && !freed.contains(value));
        self.shadows
            .retain(|key, root| !freed.contains(key) && !freed.contains(&root.host));
        self.attached
            .retain(|key, value| !freed.contains(key) && !freed.contains(value));
        self.hosts
            .retain(|key, value| !freed.contains(key) && !freed.contains(value));
        self.manual.retain(|key, nodes| {
            nodes.retain(|node| !freed.contains(node));
            !freed.contains(key) && !nodes.is_empty()
        });
        self.slots.retain(|node| !freed.contains(node));
        self.inert = self.inert.filter(|node| !freed.contains(node));
        self.unscripted.retain(|node| !freed.contains(node));
        self.registered_by_doc.retain(|root, _| !freed.contains(root));
        self.defined_nodes.retain(|node| !freed.contains(node));
        self.observed.retain(|node, _| !freed.contains(node));
        self.adopted_sheets.retain(|root, sheets| {
            sheets.retain(|node| !freed.contains(node));
            !freed.contains(root) && !sheets.is_empty()
        });
        self.changes.retain(|reaction| match reaction {
            Reaction::Connection(node, _) => !freed.contains(node),
            Reaction::Attribute(node, ..) => !freed.contains(node),
            Reaction::Adopted(node, ..) => !freed.contains(node),
        });
    }
}
impl Document {
    pub fn inert_owner(&self, id: NodeId) -> bool {
        self.components.inert == Some(id)
    }
    pub(crate) fn create_template_contents(&mut self, id: NodeId) {
        let owner = match self.components.inert {
            Some(d) => d,
            None => {
                let d = self.alloc_node(NodeKind::Document);
                self.components.inert = Some(d);
                d
            }
        };
        let content = self.create_fragment();
        self.nodes[content.0].owner_doc = owner;
        self.components.templates.insert(id, content);
        self.components.hosts.insert(content, id);
    }
    pub fn template_contents(&self, id: NodeId) -> Option<NodeId> {
        self.components.templates.get(&id).copied()
    }
    pub(crate) fn content_target(&self, id: NodeId) -> NodeId {
        self.template_contents(id).unwrap_or(id)
    }
    /// True when `node` lies inside the contents of a template. The serializer
    /// writes the text of a `plaintext` as it is, and the text of a `noscript`
    /// as it is only where scripting is on and the noscript is outside
    /// template contents (Chrome 159).
    pub(crate) fn literal_text_parent(&self, node: NodeId) -> bool {
        let Some(parent) = self.nodes.get(node.0).and_then(|n| n.parent) else {
            return false;
        };
        let Some(el) = self.as_element(parent) else {
            return false;
        };
        if el.namespace != crate::Namespace::Html {
            return false;
        }
        if el.tag_name == "plaintext" {
            return true;
        }
        // Without scripting a `noscript` holds ordinary markup, escaped like any text.
        el.tag_name == "noscript"
            && self.scripting_enabled(parent)
            && !self.in_template_contents(parent)
    }
    /// True when `node` is inside the contents of a template. A `noscript`
    /// there is not raw text: a fragment whose context is a template parses
    /// its markup, and the text is serialized escaped (Chrome 159).
    /// A shadow root is hosted too, but follows its document's scripting.
    fn in_template_contents(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if let Some(&host) = self.components.hosts.get(&id)
                && self.components.templates.get(&host) == Some(&id)
            {
                return true;
            }
            current = self.nodes[id.0].parent;
        }
        false
    }
    /// True when scripts may run in the document that owns `node`: false in a
    /// document made by `DOMParser` or `createHTMLDocument`, and in the owner
    /// document of template contents, where a `noscript` keeps its markup
    /// (Chrome 159).
    pub fn scripting_enabled(&self, node: NodeId) -> bool {
        let owner = self.nodes[node.0].owner_doc;
        Some(owner) != self.components.inert && !self.components.unscripted.contains(&owner)
    }
    /// Marks the document `doc` as one whose scripting is off.
    pub fn set_scripting_off(&mut self, doc: NodeId) {
        self.components.unscripted.insert(doc);
    }
    /// True when `doc` itself is a scripting-disabled document.
    pub(crate) fn is_unscripted_document(&self, doc: NodeId) -> bool {
        self.components.unscripted.contains(&doc)
    }
    /// Validity of insertions additionally accounts for host links (DOM
    /// 'host-including inclusive ancestor'). A normal parent walk must not
    /// expose template contents or a shadow root as children of a host.
    pub fn would_cycle(&self, parent: NodeId, child: NodeId) -> bool {
        let mut node = Some(parent);
        while let Some(n) = node {
            if n == child {
                return true;
            }
            node = self.nodes[n.0]
                .parent
                .or_else(|| self.components.hosts.get(&n).copied());
        }
        false
    }
    pub(crate) fn append_from_parser(&mut self, parent: NodeId, child: NodeId) {
        self.append_child(self.content_target(parent), child);
    }
}

/// DOM mutations can also originate in the editor or the HTML parser.
/// Collect reactions without calling into a JS realm during tree surgery.
#[derive(Clone, Debug)]
pub enum Reaction {
    Connection(NodeId, bool),
    Attribute(NodeId, String, Option<String>, Option<String>, Option<String>),
    Adopted(NodeId, NodeId, NodeId),
}
impl Document {
    pub fn register_custom(&mut self, name: String) {
        self.components.registered.insert(name);
    }
    pub fn register_custom_in_doc(&mut self, doc_root: NodeId, name: String) {
        self.components.registered.insert(name.clone());
        let inserted = self
            .components
            .registered_by_doc
            .entry(doc_root)
            .or_default()
            .insert(name);
        if inserted {
            self.mark_tree_mutated(doc_root);
            self.mark_dirty();
        }
    }
    pub fn mark_defined_element(&mut self, id: NodeId) {
        if self.components.defined_nodes.insert(id) {
            self.mark_tree_mutated(id);
            self.mark_dirty();
        }
    }
    pub(crate) fn mark_defined_element_silent(&mut self, id: NodeId) {
        self.components.defined_nodes.insert(id);
    }
    /// Stable hash of custom-element registrations and defined nodes belonging
    /// to `doc_root` (used to invalidate visual mirrors on `customElements.define`).
    pub fn defined_elements_hash(&self, doc_root: NodeId) -> u64 {
        let mut hash: u64 = 0;
        if let Some(names) = self.components.registered_by_doc.get(&doc_root) {
            for name in names {
                let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                for &b in name.as_bytes() {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x100_0000_01b3);
                }
                hash ^= h;
            }
        }
        for &nid in &self.components.defined_nodes {
            if self.nodes.get(nid.0).is_some_and(|n| n.owner_doc == doc_root) {
                hash ^= (nid.0 as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
        }
        hash
    }
    pub fn observe_custom(&mut self, node: NodeId, names: &[String]) {
        self.components
            .observed
            .insert(node, names.iter().cloned().collect());
    }
    pub fn pending_reactions(&self) -> bool {
        !self.components.changes.is_empty()
    }
    pub fn take_reactions(&mut self) -> Vec<Reaction> {
        std::mem::take(&mut self.components.changes)
    }
    /// Preserve unstarted reactions, including the order between a nested
    /// reaction queue and the caller that triggered it.
    pub fn defer_reactions(&mut self, changes: impl Iterator<Item = Reaction>) {
        self.components.changes.extend(changes);
    }
    pub fn including_shadow(&self, root: NodeId) -> Vec<NodeId> {
        if self.components.shadows.is_empty() {
            let mut nodes = vec![root];
            nodes.extend(self.descendants(root));
            return nodes;
        }
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            out.push(id);
            let mut sibling = self.nodes[id.0].last_child;
            while let Some(child) = sibling {
                stack.push(child);
                sibling = self.nodes[child.0].prev_sibling;
            }
            if let Some(shadow) = self.shadow_root(id) {
                stack.push(shadow);
            }
        }
        out
    }
    pub fn tree_root(&self, mut node: NodeId) -> NodeId {
        while let Some(parent) = self.nodes[node.0].parent {
            node = parent;
        }
        node
    }
    pub fn composed_root(&self, node: NodeId) -> NodeId {
        let mut root = self.tree_root(node);
        while let Some(shadow) = self.shadow(root) {
            root = self.tree_root(shadow.host);
        }
        root
    }
    /// An owning template keeps its contents reachable, just as a shadow
    /// host owns the shadow root. Unlike composed_root this walk includes
    /// inert template links. Do not use it to determine connectivity.
    pub fn host_including_root(&self, node: NodeId) -> NodeId {
        let mut root = self.tree_root(node);
        while let Some(&host) = self.components.hosts.get(&root) {
            root = self.tree_root(host);
        }
        root
    }
    pub fn custom_name(&self, id: NodeId) -> Option<&str> {
        let el = self
            .as_element(id)
            .filter(|e| e.namespace == crate::Namespace::Html)?;
        if el.tag_name.contains('-') {
            Some(&el.tag_name)
        } else {
            el.get_attr("is")
        }
    }
    pub(crate) fn component_connection(&mut self, parent: NodeId, child: NodeId, added: bool) {
        if self.components.registered.is_empty()
            || !matches!(self.nodes[self.composed_root(parent).0].kind, NodeKind::Document)
        {
            return;
        }
        if !matches!(self.nodes[child.0].kind, NodeKind::Element(_)) {
            return;
        }
        for id in self.including_shadow(child) {
            if self
                .custom_name(id)
                .is_some_and(|n| self.components.registered.contains(n))
            {
                self.components
                    .changes
                    .push(Reaction::Connection(id, added));
            }
        }
    }
    pub(crate) fn component_adopted(&mut self, root: NodeId, owner: NodeId) {
        if self.components.observed.is_empty() {
            return;
        }
        for id in self.including_shadow(root) {
            let old = self.nodes[id.0].owner_doc;
            if old != owner && self.components.observed.contains_key(&id) {
                self.components
                    .changes
                    .push(Reaction::Adopted(id, old, owner));
            }
        }
    }
    pub(crate) fn component_attribute(&mut self, node: NodeId, name: &str, next: Option<&str>) {
        if !self.components.observed.contains_key(&node) {
            return;
        }
        let found = self.as_element(node).and_then(|el| {
            let idx = el.find_attr_by_qname(name, false)?;
            Some((
                el.attr_namespace(idx).map(str::to_owned),
                el.attr_local_name(idx).unwrap_or(name).to_owned(),
                el.attributes[idx].1.clone(),
            ))
        });
        if let Some((ns, local, old_val)) = found {
            self.component_attribute_ns(node, ns.as_deref(), &local, Some(&old_val), next);
        } else {
            let local = name.to_ascii_lowercase();
            self.component_attribute_ns(node, None, &local, None, next);
        }
    }

    pub(crate) fn component_attribute_ns(
        &mut self,
        node: NodeId,
        ns: Option<&str>,
        local_name: &str,
        old: Option<&str>,
        next: Option<&str>,
    ) {
        let Some(watch) = self.components.observed.get(&node) else {
            return;
        };
        if watch.is_empty() || !watch.contains(local_name) {
            return;
        }
        if old.is_some() || next.is_some() {
            self.components.changes.push(Reaction::Attribute(
                node,
                local_name.to_owned(),
                old.map(str::to_owned),
                next.map(str::to_owned),
                ns.map(str::to_owned),
            ));
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShadowRoot {
    pub host: NodeId,
    pub closed: bool,
    pub delegates_focus: bool,
    pub manual: bool,
    pub clonable: bool,
    pub serializable: bool,
    pub declarative: bool,
}
impl Document {
    pub fn has_shadow_trees(&self) -> bool {
        !self.components.shadows.is_empty()
    }
    pub fn shadow(&self, fragment: NodeId) -> Option<&ShadowRoot> {
        self.components.shadows.get(&fragment)
    }
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.components.attached.get(&host).copied()
    }
    pub fn shadow_scope(&self, id: NodeId) -> Option<NodeId> {
        if !self.has_shadow_trees() {
            return None;
        }
        let root = self.tree_root(id);
        self.shadow(root).map(|_| root)
    }
    pub fn set_adopted_stylesheets(&mut self, root: NodeId, style_nodes: Vec<NodeId>) {
        if style_nodes.is_empty() {
            if self.components.adopted_sheets.remove(&root).is_some() {
                self.mark_tree_mutated(root);
            }
        } else if self.components.adopted_sheets.get(&root) != Some(&style_nodes) {
            self.components.adopted_sheets.insert(root, style_nodes);
            self.mark_tree_mutated(root);
        }
    }
    pub fn adopted_stylesheets(&self, root: NodeId) -> &[NodeId] {
        self.components
            .adopted_sheets
            .get(&root)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    /// Returns `(style_node, shadow_scope)` for all adopted stylesheets on `doc_root`
    /// (`scope = None`) and shadow roots connected beneath `doc_root` (`scope = Some(root)`),
    /// in shadow-including tree order.
    pub fn adopted_stylesheets_in(&self, doc_root: NodeId) -> Vec<(NodeId, Option<NodeId>)> {
        if self.components.adopted_sheets.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if let Some(doc_sheets) = self.components.adopted_sheets.get(&doc_root) {
            out.extend(doc_sheets.iter().copied().map(|id| (id, None)));
        }
        if self.has_shadow_trees() {
            let mut pending = vec![doc_root];
            while let Some(id) = pending.pop() {
                let node = &self.nodes[id.0];
                if id != doc_root
                    && let Some(next) = node.next_sibling
                {
                    pending.push(next);
                }
                if let NodeKind::Element(el) = &node.kind
                    && el.tag_name == "template"
                {
                    continue;
                }
                if let Some(child) = node.first_child {
                    pending.push(child);
                }
                if let Some(sr) = self.shadow_root(id) {
                    if let Some(sheets) = self.components.adopted_sheets.get(&sr) {
                        out.extend(sheets.iter().copied().map(|sid| (sid, Some(sr))));
                    }
                    pending.push(sr);
                }
            }
        }
        out
    }
    /// Returns `(style_node, shadow_scope)` for all adopted stylesheets on the
    /// document root (`scope = None`) and connected shadow roots (`scope = Some(root)`),
    /// in shadow-including tree order.
    pub fn all_adopted_stylesheets(&self) -> Vec<(NodeId, Option<NodeId>)> {
        self.adopted_stylesheets_in(self.root())
    }
    pub fn is_defined_element(&self, id: NodeId) -> bool {
        let Some(el) = self.as_element(id) else {
            return false;
        };
        if el.namespace != crate::Namespace::Html || !valid_custom_element_name(&el.tag_name) {
            return true;
        }
        if self.components.defined_nodes.contains(&id) {
            return true;
        }
        let owner = self.nodes[id.0].owner_doc;
        if let Some(by_doc) = self.components.registered_by_doc.get(&owner) {
            return by_doc.contains(&el.tag_name);
        }
        if !self.components.registered_by_doc.is_empty() {
            return false;
        }
        self.components.registered.contains(&el.tag_name)
    }
    pub fn attach_shadow(&mut self, config: ShadowRoot) -> Option<NodeId> {
        let host = config.host;
        self.as_element(host)?;
        if let Some(existing) = self.shadow_root(host) {
            let original = self.shadow(existing)?;
            if !original.declarative || original.closed != config.closed {
                return None;
            }
            self.clear_children(existing);
            self.components.shadows.get_mut(&existing)?.declarative = false;
            return Some(existing);
        }
        let root = self.create_fragment();
        self.nodes[root.0].owner_doc = self.nodes[host.0].owner_doc;
        self.components.hosts.insert(root, host);
        self.components.shadows.insert(root, config);
        self.components.attached.insert(host, root);
        self.mark_tree_mutated(host);
        Some(root)
    }
    pub fn is_slot(&self, node: NodeId) -> bool {
        self.as_element(node)
            .is_some_and(|e| e.tag_name == "slot" && e.namespace == crate::Namespace::Html)
    }
    pub(crate) fn add_slot(&mut self, id: NodeId) {
        self.components.slots.push(id);
    }
    pub fn slots(&self) -> &[NodeId] {
        &self.components.slots
    }
    pub fn assign(&mut self, slot: NodeId, items: Vec<NodeId>) {
        if !self.is_slot(slot) {
            return;
        }
        let mut unique = std::collections::HashSet::new();
        let nodes = items
            .into_iter()
            .filter(|&n| self.slottable(n) && unique.insert(n))
            .collect();
        for list in self.components.manual.values_mut() {
            list.retain(|n| !unique.contains(n));
        }
        self.components.manual.insert(slot, nodes);
        self.mark_tree_mutated(slot);
    }
    pub fn slottable(&self, node: NodeId) -> bool {
        matches!(
            self.nodes[node.0].kind,
            NodeKind::Element(_) | NodeKind::Text(_)
        )
    }
    fn name_or_empty(&self, node: NodeId, attr: &str) -> &str {
        self.as_element(node)
            .and_then(|e| e.get_attr(attr))
            .unwrap_or_default()
    }
    pub fn assigned_slot(&self, id: NodeId) -> Option<NodeId> {
        if !self.has_shadow_trees() || !self.slottable(id) {
            return None;
        }
        let root = self.shadow_root(self.nodes[id.0].parent?)?;
        let manual = self.shadow(root)?.manual;
        let name = self.name_or_empty(id, "slot");
        self.descendants(root).into_iter().find(|&n| {
            self.is_slot(n)
                && if manual {
                    self.components
                        .manual
                        .get(&n)
                        .is_some_and(|items| items.contains(&id))
                } else {
                    self.name_or_empty(n, "name") == name
                }
        })
    }
    pub fn assigned_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        if !self.is_slot(slot) {
            return Vec::new();
        }
        let root = self.tree_root(slot);
        let Some(shadow) = self.shadow(root) else {
            return Vec::new();
        };
        if shadow.manual {
            return self
                .components
                .manual
                .get(&slot)
                .into_iter()
                .flatten()
                .copied()
                .filter(|n| self.nodes[n.0].parent == Some(shadow.host))
                .collect();
        }
        let name = self.name_or_empty(slot, "name");
        if self
            .descendants(root)
            .into_iter()
            .take_while(|&n| n != slot)
            .any(|n| self.is_slot(n) && self.name_or_empty(n, "name") == name)
        {
            return Vec::new();
        }
        self.children(shadow.host)
            .into_iter()
            .filter(|&n| self.slottable(n) && self.name_or_empty(n, "slot") == name)
            .collect()
    }
    pub fn flattened_nodes(&self, slot: NodeId) -> Vec<NodeId> {
        if !self.is_slot(slot) || self.shadow_scope(slot).is_none() {
            return Vec::new();
        }
        let mut flat = Vec::new();
        let mut stack = vec![slot];
        while let Some(n) = stack.pop() {
            if self.is_slot(n) && self.shadow_scope(n).is_some() {
                let mut list = self.assigned_nodes(n);
                if list.is_empty() {
                    list = self.children(n);
                }
                stack.extend(list.into_iter().rev());
            } else if self.slottable(n) {
                flat.push(n);
            }
        }
        flat
    }
    /// Rendering sees a host's shadow tree and the nodes distributed into
    /// slots. DOM traversal and querySelector continue to use children().
    pub fn flat_children(&self, parent: NodeId) -> Vec<NodeId> {
        if self.has_shadow_trees() {
            if let Some(root) = self.shadow_root(parent) {
                return self.children(root);
            }
            if self.is_slot(parent) {
                let assigned = self.assigned_nodes(parent);
                if !assigned.is_empty() {
                    return assigned;
                }
            }
        }
        self.children(parent)
    }
    /// Parent in the flattened tree that layout and style inheritance traverse:
    /// a node distributed into a `<slot>` continues through that slot, an
    /// unassigned light-DOM child of a shadow host or a slot fallback with
    /// assigned nodes has no flattened parent, and a root of a shadow tree
    /// continues through its host. Mirrors `flat_children`.
    pub fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        if !self.has_shadow_trees() {
            return self.nodes.get(node.0).and_then(|n| n.parent);
        }
        if let Some(slot) = self.assigned_slot(node) {
            return Some(slot);
        }
        let Some(parent) = self.nodes.get(node.0).and_then(|n| n.parent) else {
            return self.shadow(node).map(|shadow| shadow.host);
        };
        if self.shadow_root(parent).is_some() {
            return None;
        }
        if self.is_slot(parent) && !self.assigned_nodes(parent).is_empty() {
            return None;
        }
        if let Some(shadow) = self.shadow(parent) {
            return Some(shadow.host);
        }
        Some(parent)
    }
    /// Parent in the composed tree: the DOM parent, and for the root of a
    /// shadow tree its host. Unlike `flat_parent` this does not follow
    /// `<slot>` distribution, so a slotted node stays under its light-DOM
    /// parent. Used for focus and hover ancestry that crosses shadow
    /// boundaries without entering slot projection.
    pub fn composed_parent(&self, node: NodeId) -> Option<NodeId> {
        self.nodes
            .get(node.0)
            .and_then(|n| n.parent)
            .or_else(|| self.shadow(node).map(|shadow| shadow.host))
    }
    /// Ancestors of `node` in the composed tree (nearest first), crossing
    /// shadow-root → host boundaries without following `<slot>` assignment.
    pub fn composed_ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = node;
        let limit = self.nodes.len().saturating_add(8);
        for _ in 0..limit {
            let Some(next) = self.composed_parent(cur) else {
                break;
            };
            if next == cur {
                break;
            }
            out.push(next);
            cur = next;
        }
        out
    }
    pub fn flat_elements(&self, parent: NodeId) -> Vec<NodeId> {
        self.flat_children(parent)
            .into_iter()
            .filter(|&n| self.as_element(n).is_some())
            .collect()
    }
    /// Pre-order traversal of the flat tree rooted at `root`: a slot is
    /// replaced by its distributed (or fallback) children instead of being
    /// skipped, so slotted light nodes appear at the slot position rather
    /// than after the shadow subtree. The root itself is the first item.
    /// Visit each live slot at most once; ordinary DOM depth is not a limit.
    pub fn flat_tree_order(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        let mut seen = vec![false; self.nodes.slot_len()];
        while let Some(id) = stack.pop() {
            if !self.contains(id) || seen[id.slot()] {
                continue;
            }
            seen[id.slot()] = true;
            out.push(id);
            stack.extend(self.flat_children(id).into_iter().rev());
        }
        out
    }
    /// True when `node` takes part in the flat tree: every light child of a
    /// shadow host is assigned to a slot, and fallback content of a slot is
    /// ignored while that slot receives assigned nodes.
    pub fn is_in_flat_tree(&self, node: NodeId) -> bool {
        let mut cur = node;
        let mut hops = 0usize;
        let limit = self.nodes.slot_len().saturating_add(1);
        loop {
            hops += 1;
            if hops > limit || !self.contains(cur) {
                return false;
            }
            let Some(parent) = self.nodes.get(cur.0).and_then(|n| n.parent) else {
                if let Some(shadow) = self.shadow(cur) {
                    cur = shadow.host;
                    continue;
                }
                return true;
            };
            if self.shadow_root(parent).is_some() {
                let Some(slot) = self.assigned_slot(cur) else {
                    return false;
                };
                cur = slot;
                continue;
            }
            if self.is_slot(parent) && !self.assigned_nodes(parent).is_empty() {
                // Fallback children of a filled slot are not rendered.
                return false;
            }
            cur = parent;
        }
    }
    pub fn flat_parent_chain(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = Some(node);
        let mut hops = 0usize;
        let limit = self.nodes.slot_len().saturating_add(1);
        while let Some(id) = cur {
            hops += 1;
            if hops > limit {
                break;
            }
            out.push(id);
            cur = self.flat_parent(id);
        }
        out
    }
}

impl Document {
    pub fn inside_tree(&self, mut node: NodeId, root: NodeId) -> bool {
        loop {
            let current = self.tree_root(node);
            if current == root {
                return true;
            }
            let Some(s) = self.shadow(current) else {
                return false;
            };
            node = s.host;
        }
    }
    pub fn retarget(&self, mut target: NodeId, against: Option<NodeId>) -> Option<NodeId> {
        if !self.has_shadow_trees() {
            return Some(target);
        }
        loop {
            let root = self.tree_root(target);
            let Some(shadow) = self.shadow(root) else {
                return Some(target);
            };
            if against.is_some_and(|n| self.inside_tree(n, root)) {
                return Some(target);
            }
            target = shadow.host;
        }
    }
    pub fn visible_in_path(&self, mut target: NodeId, against: Option<NodeId>) -> bool {
        if !self.has_shadow_trees() {
            return true;
        }
        loop {
            let root = self.tree_root(target);
            let Some(shadow) = self.shadow(root) else {
                return true;
            };
            if shadow.closed && !against.is_some_and(|n| self.inside_tree(n, root)) {
                return false;
            }
            target = shadow.host;
        }
    }
    pub fn event_path(&self, target: NodeId, composed: bool) -> Vec<NodeId> {
        if !self.has_shadow_trees() {
            return self.ancestors(target);
        }
        let start = self.tree_root(target);
        let mut n = target;
        let mut path = Vec::new();
        loop {
            if let Some(parent) = self.assigned_slot(n).or(self.nodes[n.0].parent) {
                n = parent;
            } else if (composed || n != start)
                && let Some(root) = self.shadow(n)
            {
                n = root.host;
            } else {
                break;
            }
            path.push(n);
        }
        path
    }
}

/// Walk elements that can provide resources, in shadow-including order.
/// Template contents belong to a different document. Noscript is inert
/// only while scripting is enabled. Carry the tree scope during traversal.
impl Document {
    pub fn active_elements(&self, scripting: bool) -> Vec<(NodeId, Option<NodeId>)> {
        let mut out = Vec::new();
        let mut pending = vec![(self.root(), None)];
        let shadow = self.has_shadow_trees();
        while let Some((id, scope)) = pending.pop() {
            let node = &self.nodes[id.0];
            if let Some(next) = node.next_sibling {
                pending.push((next, scope))
            }
            if let NodeKind::Element(el) = &node.kind {
                out.push((id, scope));
                if el.tag_name == "template" || scripting && el.tag_name == "noscript" {
                    continue;
                }
            }
            if let Some(child) = node.first_child {
                pending.push((child, scope))
            }
            if shadow && let Some(root) = self.shadow_root(id) {
                pending.push((root, Some(root)))
            }
        }
        out
    }
}

pub fn valid_custom_element_name(s: &str) -> bool {
    s.starts_with(|c:char|c.is_ascii_lowercase()) && s.contains('-') &&
    !matches!(s,"annotation-xml"|"color-profile"|"font-face"|"font-face-src"|"font-face-uri"|"font-face-format"|"font-face-name"|"missing-glyph") &&
    s.chars().all(|ch|matches!(ch,'-'|'.'|'0'..='9'|'_'|'a'..='z'|'\u{b7}'|'\u{c0}'..='\u{d6}'|'\u{d8}'..='\u{f6}'|'\u{f8}'..='\u{37d}'|'\u{37f}'..='\u{1fff}'|'\u{200c}'..='\u{200d}'|'\u{203f}'..='\u{2040}'|'\u{2070}'..='\u{218f}'|'\u{2c00}'..='\u{2fef}'|'\u{3001}'..='\u{d7ff}'|'\u{f900}'..='\u{fdcf}'|'\u{fdf0}'..='\u{fffd}'|'\u{10000}'..='\u{effff}'))
}

impl Document {
    pub fn shadow_host_allowed(&self, id: NodeId) -> bool {
        self.as_element(id).is_some_and(|el| {
            el.namespace == crate::Namespace::Html
                && (valid_custom_element_name(&el.tag_name)
                    || matches!(
                        el.tag_name.as_str(),
                        "article"
                            | "aside"
                            | "blockquote"
                            | "body"
                            | "div"
                            | "footer"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "header"
                            | "main"
                            | "nav"
                            | "p"
                            | "section"
                            | "span"
                    ))
        })
    }

    /// Convert parser-created templates only during document parsing or
    /// setHTMLUnsafe. DOMParser and innerHTML keep templates inert.
    pub fn materialize_declarative(&mut self, context: NodeId) {
        if self.components.templates.is_empty() {
            return;
        }
        let mut pending = self.children(context);
        pending.reverse();
        while let Some(id) = pending.pop() {
            let contents = if let Some(fragment) = self.template_contents(id) {
                let Some(host) = self.nodes[id.0].parent else {
                    continue;
                };
                let Some(el) = self.as_element(id) else {
                    continue;
                };
                let Some(mode) = el.get_attr("shadowrootmode") else {
                    continue;
                };
                let closed = mode.eq_ignore_ascii_case("closed");
                if !closed && !mode.eq_ignore_ascii_case("open")
                    || self.shadow_root(host).is_some()
                    || !self.shadow_host_allowed(host)
                {
                    continue;
                }
                let config = ShadowRoot {
                    host,
                    closed,
                    declarative: true,
                    delegates_focus: el.get_attr("shadowrootdelegatesfocus").is_some(),
                    manual: el
                        .get_attr("shadowrootslotassignment")
                        .is_some_and(|v| v.eq_ignore_ascii_case("manual")),
                    clonable: el.get_attr("shadowrootclonable").is_some(),
                    serializable: el.get_attr("shadowrootserializable").is_some(),
                };
                let Some(root) = self.attach_shadow(config) else {
                    continue;
                };
                self.detach(id);
                for n in self.children(fragment) {
                    self.append_child(root, n)
                }
                root
            } else {
                id
            };
            let mut last = self.nodes[contents.0].last_child;
            while let Some(child) = last {
                pending.push(child);
                last = self.nodes[child.0].prev_sibling;
            }
        }
    }
}

#[cfg(test)]
mod adopted_and_modal_tests {
    use super::*;
    use crate::parse_html;

    #[test]
    fn adopted_stylesheets_and_modal_dialogs_track_scopes_and_dirty_generation() {
        let mut doc = parse_html(r#"<div id="host"></div><dialog id="dlg"></dialog>"#);
        let host = doc.get_element_by_id("host").unwrap();
        let sr = doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .unwrap();
        let s_doc = doc.create_element("style", crate::Namespace::Html, Vec::new());
        let s_sr = doc.create_element("style", crate::Namespace::Html, Vec::new());
        let gen0 = doc.dirty_generation;
        doc.set_adopted_stylesheets(doc.root(), vec![s_doc]);
        doc.set_adopted_stylesheets(sr, vec![s_sr]);
        assert!(doc.dirty_generation > gen0);
        assert_eq!(doc.adopted_stylesheets(doc.root()), &[s_doc]);
        assert_eq!(doc.adopted_stylesheets(sr), &[s_sr]);
        assert_eq!(
            doc.all_adopted_stylesheets(),
            vec![(s_doc, None), (s_sr, Some(sr))]
        );

        let dlg = doc.get_element_by_id("dlg").unwrap();
        assert!(!doc.is_modal_dialog(dlg));
        doc.show_modal_dialog(dlg);
        assert!(doc.is_modal_dialog(dlg));
        assert!(doc.get_attribute(dlg, "open").is_some());
        doc.remove_attribute(dlg, "open");
        assert!(!doc.is_modal_dialog(dlg));
        assert!(doc.is_defined_element(host));
    }
}
