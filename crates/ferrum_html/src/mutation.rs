//! DOM mutation records. The arena has no JS dependency. Only interested
//! observers receive records and the VM schedules delivery at a checkpoint.
use crate::dom::{Document, Node, NodeId, NodeKind};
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
    Attribute(String),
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
    fn push(&mut self, nodes: &[Node], target: NodeId, change: Change, old: Option<&str>) {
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
                Change::Attribute(name)
                    if opts.attributes
                        && opts
                            .filter
                            .as_ref()
                            .is_none_or(|names| names.contains(name)) =>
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
            Change::Attribute(s) => s.len(),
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
        if let Some(el) = self.as_element(target) {
            let old = el.get_attr(name);
            if removing && old.is_none() {
                return;
            }
            let name = if el.namespace == crate::Namespace::Html {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            let old = old.map(str::to_owned);
            self.mutations
                .push(&self.nodes, target, Change::Attribute(name), old.as_deref());
        }
    }
    pub fn set_character_data(&mut self, id: NodeId, value: String) {
        if let NodeKind::Text(old) | NodeKind::Comment(old) = &self.nodes[id.0].kind {
            self.mutations
                .push(&self.nodes, id, Change::Data, Some(old));
            if let NodeKind::Text(data) | NodeKind::Comment(data) = &mut self.nodes[id.0].kind {
                *data = value;
            }
            self.mark_dirty();
        }
    }
}
