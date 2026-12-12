//! Arena-allocated live DOM representation (`Document`, `NodeId`, `Node`, `ElementData`)
//! with form control states, `<canvas>` RGBA surfaces, and HTML serialization.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Html,
    Svg,
}

#[derive(Debug, Clone)]
pub struct CanvasSurface {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CanvasSurface {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        Self {
            width: w,
            height: h,
            rgba: vec![0; (w as usize) * (h as usize) * 4],
        }
    }
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub tag_name: String,
    pub qualified_name: String,
    pub namespace: Namespace,
    pub namespace_uri: Option<String>,
    pub attributes: Vec<(String, String)>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub input_value: String,
    pub checked: bool,
    pub default_checked: bool,
    pub dirty_checked: bool,
    pub disabled: bool,
    pub selected: bool,
    pub default_selected: bool,
}

impl ElementData {
    pub fn new(tag_name: &str, namespace: Namespace, attributes: Vec<(String, String)>) -> Self {
        let ns_uri = match namespace {
            Namespace::Html => Some(String::from("http://www.w3.org/1999/xhtml")),
            Namespace::Svg => Some(String::from("http://www.w3.org/2000/svg")),
        };
        Self::new_with_ns(tag_name, namespace, ns_uri, attributes)
    }

    pub fn new_with_ns(
        qualified_name: &str,
        namespace: Namespace,
        namespace_uri: Option<String>,
        attributes: Vec<(String, String)>,
    ) -> Self {
        let local_lower = qualified_name
            .split_once(':')
            .map(|(_, l)| l)
            .unwrap_or(qualified_name)
            .to_ascii_lowercase();
        let mut elem = Self {
            tag_name: local_lower,
            qualified_name: qualified_name.to_owned(),
            namespace,
            namespace_uri,
            attributes: Vec::new(),
            id: None,
            classes: Vec::new(),
            input_value: String::new(),
            checked: false,
            default_checked: false,
            dirty_checked: false,
            disabled: false,
            selected: false,
            default_selected: false,
        };
        elem.attributes = attributes;
        elem.sync_fast_fields(true);
        elem
    }

    pub fn prefix(&self) -> Option<&str> {
        self.qualified_name.split_once(':').map(|(p, _)| p)
    }

    pub fn local_name(&self) -> &str {
        self.qualified_name
            .split_once(':')
            .map(|(_, l)| l)
            .unwrap_or(&self.qualified_name)
    }

    pub fn get_attr(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn has_class(&self, class_name: &str) -> bool {
        self.classes.iter().any(|c| c == class_name)
    }

    pub fn sync_fast_fields(&mut self, update_form_defaults: bool) {
        self.id = self
            .get_attr("id")
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        self.classes = self
            .get_attr("class")
            .map(|c| {
                c.split(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C'))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        self.disabled = self.get_attr("disabled").is_some();
        self.default_checked = self.get_attr("checked").is_some();
        self.default_selected = self.get_attr("selected").is_some();
        if update_form_defaults {
            if let Some(val) = self.get_attr("value") {
                self.input_value = val.to_owned();
            }
            if !self.dirty_checked {
                self.checked = self.default_checked;
            }
            self.selected = self.default_selected;
        }
    }
}

#[derive(Debug, Clone)]
pub enum NodeKind {
    Document,
    DocumentFragment,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    Element(ElementData),
    Text(String),
    Comment(String),
}

pub fn parse_doctype_raw(raw: &str) -> (String, String, String) {
    let s = raw.trim();
    let mut public_id = String::new();
    let mut system_id = String::new();

    // First token is the doctype name (e.g. "HTML" or "html")
    let (name, rest) = if let Some(idx) = s.find(|c: char| c.is_ascii_whitespace()) {
        (s[..idx].to_owned(), s[idx..].trim_start())
    } else {
        (s.to_owned(), "")
    };

    // Extract quoted strings after PUBLIC / SYSTEM
    let mut quoted: Vec<String> = Vec::new();
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            quoted.push(rest[start..i].to_owned());
            if i < bytes.len() {
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    let upper = rest.to_ascii_uppercase();
    if upper.starts_with("PUBLIC") {
        if let Some(p) = quoted.first() {
            public_id = p.clone();
        }
        if let Some(sy) = quoted.get(1) {
            system_id = sy.clone();
        }
    } else if upper.starts_with("SYSTEM") {
        if let Some(sy) = quoted.first() {
            system_id = sy.clone();
        }
    }

    (name, public_id, system_id)
}

#[derive(Debug, Clone)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    pub owner_doc: NodeId,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub canvas_surfaces: HashMap<NodeId, CanvasSurface>,
    pub dirty_generation: u64,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn new() -> Self {
        let root = Node {
            id: NodeId(0),
            kind: NodeKind::Document,
            owner_doc: NodeId(0),
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
        };
        Self {
            nodes: vec![root],
            canvas_surfaces: HashMap::new(),
            dirty_generation: 1,
        }
    }

    #[inline]
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0)
    }

    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(id.0)
    }

    pub fn as_element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes.get(id.0)?.kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    pub fn as_element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes.get_mut(id.0)?.kind {
            NodeKind::Element(el) => Some(el),
            _ => None,
        }
    }

