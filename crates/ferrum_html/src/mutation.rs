//! DOM mutation records. The arena has no JS dependency. Only interested
//! observers receive records and the VM schedules delivery at a checkpoint.
use crate::dom::{Document, NodeId, NodeKind};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub attributes: bool,
    pub attribute_old_value: bool,
    pub filter: Option<Vec<String>>,
    pub child_list: bool,
    pub character_data: bool,
    pub character_data_old_value: bool,
    pub subtree: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Children {
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub previous: Option<NodeId>,
    pub next: Option<NodeId>,
}
#[derive(Clone, Debug)]
pub enum Change {
    Attribute {
        local_name: String,
        namespace: Option<String>,
    },
    Data,
    ChildList(Children),
}

#[derive(Clone, Debug)]
pub struct Record {
    pub target: NodeId,
    pub change: Arc<Change>,
    pub old_value: Option<Arc<str>>,
}
#[derive(Debug)]
struct Registration {
    id: usize,
    root: NodeId,
    options: Options,
    // Detached descendants are still observed up to the next delivery.
    transient: HashSet<NodeId>,
}
#[derive(Default, Debug)]
struct Batch {
    depth: usize,
    children: Children,
}
#[derive(Debug, Default)]
pub struct Observers {
    // A small invalidation hint for synchronous layout after the ordinary
    // reflow budget runs out. Retain neither text nor per-node state.
    recent_content: VecDeque<(u64, NodeId)>,
    subscriptions: Vec<Registration>,
    records: HashMap<usize, Vec<Record>>,
    pending: VecDeque<usize>,
    pending_ids: HashSet<usize>,
    queued: bool,
    batches: HashMap<NodeId, Batch>,
    queued_bytes: usize,
}
impl Clone for Observers {
    // Cloning a document (e.g. a frame snapshot) cannot copy callbacks
    // registered in another execution context.
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl Observers {
    pub fn register(&mut self, id: usize, root: NodeId, options: Options) {
        if let Some(old) = self
            .subscriptions
            .iter_mut()
            .find(|r| r.id == id && r.root == root)
        {
            old.options = options;
            old.transient.clear();
        } else {
            self.subscriptions.push(Registration {
                id,
                root,
                options,
                transient: HashSet::new(),
            });
        }
    }
    pub fn disconnect(&mut self, id: usize) {
        self.subscriptions.retain(|r| r.id != id);
        self.records.remove(&id);
        self.pending_ids.remove(&id);
        self.pending.retain(|&p| p != id);
    }
    pub fn roots(&self) -> impl Iterator<Item = usize> + '_ {
        self.subscriptions.iter().map(|s| s.id)
    }
    /// Pending records and subscriptions keep the referenced nodes observable
    /// until delivery, even when script removes their subtree before the next
    /// checkpoint or an arena collection runs.
    pub fn trace_nodes(&self, mut visit: impl FnMut(NodeId)) {
        for entry in &self.subscriptions {
            visit(entry.root);
            for &node in &entry.transient {
                visit(node);
            }
        }
        for (&target, batch) in &self.batches {
            visit(target);
            for node in batch
                .children
                .added
                .iter()
                .chain(&batch.children.removed)
                .chain(&batch.children.previous)
                .chain(&batch.children.next)
            {
                visit(*node);
            }
        }
        for record in self.records.values().flatten() {
            visit(record.target);
            if let Change::ChildList(kids) = record.change.as_ref() {
                for node in kids.added.iter().chain(&kids.removed)
                    .chain(&kids.next).chain(&kids.previous)
                {
                    visit(*node);
                }
            }
        }
    }
    /// Drops records, batches and subscriptions whose nodes were reclaimed.
    pub fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        self.recent_content.retain(|(_, node)| !freed.contains(node));
        self.batches.retain(|target, _| !freed.contains(target));
        for subscription in &mut self.subscriptions {
            subscription.transient.retain(|node| !freed.contains(node));
        }
        self.subscriptions
            .retain(|entry| !freed.contains(&entry.root));
        for records in self.records.values_mut() {
            records.retain_mut(|record| {
                if freed.contains(&record.target) {
                    return false;
                }
                if let Some(change) = Arc::get_mut(&mut record.change)
                    && let Change::ChildList(kids) = change
                {
                    kids.added.retain(|node| !freed.contains(node));
                    kids.removed.retain(|node| !freed.contains(node));
                    if kids.previous.is_some_and(|node| freed.contains(&node)) {
                        kids.previous = None;
                    }
                    if kids.next.is_some_and(|node| freed.contains(&node)) {
                        kids.next = None;
                    }
                }
                true
            });
        }
        self.records.retain(|_, records| !records.is_empty());
    }
    pub fn take(&mut self, id: usize) -> Vec<Record> {
        self.records.remove(&id).unwrap_or_default()
    }
    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }
    pub fn schedule(&mut self) -> bool {
        if !self.pending.is_empty() && !self.queued {
            self.queued = true;
            true
        } else {
            false
        }
    }
    pub fn delivery(&mut self) -> VecDeque<usize> {
        self.queued = false;
        self.queued_bytes = 0;
        self.pending_ids.clear();
        std::mem::take(&mut self.pending)
    }
    /// Resume an interrupted delivery in subscription order. An earlier
    /// callback may have queued a second notification for the same observer.
    pub fn defer_delivery(&mut self, mut observers: VecDeque<usize>) {
        let active: HashSet<_> = self.subscriptions.iter().map(|entry| entry.id).collect();
        observers.retain(|id| active.contains(id));
        let mut pending: HashSet<_> = observers.iter().copied().collect();
        observers.extend(self.pending.drain(..).filter(|id| pending.insert(*id)));
        self.pending_ids = pending;
        self.pending = observers;
    }
    pub fn expire_detached(&mut self, id: usize) {
        for r in &mut self.subscriptions {
            if r.id == id {
                r.transient.clear();
            }
        }
    }
    pub fn begin_children(&mut self, target: NodeId) {
        if !self.subscriptions.is_empty() {
            self.batches.entry(target).or_default().depth += 1;
        }
    }
    fn push(&mut self, nodes: &crate::dom::NodeArena, target: NodeId, change: Change, old: Option<&str>) {
        if self.subscriptions.is_empty() {
            return;
        }
        if let Change::ChildList(kids) = &change
            && let Some(batch) = self.batches.get_mut(&target)
        {
            let group = &mut batch.children;
            if group.added.is_empty() && group.removed.is_empty() {
                group.previous = kids.previous;
            }
            group.next = kids.next;
            group.added.extend_from_slice(&kids.added);
            group.removed.extend_from_slice(&kids.removed);
            return;
        }
        let mut interested: Vec<(usize, bool)> = Vec::new();
        for entry in &mut self.subscriptions {
            let opts = &entry.options;
            let mut matches = target == entry.root;
            if !matches && opts.subtree {
                let mut cur = Some(target);
                while let Some(n) = cur {
                    if entry.root == n || entry.transient.contains(&n) {
                        matches = true;
                        break;
                    }
                    cur = nodes[n.0].parent;
                }
            }
            if !matches {
                continue;
            }
            let keep_old = match &change {
                Change::Data if opts.character_data => opts.character_data_old_value,
                Change::Attribute {
                    local_name,
                    namespace,
                } if opts.attributes
                    && opts
                        .filter
                        .as_ref()
                        .is_none_or(|names| namespace.is_none() && names.contains(local_name)) =>
                {
                    opts.attribute_old_value
                }
                Change::ChildList(children) => {
                    if opts.subtree && !children.removed.is_empty() {
                        entry.transient.extend(children.removed.iter().copied());
                        if self.pending_ids.insert(entry.id) {
                            self.pending.push_back(entry.id);
                        }
                    }
                    if !opts.child_list {
                        continue;
                    }
                    false
                }
                _ => continue,
            };
            if let Some((_, flag)) = interested.iter_mut().find(|(id, _)| *id == entry.id) {
                *flag |= keep_old;
            } else {
                interested.push((entry.id, keep_old));
            }
        }
        if interested.is_empty() {
            return;
        }
        let size = match &change {
            Change::ChildList(kids) => {
                (kids.removed.len() + kids.added.len()) * std::mem::size_of::<NodeId>()
            }
            Change::Attribute {
                local_name,
                namespace,
            } => local_name.len() + namespace.as_ref().map_or(0, String::len),
            _ => 0,
        } + if interested.iter().any(|&(_, old)| old) {
            old.map_or(0, str::len)
        } else {
            0
        };
        if self.queued_bytes.saturating_add(size) > 32 * 1024 * 1024 {
            return;
        }
        self.queued_bytes += size;
        let change = Arc::new(change);
        let mut shared: Option<Arc<str>> = None;
        for (id, keep) in interested {
            if self.queued_bytes >= 32 * 1024 * 1024 {
                break;
            }
            let records = self.records.entry(id).or_default();
            if records.len() >= 16384 {
                continue;
            }
            if self.pending_ids.insert(id) {
                self.pending.push_back(id);
            }
            if keep && shared.is_none() {
                shared = old.map(Arc::from);
            }
            records.push(Record {
                target,
                change: change.clone(),
                old_value: if keep { shared.clone() } else { None },
            });
            self.queued_bytes += std::mem::size_of::<Record>();
        }
    }
}