    pub fn alloc_node(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(self.nodes.len());
        let owner_doc = if matches!(kind, NodeKind::Document) {
            id
        } else {
            NodeId(0)
        };
        self.nodes.push(Node {
            id,
            kind,
            owner_doc,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
        });
        self.mark_dirty();
        id
    }

    pub fn set_subtree_owner_doc(&mut self, root: NodeId, owner: NodeId) {
        if !matches!(self.nodes[root.0].kind, NodeKind::Document) {
            self.nodes[root.0].owner_doc = owner;
        }
        for d in self.descendants(root) {
            if !matches!(self.nodes[d.0].kind, NodeKind::Document) {
                self.nodes[d.0].owner_doc = owner;
            }
        }
    }

    pub fn create_element_ns(
        &mut self,
        ns_uri: Option<&str>,
        qualified_name: &str,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        let ns = if ns_uri.is_some_and(|u| u.contains("svg")) {
            Namespace::Svg
        } else {
            Namespace::Html
        };
        let el = ElementData::new_with_ns(qualified_name, ns, ns_uri.map(str::to_owned), attrs);
        let is_canvas = el.tag_name == "canvas";
        let cw = el
            .get_attr("width")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(300);
        let ch = el
            .get_attr("height")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(150);
        let id = self.alloc_node(NodeKind::Element(el));
        if is_canvas {
            self.canvas_surfaces.insert(id, CanvasSurface::new(cw, ch));
        }
        id
    }