impl Document {
    fn note_content_change(&mut self, node: NodeId) {
        let changes = &mut self.mutations.recent_content;
        let next = self.dirty_generation.wrapping_add(1);
        if let Some((generation, last)) = changes.back_mut() && *last == node {
            *generation = next;
            return;
        }
        if changes.len() == 16 {
            changes.pop_front();
        }
        changes.push_back((next, node));
    }

    /// For a removed subtree the recorded target is its former parent.
    /// This hint is bounded and is never used to skip a normal reflow.
    pub fn has_recent_content_change(&self, root: NodeId, since: u64) -> bool {
        for &(generation, node) in self.mutations.recent_content.iter().rev() {
            if generation <= since {
                break;
            }
            let mut current = Some(node);
            while let Some(id) = current {
                if id == root {
                    return true;
                }
                current = self.nodes.get(id.0).and_then(|n| n.parent);
            }
        }
        false
    }

    pub fn end_children(&mut self, target: NodeId) {
        if let Some(batch) = self.mutations.batches.get_mut(&target) {
            batch.depth -= 1;
            if batch.depth == 0 {
                let kids = self.mutations.batches.remove(&target).unwrap().children;
                if !kids.added.is_empty() || !kids.removed.is_empty() {
                    self.mutations
                        .push(&self.nodes, target, Change::ChildList(kids), None);
                }
            }
        }
    }
    pub(crate) fn child_record(&mut self, parent: NodeId, child: NodeId, added: bool) {
        self.note_content_change(parent);
        self.component_connection(parent,child,added);
        if self.mutations.subscriptions.is_empty() {
            return;
        }
        let node = &self.nodes[child.0];
        let mut kids = Children {
            previous: node.prev_sibling,
            next: node.next_sibling,
            ..Default::default()
        };
        if added {
            kids.added.push(child);
        } else {
            kids.removed.push(child);
        }
        self.mutations
            .push(&self.nodes, parent, Change::ChildList(kids), None);
    }
    pub(crate) fn attribute_record(&mut self, target: NodeId, name: &str, removing: bool) {
        if self.mutations.subscriptions.is_empty() {
            return;
        }
        let html_doc = self.is_html_doc(self.nodes[target.0].owner_doc);
        if let Some(el) = self.as_element(target) {
            let html_lower = el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                && html_doc;
            let lookup = if html_lower {
                std::borrow::Cow::Owned(name.to_ascii_lowercase())
            } else {
                std::borrow::Cow::Borrowed(name)
            };
            let idx = el.find_attr_by_qname(&lookup, false);
            let (local_name, namespace, old) = if let Some(i) = idx {
                (
                    el.attr_local_name(i).unwrap_or(&lookup).to_owned(),
                    el.attr_namespace(i).map(str::to_owned),
                    Some(el.attributes[i].1.to_owned()),
                )
            } else {
                if removing {
                    return;
                }
                (lookup.into_owned(), None, None)
            };
            self.mutations.push(
                &self.nodes,
                target,
                Change::Attribute {
                    local_name,
                    namespace,
                },
                old.as_deref(),
            );
        }
    }

    pub(crate) fn attribute_ns_record(
        &mut self,
        target: NodeId,
        namespace: Option<&str>,
        local_name: &str,
        old_value: Option<&str>,
    ) {
        if self.mutations.subscriptions.is_empty() {
            return;
        }
        self.mutations.push(
            &self.nodes,
            target,
            Change::Attribute {
                local_name: local_name.to_owned(),
                namespace: namespace.map(str::to_owned),
            },
            old_value,
        );
    }
    pub fn set_character_data(&mut self, id: NodeId, value: String) {
        if let NodeKind::Text(old) = &self.nodes[id.0].kind && *old != value {
            self.note_content_change(id);
        }
        if let NodeKind::Text(old) | NodeKind::Comment(old) = &self.nodes[id.0].kind {
            self.mutations
                .push(&self.nodes, id, Change::Data, Some(old));
            if let NodeKind::Text(data) | NodeKind::Comment(data) = &mut self.nodes[id.0].kind {
                *data = value;
            }
            self.mark_dirty();
            self.mark_node_mutated(id);
        }
        if matches!(self.nodes[id.0].kind, NodeKind::Text(_))
            && let Some(parent) = self.nodes[id.0].parent
        {
            self.sync_textarea_value(parent);
        }
    }
}