    pub fn create_element(
        &mut self,
        tag: &str,
        ns: Namespace,
        attrs: Vec<(String, String)>,
    ) -> NodeId {
        let el = ElementData::new(tag, ns, attrs);
        let is_canvas = el.tag_name == "canvas";
        let cw = el
            .get_attr("width")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(300);
        let ch = el
            .get_attr("height")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(150);
        let id = self.alloc_node(NodeKind::Element(el));
        if is_canvas {
            self.canvas_surfaces.insert(id, CanvasSurface::new(cw, ch));
        }
        id
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Text(text.to_owned()))
    }

    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.alloc_node(NodeKind::Comment(text.to_owned()))
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc_node(NodeKind::DocumentFragment)
    }

    pub fn detach(&mut self, child: NodeId) {
        let Some(node) = self.nodes.get(child.0).cloned() else {
            return;
        };
        let Some(parent_id) = node.parent else {
            return;
        };

        if let Some(prev) = node.prev_sibling {
            self.nodes[prev.0].next_sibling = node.next_sibling;
        } else {
            self.nodes[parent_id.0].first_child = node.next_sibling;
        }

        if let Some(next) = node.next_sibling {
            self.nodes[next.0].prev_sibling = node.prev_sibling;
        } else {
            self.nodes[parent_id.0].last_child = node.prev_sibling;
        }

        self.nodes[child.0].parent = None;
        self.nodes[child.0].prev_sibling = None;
        self.nodes[child.0].next_sibling = None;
        self.mark_dirty();
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || self.ancestors(parent).contains(&child) {
            return;
        }
        // Handle DocumentFragment by moving all fragment children
        if matches!(
            self.nodes.get(child.0).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            let frag_children = self.children(child);
            for fc in frag_children {
                self.append_child(parent, fc);
            }
            return;
        }

        self.detach(child);
        let last = self.nodes[parent.0].last_child;
        self.nodes[child.0].parent = Some(parent);
        self.nodes[child.0].prev_sibling = last;
        self.nodes[child.0].next_sibling = None;

        if let Some(last_id) = last {
            self.nodes[last_id.0].next_sibling = Some(child);
        } else {
            self.nodes[parent.0].first_child = Some(child);
        }
        self.nodes[parent.0].last_child = Some(child);
        self.mark_dirty();
    }

    pub fn insert_before(&mut self, parent: NodeId, new_child: NodeId, ref_child: Option<NodeId>) {
        if parent == new_child || self.ancestors(parent).contains(&new_child) {
            return;
        }
        let Some(ref_id) = ref_child else {
            self.append_child(parent, new_child);
            return;
        };
        if new_child == ref_id {
            return;
        }
        if self.nodes.get(ref_id.0).and_then(|n| n.parent) != Some(parent) {
            self.append_child(parent, new_child);
            return;
        }
        if matches!(
            self.nodes.get(new_child.0).map(|n| &n.kind),
            Some(NodeKind::DocumentFragment)
        ) {
            for fc in self.children(new_child) {
                self.insert_before(parent, fc, Some(ref_id));
            }
            return;
        }

        self.detach(new_child);
        let prev = self.nodes[ref_id.0].prev_sibling;
        self.nodes[new_child.0].parent = Some(parent);
        self.nodes[new_child.0].prev_sibling = prev;
        self.nodes[new_child.0].next_sibling = Some(ref_id);
        self.nodes[ref_id.0].prev_sibling = Some(new_child);

        if let Some(prev_id) = prev {
            self.nodes[prev_id.0].next_sibling = Some(new_child);
        } else {
            self.nodes[parent.0].first_child = Some(new_child);
        }
        self.mark_dirty();
    }

    pub fn clear_children(&mut self, parent: NodeId) {
        let kids = self.children(parent);
        for k in kids {
            self.detach(k);
        }
    }

    pub fn children(&self, parent: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.nodes.get(parent.0).and_then(|n| n.first_child);
        while let Some(id) = cur {
            out.push(id);
            cur = self.nodes[id.0].next_sibling;
        }
        out
    }

    pub fn element_children(&self, parent: NodeId) -> Vec<NodeId> {
        self.children(parent)
            .into_iter()
            .filter(|&id| self.as_element(id).is_some())
            .collect()
    }

    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        if let Some(first) = self.nodes.get(root.0).and_then(|n| n.first_child) {
            stack.push(first);
        }
        while let Some(id) = stack.pop() {
            out.push(id);
            if let Some(next) = self.nodes[id.0].next_sibling {
                stack.push(next);
            }
            if let Some(child) = self.nodes[id.0].first_child {
                stack.push(child);
            }
        }
        out
    }

    pub fn base_href(&self) -> Option<String> {
        let head = self.head()?;
        for cid in self.element_children(head) {
            if let Some(el) = self.as_element(cid)
                && el.tag_name == "base"
                && let Some(h) = el.get_attr("href").map(str::trim).filter(|s| !s.is_empty())
            {
                return Some(h.to_owned());
            }
        }
        None
    }

    pub fn ancestors(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.nodes.get(node.0).and_then(|n| n.parent);
        while let Some(p) = cur {
            out.push(p);
            cur = self.nodes[p.0].parent;
        }
        out
    }

    pub fn document_element(&self) -> Option<NodeId> {
        self.element_children(self.root())
            .into_iter()
            .find(|&id| self.as_element(id).map(|e| e.tag_name.as_str()) == Some("html"))
            .or_else(|| self.element_children(self.root()).into_iter().next())
    }

    pub fn head(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.element_children(html)
            .into_iter()
            .find(|&id| self.as_element(id).map(|e| e.tag_name.as_str()) == Some("head"))
    }

    pub fn body(&self) -> Option<NodeId> {
        let html = self.document_element()?;
        self.element_children(html)
            .into_iter()
            .find(|&id| self.as_element(id).map(|e| e.tag_name.as_str()) == Some("body"))
    }

    pub fn title(&self) -> Option<String> {
        for id in self.descendants(self.root()) {
            if let Some(el) = self.as_element(id) {
                if el.tag_name == "title" {
                    let t = self.text_content(id).trim().to_owned();
                    if !t.is_empty() {
                        return Some(t);
                    }
                }
            }
        }
        None
    }

    pub fn set_title(&mut self, new_title: &str) {
        for id in self.descendants(self.root()) {
            if self.as_element(id).map(|e| e.tag_name.as_str()) == Some("title") {
                self.set_text_content(id, new_title);
                return;
            }
        }
        if let Some(head) = self.head() {
            let title_el = self.create_element("title", Namespace::Html, Vec::new());
            let txt = self.create_text(new_title);
            self.append_child(title_el, txt);
            self.append_child(head, title_el);
        }
    }

    pub fn get_element_by_id(&self, target_id: &str) -> Option<NodeId> {
        if target_id.is_empty() {
            return None;
        }
        for id in self.descendants(self.root()) {
            if let Some(el) = self.as_element(id) {
                if el.id.as_deref() == Some(target_id) {
                    return Some(id);
                }
            }
        }
        None
    }

    pub fn get_elements_by_tag_name(&self, root: NodeId, tag: &str) -> Vec<NodeId> {
        let lower = tag.to_ascii_lowercase();
        let all = lower == "*";
        self.descendants(root)
            .into_iter()
            .filter(|&id| {
                self.as_element(id)
                    .map(|el| all || el.tag_name == lower)
                    .unwrap_or(false)
            })
            .collect()
    }

    pub fn get_elements_by_class_name(&self, root: NodeId, classes_str: &str) -> Vec<NodeId> {
        let wanted: Vec<&str> = classes_str.split_whitespace().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        self.descendants(root)
            .into_iter()
            .filter(|&id| {
                self.as_element(id)
                    .map(|el| wanted.iter().all(|w| el.has_class(w)))
                    .unwrap_or(false)
            })
            .collect()
    }

    pub fn get_attribute(&self, node: NodeId, name: &str) -> Option<String> {
        self.as_element(node)?.get_attr(name).map(str::to_owned)
    }

    pub fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) {
        let mut resize_canvas: Option<(u32, u32)> = None;
        if let Some(el) = self.as_element_mut(node) {
            if let Some(pair) = el
                .attributes
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
            {
                pair.1 = value.to_owned();
            } else {
                el.attributes.push((name.to_owned(), value.to_owned()));
            }
            let update_val = name.eq_ignore_ascii_case("value") || name.eq_ignore_ascii_case("checked");
            el.sync_fast_fields(update_val);

            if el.tag_name == "canvas"
                && (name.eq_ignore_ascii_case("width") || name.eq_ignore_ascii_case("height"))
            {
                let cw = el
                    .get_attr("width")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(300);
                let ch = el
                    .get_attr("height")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(150);
                resize_canvas = Some((cw, ch));
            }
        }
        if let Some((cw, ch)) = resize_canvas {
            self.canvas_surfaces.insert(node, CanvasSurface::new(cw, ch));
        }
        self.mark_dirty();
    }

    pub fn remove_attribute(&mut self, node: NodeId, name: &str) {
        if let Some(el) = self.as_element_mut(node) {
            el.attributes.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
            el.sync_fast_fields(false);
        }
        self.mark_dirty();
    }

    pub fn text_content(&self, node: NodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![node];
        while let Some(id) = stack.pop() {
            let Some(n) = self.nodes.get(id.0) else {
                continue;
            };
            match &n.kind {
                NodeKind::Text(t) => out.push_str(t),
                NodeKind::Element(_) | NodeKind::Document | NodeKind::DocumentFragment => {
                    // Push children in reverse so pop order is document order
                    let mut kids = Vec::new();
                    let mut cur = n.first_child;
                    while let Some(c) = cur {
                        kids.push(c);
                        cur = self.nodes[c.0].next_sibling;
                    }
                    for k in kids.into_iter().rev() {
                        stack.push(k);
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        self.clear_children(node);
        if !text.is_empty() {
            let tid = self.create_text(text);
            self.append_child(node, tid);
        }
        if let Some(el) = self.as_element_mut(node) {
            if el.tag_name == "textarea" {
                el.input_value = text.to_owned();
            }
        }
        self.mark_dirty();
    }

    pub fn inner_html(&self, node: NodeId) -> String {
        let mut out = String::new();
        for c in self.children(node) {
            self.serialize_node(c, &mut out);
        }
        out
    }

    pub fn outer_html(&self, node: NodeId) -> String {
        let mut out = String::new();
        self.serialize_node(node, &mut out);
        out
    }

    pub fn set_inner_html(&mut self, node: NodeId, html: &str) {
        let ns = self
            .as_element(node)
            .map(|e| e.namespace)
            .unwrap_or(Namespace::Html);
        self.clear_children(node);
        let parsed = crate::parser::parse_fragment(html, ns);
        for root_child in parsed.children(parsed.root()) {
            let imported = self.import_subtree(&parsed, root_child);
            self.append_child(node, imported);
        }
        self.mark_dirty();
    }

    pub fn import_subtree(&mut self, other: &Document, other_id: NodeId) -> NodeId {
        let node = &other.nodes[other_id.0];
        let new_id = match &node.kind {
            NodeKind::Element(el) => {
                let id = self.create_element_ns(
                    el.namespace_uri.as_deref(),
                    &el.qualified_name,
                    el.attributes.clone(),
                );
                if let Some(dst) = self.as_element_mut(id) {
                    dst.checked = el.checked;
                    dst.dirty_checked = el.dirty_checked;
                    dst.default_checked = el.default_checked;
                    dst.selected = el.selected;
                    dst.default_selected = el.default_selected;
                    dst.input_value = el.input_value.clone();
                }
                id
            }
            NodeKind::Text(t) => self.create_text(t),
            NodeKind::Comment(c) => self.create_comment(c),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => self.alloc_node(NodeKind::Doctype {
                name: name.clone(),
                public_id: public_id.clone(),
                system_id: system_id.clone(),
            }),
            NodeKind::Document | NodeKind::DocumentFragment => self.create_fragment(),
        };
        for c in other.children(other_id) {
            let ic = self.import_subtree(other, c);
            self.append_child(new_id, ic);
        }
        new_id
    }

    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        let owner = self.nodes[id.0].owner_doc;
        let kind = self.nodes[id.0].kind.clone();
        let new_id = match kind {
            NodeKind::Element(el) => {
                let nid = self.create_element_ns(
                    el.namespace_uri.as_deref(),
                    &el.qualified_name,
                    el.attributes,
                );
                if let Some(dst) = self.as_element_mut(nid) {
                    dst.checked = el.checked;
                    dst.dirty_checked = el.dirty_checked;
                    dst.default_checked = el.default_checked;
                    dst.selected = el.selected;
                    dst.default_selected = el.default_selected;
                    dst.input_value = el.input_value;
                }
                nid
            }
            NodeKind::Text(t) => self.create_text(&t),
            NodeKind::Comment(c) => self.create_comment(&c),
            NodeKind::Doctype {
                name,
                public_id,
                system_id,
            } => self.alloc_node(NodeKind::Doctype {
                name,
                public_id,
                system_id,
            }),
            NodeKind::Document | NodeKind::DocumentFragment => self.create_fragment(),
        };
        self.nodes[new_id.0].owner_doc = owner;
        if deep {
            let kids = self.children(id);
            for k in kids {
                let ck = self.clone_node(k, true);
                self.append_child(new_id, ck);
            }
        }
        new_id
    }

    fn serialize_node(&self, node: NodeId, out: &mut String) {
        self.serialize_node_depth(node, out, 0);
    }

    fn serialize_node_depth(&self, node: NodeId, out: &mut String, depth: usize) {
        if depth > 512 {
            return;
        }
        let Some(n) = self.nodes.get(node.0) else {
            return;
        };
        match &n.kind {
            NodeKind::Document | NodeKind::DocumentFragment => {
                for c in self.children(node) {
                    self.serialize_node_depth(c, out, depth + 1);
                }
            }
            NodeKind::Doctype { name, .. } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeKind::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeKind::Text(t) => {
                for ch in t.chars() {
                    match ch {
                        '&' => out.push_str("&amp;"),
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        _ => out.push(ch),
                    }
                }
            }
            NodeKind::Element(el) => {
                out.push('<');
                out.push_str(&el.tag_name);
                for (k, v) in &el.attributes {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    for ch in v.chars() {
                        match ch {
                            '&' => out.push_str("&amp;"),
                            '"' => out.push_str("&quot;"),
                            _ => out.push(ch),
                        }
                    }
                    out.push('"');
                }
                if el.namespace == Namespace::Html && is_void_element(&el.tag_name) {
                    out.push('>');
                    return;
                }
                out.push('>');
                if matches!(el.tag_name.as_str(), "script" | "style") {
                    out.push_str(&self.text_content(node));
                } else {
                    for c in self.children(node) {
                        self.serialize_node_depth(c, out, depth + 1);
                    }
                }
                out.push_str("</");
                out.push_str(&el.tag_name);
                out.push('>');
            }
        }
    }
}

pub fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
