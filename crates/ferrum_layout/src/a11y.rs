//! Accessibility tree (`A11yTree`) builder implementing HTML-AAM implicit ARIA
//! roles, explicit `role` overrides, W3C AccName 1.2 accessible name computation
//! (with cycle protection), semantic states, and `LayoutTree` bounding rects.
//!
//! Exports a flat, platform-neutral [`ferrum_platform::uia::UiaSnapshot`] for
//! native screen readers (Windows UI Automation).

use crate::{LayoutTree, Rect};
use ferrum_html::{Document, ElementData, NodeId, NodeKind};
use ferrum_platform::uia::{UiaNode, UiaRole, UiaSnapshot};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckedState {
    False,
    True,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yRole {
    Document,
    Banner,
    Navigation,
    Main,
    Complementary,
    ContentInfo,
    Region,
    Search,
    Form,
    Heading,
    Paragraph,
    Link,
    Button,
    CheckBox,
    Radio,
    TextBox,
    SearchBox,
    ComboBox,
    ListBox,
    Option,
    List,
    ListItem,
    Table,
    Row,
    Cell,
    ColumnHeader,
    RowHeader,
    Image,
    Figure,
    Dialog,
    AlertDialog,
    Alert,
    Status,
    ProgressBar,
    Slider,
    Meter,
    Separator,
    Menu,
    MenuItem,
    TabList,
    Tab,
    TabPanel,
    Tree,
    TreeItem,
    Group,
    Toolbar,
    Article,
    Generic,
    Text,
}

impl A11yRole {
    pub fn from_aria_token(token: &str) -> Option<Self> {
        match token.to_ascii_lowercase().as_str() {
            "document" => Some(Self::Document),
            "banner" => Some(Self::Banner),
            "navigation" => Some(Self::Navigation),
            "main" => Some(Self::Main),
            "complementary" => Some(Self::Complementary),
            "contentinfo" => Some(Self::ContentInfo),
            "region" => Some(Self::Region),
            "search" => Some(Self::Search),
            "form" => Some(Self::Form),
            "heading" => Some(Self::Heading),
            "paragraph" => Some(Self::Paragraph),
            "link" => Some(Self::Link),
            "button" => Some(Self::Button),
            "checkbox" => Some(Self::CheckBox),
            "radio" => Some(Self::Radio),
            "textbox" => Some(Self::TextBox),
            "searchbox" => Some(Self::SearchBox),
            "combobox" => Some(Self::ComboBox),
            "listbox" => Some(Self::ListBox),
            "option" => Some(Self::Option),
            "list" => Some(Self::List),
            "listitem" => Some(Self::ListItem),
            "table" | "grid" | "treegrid" => Some(Self::Table),
            "row" => Some(Self::Row),
            "cell" | "gridcell" => Some(Self::Cell),
            "columnheader" => Some(Self::ColumnHeader),
            "rowheader" => Some(Self::RowHeader),
            "img" | "image" => Some(Self::Image),
            "figure" => Some(Self::Figure),
            "dialog" => Some(Self::Dialog),
            "alertdialog" => Some(Self::AlertDialog),
            "alert" => Some(Self::Alert),
            "status" | "log" | "timer" => Some(Self::Status),
            "progressbar" => Some(Self::ProgressBar),
            "slider" => Some(Self::Slider),
            "meter" => Some(Self::Meter),
            "separator" => Some(Self::Separator),
            "menu" | "menubar" => Some(Self::Menu),
            "menuitem" | "menuitemcheckbox" | "menuitemradio" => Some(Self::MenuItem),
            "tablist" => Some(Self::TabList),
            "tab" => Some(Self::Tab),
            "tabpanel" => Some(Self::TabPanel),
            "tree" => Some(Self::Tree),
            "treeitem" => Some(Self::TreeItem),
            "group" | "radiogroup" => Some(Self::Group),
            "toolbar" => Some(Self::Toolbar),
            "article" => Some(Self::Article),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    pub fn supports_name_from_content(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::Link
                | Self::Heading
                | Self::Option
                | Self::Tab
                | Self::MenuItem
                | Self::ListItem
                | Self::Cell
                | Self::ColumnHeader
                | Self::RowHeader
                | Self::CheckBox
                | Self::Radio
                | Self::TreeItem
        )
    }

    pub fn is_focusable_by_role(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::Link
                | Self::TextBox
                | Self::SearchBox
                | Self::CheckBox
                | Self::Radio
                | Self::ComboBox
                | Self::ListBox
                | Self::Option
                | Self::Slider
                | Self::Tab
                | Self::MenuItem
                | Self::TreeItem
        )
    }

    pub const fn to_uia(self) -> UiaRole {
        match self {
            Self::Document => UiaRole::Document,
            Self::Banner => UiaRole::Banner,
            Self::Navigation => UiaRole::Navigation,
            Self::Main => UiaRole::Main,
            Self::Complementary => UiaRole::Complementary,
            Self::ContentInfo => UiaRole::ContentInfo,
            Self::Region => UiaRole::Region,
            Self::Search => UiaRole::Search,
            Self::Form => UiaRole::Form,
            Self::Heading => UiaRole::Heading,
            Self::Paragraph => UiaRole::Paragraph,
            Self::Link => UiaRole::Link,
            Self::Button => UiaRole::Button,
            Self::CheckBox => UiaRole::CheckBox,
            Self::Radio => UiaRole::Radio,
            Self::TextBox => UiaRole::TextBox,
            Self::SearchBox => UiaRole::SearchBox,
            Self::ComboBox => UiaRole::ComboBox,
            Self::ListBox => UiaRole::ListBox,
            Self::Option => UiaRole::Option,
            Self::List => UiaRole::List,
            Self::ListItem => UiaRole::ListItem,
            Self::Table => UiaRole::Table,
            Self::Row => UiaRole::Row,
            Self::Cell => UiaRole::Cell,
            Self::ColumnHeader => UiaRole::ColumnHeader,
            Self::RowHeader => UiaRole::RowHeader,
            Self::Image => UiaRole::Image,
            Self::Figure | Self::Group | Self::Generic => UiaRole::Group,
            Self::Dialog | Self::AlertDialog => UiaRole::Dialog,
            Self::Alert => UiaRole::Alert,
            Self::Status => UiaRole::Status,
            Self::ProgressBar => UiaRole::ProgressBar,
            Self::Slider => UiaRole::Slider,
            Self::Meter => UiaRole::Meter,
            Self::Separator => UiaRole::Separator,
            Self::Menu => UiaRole::Menu,
            Self::MenuItem => UiaRole::MenuItem,
            Self::TabList => UiaRole::TabList,
            Self::Tab => UiaRole::Tab,
            Self::TabPanel => UiaRole::TabPanel,
            Self::Tree => UiaRole::Tree,
            Self::TreeItem => UiaRole::TreeItem,
            Self::Toolbar => UiaRole::Toolbar,
            Self::Article => UiaRole::Article,
            Self::Text => UiaRole::Text,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct A11yStates {
    pub expanded: Option<bool>,
    pub checked: Option<CheckedState>,
    pub disabled: bool,
    pub selected: Option<bool>,
    pub focused: bool,
    pub invalid: bool,
    pub required: bool,
    pub readonly: bool,
    pub hidden: bool,
    pub modal: bool,
    pub pressed: Option<bool>,
    pub multiselectable: bool,
}

#[derive(Debug, Clone)]
pub struct A11yNode {
    pub id: u32,
    pub dom_node: NodeId,
    pub role: A11yRole,
    pub name: String,
    pub description: String,
    pub value: String,
    pub heading_level: u8,
    pub bounds: Rect,
    pub states: A11yStates,
    pub parent: Option<u32>,
    pub children: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct A11yTree {
    pub nodes: Vec<A11yNode>,
    pub root: u32,
    pub dom_to_a11y: HashMap<NodeId, u32>,
}

impl A11yTree {
    pub fn node(&self, id: u32) -> Option<&A11yNode> {
        self.nodes.get(id as usize)
    }

    pub fn node_for_dom(&self, dom_id: NodeId) -> Option<&A11yNode> {
        let &aid = self.dom_to_a11y.get(&dom_id)?;
        self.nodes.get(aid as usize)
    }

    /// Exports a platform-neutral UI Automation snapshot shifted by viewport offset.
    pub fn to_uia_snapshot(
        &self,
        viewport_origin: (f32, f32),
        scroll: (f32, f32),
        zoom: f32,
        generation: u64,
    ) -> UiaSnapshot {
        let mut focused = None;
        let nodes = self
            .nodes
            .iter()
            .map(|n| {
                if n.states.focused {
                    focused = Some(n.id);
                }
                let bx = viewport_origin.0 + (n.bounds.x - scroll.0) * zoom;
                let by = viewport_origin.1 + (n.bounds.y - scroll.1) * zoom;
                let bw = n.bounds.width * zoom;
                let bh = n.bounds.height * zoom;
                UiaNode {
                    id: n.id,
                    role: n.role.to_uia(),
                    name: n.name.clone(),
                    description: n.description.clone(),
                    value: n.value.clone(),
                    heading_level: n.heading_level,
                    bounds: (bx, by, bw, bh),
                    disabled: n.states.disabled,
                    focused: n.states.focused,
                    focusable: n.role.is_focusable_by_role() && !n.states.disabled,
                    required: n.states.required,
                    readonly: n.states.readonly,
                    hidden: n.states.hidden,
                    is_dialog: matches!(n.role, A11yRole::Dialog | A11yRole::AlertDialog),
                    parent: n.parent,
                    children: n.children.clone(),
                }
            })
            .collect();
        UiaSnapshot {
            nodes,
            root: self.root,
            focused,
            generation,
        }
    }
}

/// Builds a semantic accessibility tree from a live `Document` and its `LayoutTree`.
pub fn build_a11y_tree(doc: &Document, layout: &LayoutTree, focused: Option<NodeId>) -> A11yTree {
    let mut builder = Builder {
        doc,
        layout,
        focused,
        nodes: Vec::new(),
        dom_to_a11y: HashMap::new(),
        labels_by_for: collect_labels_by_for(doc),
    };
    let doc_root = doc.root();
    let root_title = find_document_title(doc, doc_root);
    let root_bounds = Rect {
        x: 0.0,
        y: 0.0,
        width: layout.viewport_width,
        height: layout.content_height.max(layout.viewport_height),
    };
    let root_id = builder.push_node(A11yNode {
        id: 0,
        dom_node: doc_root,
        role: A11yRole::Document,
        name: root_title,
        description: String::new(),
        value: String::new(),
        heading_level: 0,
        bounds: root_bounds,
        states: A11yStates::default(),
        parent: None,
        children: Vec::new(),
    });
    builder.dom_to_a11y.insert(doc_root, root_id);
    for child in doc.children(doc_root) {
        builder.visit(child, root_id, false, false);
    }
    A11yTree {
        nodes: builder.nodes,
        root: root_id,
        dom_to_a11y: builder.dom_to_a11y,
    }
}

struct Builder<'a> {
    doc: &'a Document,
    layout: &'a LayoutTree,
    focused: Option<NodeId>,
    nodes: Vec<A11yNode>,
    dom_to_a11y: HashMap<NodeId, u32>,
    labels_by_for: HashMap<String, Vec<NodeId>>,
}

impl<'a> Builder<'a> {
    fn push_node(&mut self, mut node: A11yNode) -> u32 {
        let id = self.nodes.len() as u32;
        node.id = id;
        self.nodes.push(node);
        id
    }

    fn visit(&mut self, dom_id: NodeId, parent_a11y: u32, in_sectioning: bool, ancestor_hidden: bool) {
        let kind = &self.doc.nodes[dom_id.0].kind;
        match kind {
            NodeKind::Text(text) => {
                if ancestor_hidden {
                    return;
                }
                let trimmed = collapse_ws(text);
                if trimmed.is_empty() {
                    return;
                }
                let bounds = self.layout.node_bounds.get(&dom_id).copied().unwrap_or_default();
                let tid = self.push_node(A11yNode {
                    id: 0,
                    dom_node: dom_id,
                    role: A11yRole::Text,
                    name: trimmed,
                    description: String::new(),
                    value: String::new(),
                    heading_level: 0,
                    bounds,
                    states: A11yStates::default(),
                    parent: Some(parent_a11y),
                    children: Vec::new(),
                });
                self.nodes[parent_a11y as usize].children.push(tid);
                self.dom_to_a11y.insert(dom_id, tid);
            }
            NodeKind::Element(el) => {
                // ElementData is an Arc wrapper: cloning is O(1) and releases the
                // immutable borrow on `self.doc` before recursing into `&mut self`.
                let el = el.clone();
                if matches!(
                    el.tag_name.as_str(),
                    "head" | "script" | "style" | "meta" | "link" | "title" | "noscript" | "template"
                ) {
                    return;
                }
                let hidden = ancestor_hidden || is_element_hidden(&el);
                if hidden && self.focused != Some(dom_id) {
                    return;
                }

                // Explicit `role="presentation"` or `role="none"` suppresses this node's
                // semantic wrapper while preserving accessible descendants.
                let explicit_role = el.get_attr("role").and_then(|raw| {
                    raw.split_ascii_whitespace().find_map(|tok| {
                        let lower = tok.to_ascii_lowercase();
                        if lower == "presentation" || lower == "none" {
                            Some(None)
                        } else {
                            A11yRole::from_aria_token(&lower).map(Some)
                        }
                    })
                });
                let is_presentational = matches!(explicit_role, Some(None));
                let next_sectioning = in_sectioning
                    || matches!(el.tag_name.as_str(), "article" | "aside" | "main" | "nav" | "section");

                if is_presentational {
                    for child in self.doc.children(dom_id) {
                        self.visit(child, parent_a11y, next_sectioning, hidden);
                    }
                    return;
                }

                let mut role = explicit_role
                    .flatten()
                    .unwrap_or_else(|| implicit_role(&el, in_sectioning));
                let heading_level = heading_level_for(&el, role);
                let mut visited = HashSet::new();
                let name = self.compute_acc_name(dom_id, &el, role, &mut visited, true);
                if role == A11yRole::Region && name.is_empty() && explicit_role.is_none() {
                    role = A11yRole::Generic;
                }

                let description = self.compute_acc_description(&el);
                let value = compute_value(&el, role);
                let states = self.compute_states(dom_id, &el, role, hidden);
                let bounds = self.layout.node_bounds.get(&dom_id).copied().unwrap_or_default();

                // Skip pure unlabelled layout wrappers (`<div>`/`<span>`) unless focused or carrying ARIA.
                let is_transparent_wrapper = matches!(role, A11yRole::Generic)
                    && name.is_empty()
                    && !states.focused
                    && !states.invalid
                    && el.get_attr("tabindex").is_none();

                if is_transparent_wrapper {
                    for child in self.doc.children(dom_id) {
                        self.visit(child, parent_a11y, next_sectioning, hidden);
                    }
                    return;
                }

                let aid = self.push_node(A11yNode {
                    id: 0,
                    dom_node: dom_id,
                    role,
                    name,
                    description,
                    value,
                    heading_level,
                    bounds,
                    states,
                    parent: Some(parent_a11y),
                    children: Vec::new(),
                });
                self.nodes[parent_a11y as usize].children.push(aid);
                self.dom_to_a11y.insert(dom_id, aid);

                // For images, inputs, and selects we do not expose raw child DOM as text noise
                // unless an editable host needs children.
                let skip_children = matches!(
                    el.tag_name.as_str(),
                    "img" | "input" | "textarea" | "option" | "svg"
                );
                if !skip_children {
                    for child in self.doc.children(dom_id) {
                        self.visit(child, aid, next_sectioning, hidden);
                    }
                }
            }
            NodeKind::Document | NodeKind::DocumentFragment => {
                for child in self.doc.children(dom_id) {
                    self.visit(child, parent_a11y, in_sectioning, ancestor_hidden);
                }
            }
            NodeKind::Doctype(_) | NodeKind::Comment(_) => {}
        }
    }

    /// W3C AccName 1.2 accessible name computation with cycle protection.
    fn compute_acc_name(
        &self,
        dom_id: NodeId,
        el: &ElementData,
        role: A11yRole,
        visited: &mut HashSet<NodeId>,
        allow_labelledby: bool,
    ) -> String {
        if !visited.insert(dom_id) {
            return String::new();
        }
        // Step 2B: `aria-labelledby` (references even hidden elements).
        if allow_labelledby && let Some(ids) = el.get_attr("aria-labelledby") {
            let mut parts = Vec::new();
            for token in ids.split_ascii_whitespace() {
                if let Some(target) = self.doc.get_element_by_id(token) {
                    let s = self.name_from_subtree(target, visited);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
            }
            if !parts.is_empty() {
                return collapse_ws(&parts.join(" "));
            }
        }
        // Step 2C: `aria-label`.
        if let Some(label) = el.get_attr("aria-label") {
            let clean = collapse_ws(label);
            if !clean.is_empty() {
                return clean;
            }
        }
        // Step 2D: Native host language labeling.
        if let Some(native) = self.native_label(dom_id, el, visited) {
            return native;
        }
        // Step 2F: Name from content (buttons, links, headings, etc.).
        if role.supports_name_from_content() {
            let text = self.name_from_children(dom_id, visited);
            if !text.is_empty() {
                return text;
            }
        }
        // Placeholder fallback for text controls.
        if matches!(el.tag_name.as_str(), "input" | "textarea")
            && let Some(ph) = el.get_attr("placeholder")
        {
            let clean = collapse_ws(ph);
            if !clean.is_empty() {
                return clean;
            }
        }
        // Step 2I: `title` tooltip attribute fallback.
        if let Some(title) = el.get_attr("title") {
            let clean = collapse_ws(title);
            if !clean.is_empty() {
                return clean;
            }
        }
        String::new()
    }

    fn native_label(
        &self,
        dom_id: NodeId,
        el: &ElementData,
        visited: &mut HashSet<NodeId>,
    ) -> Option<String> {
        match el.tag_name.as_str() {
            "img" | "area" => {
                return el
                    .get_attr("alt")
                    .map(collapse_ws)
                    .filter(|s| !s.is_empty());
            }
            "input" => {
                let ty = el
                    .get_attr("type")
                    .unwrap_or("text")
                    .to_ascii_lowercase();
                if ty == "image" {
                    if let Some(alt) = el.get_attr("alt").map(collapse_ws).filter(|s| !s.is_empty())
                    {
                        return Some(alt);
                    }
                }
                if matches!(ty.as_str(), "submit" | "reset" | "button") {
                    if let Some(val) = el.get_attr("value").map(collapse_ws).filter(|s| !s.is_empty())
                    {
                        return Some(val);
                    }
                    return Some(match ty.as_str() {
                        "submit" => "Submit".to_owned(),
                        "reset" => "Reset".to_owned(),
                        _ => String::new(),
                    })
                    .filter(|s| !s.is_empty());
                }
                if let Some(lbl) = self.associated_label_text(dom_id, el, visited) {
                    return Some(lbl);
                }
            }
            "select" | "textarea" | "meter" | "progress" | "output" => {
                if let Some(lbl) = self.associated_label_text(dom_id, el, visited) {
                    return Some(lbl);
                }
            }
            "table" => {
                for child in self.doc.children(dom_id) {
                    if self
                        .doc
                        .as_element(child)
                        .is_some_and(|c| c.tag_name == "caption")
                    {
                        let s = self.name_from_subtree(child, visited);
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
            "figure" => {
                for child in self.doc.children(dom_id) {
                    if self
                        .doc
                        .as_element(child)
                        .is_some_and(|c| c.tag_name == "figcaption")
                    {
                        let s = self.name_from_subtree(child, visited);
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
            "fieldset" => {
                for child in self.doc.children(dom_id) {
                    if self
                        .doc
                        .as_element(child)
                        .is_some_and(|c| c.tag_name == "legend")
                    {
                        let s = self.name_from_subtree(child, visited);
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }

    fn associated_label_text(
        &self,
        dom_id: NodeId,
        el: &ElementData,
        visited: &mut HashSet<NodeId>,
    ) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(id) = el.id.as_deref()
            && let Some(labels) = self.labels_by_for.get(id)
        {
            for &lid in labels {
                let s = self.name_from_subtree(lid, visited);
                if !s.is_empty() {
                    parts.push(s);
                }
            }
        }
        if parts.is_empty() {
            let mut cur = self.doc.nodes[dom_id.0].parent;
            while let Some(pid) = cur {
                if self
                    .doc
                    .as_element(pid)
                    .is_some_and(|p| p.tag_name == "label")
                {
                    let s = self.name_from_subtree(pid, visited);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                    break;
                }
                cur = self.doc.nodes[pid.0].parent;
            }
        }
        (!parts.is_empty()).then(|| collapse_ws(&parts.join(" ")))
    }

    fn name_from_subtree(&self, node_id: NodeId, visited: &mut HashSet<NodeId>) -> String {
        if !visited.insert(node_id) {
            return String::new();
        }
        match &self.doc.nodes[node_id.0].kind {
            NodeKind::Text(t) => collapse_ws(t),
            NodeKind::Element(el) => {
                if matches!(el.tag_name.as_str(), "script" | "style" | "template") {
                    return String::new();
                }
                if let Some(label) = el.get_attr("aria-label") {
                    let clean = collapse_ws(label);
                    if !clean.is_empty() {
                        return clean;
                    }
                }
                if el.tag_name == "img"
                    && let Some(alt) = el.get_attr("alt")
                {
                    return collapse_ws(alt);
                }
                if el.tag_name == "input"
                    && !matches!(el.get_attr("type"), Some("hidden" | "checkbox" | "radio"))
                {
                    return collapse_ws(&el.input_value);
                }
                self.name_from_children(node_id, visited)
            }
            _ => String::new(),
        }
    }

    fn name_from_children(&self, node_id: NodeId, visited: &mut HashSet<NodeId>) -> String {
        let mut parts = Vec::new();
        for child in self.doc.children(node_id) {
            let s = self.name_from_subtree(child, visited);
            if !s.is_empty() {
                parts.push(s);
            }
        }
        collapse_ws(&parts.join(" "))
    }

    fn compute_acc_description(&self, el: &ElementData) -> String {
        if let Some(ids) = el.get_attr("aria-describedby") {
            let mut visited = HashSet::new();
            let mut parts = Vec::new();
            for token in ids.split_ascii_whitespace() {
                if let Some(target) = self.doc.get_element_by_id(token) {
                    let s = self.name_from_subtree(target, &mut visited);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
            }
            if !parts.is_empty() {
                return collapse_ws(&parts.join(" "));
            }
        }
        if let Some(desc) = el.get_attr("aria-description") {
            return collapse_ws(desc);
        }
        String::new()
    }

    fn compute_states(
        &self,
        dom_id: NodeId,
        el: &ElementData,
        role: A11yRole,
        hidden: bool,
    ) -> A11yStates {
        let expanded = parse_aria_bool(el.get_attr("aria-expanded")).or_else(|| {
            if el.tag_name == "details" {
                Some(el.get_attr("open").is_some())
            } else {
                None
            }
        });
        let checked = match el.get_attr("aria-checked") {
            Some("true") => Some(CheckedState::True),
            Some("false") => Some(CheckedState::False),
            Some("mixed") => Some(CheckedState::Mixed),
            _ if matches!(role, A11yRole::CheckBox | A11yRole::Radio)
                && el.tag_name == "input" =>
            {
                if el.indeterminate {
                    Some(CheckedState::Mixed)
                } else if el.checked {
                    Some(CheckedState::True)
                } else {
                    Some(CheckedState::False)
                }
            }
            _ => None,
        };
        let disabled = el.disabled
            || el.get_attr("disabled").is_some()
            || el.get_attr("aria-disabled").is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || self.has_disabled_fieldset_ancestor(dom_id);
        let selected = parse_aria_bool(el.get_attr("aria-selected")).or_else(|| {
            (el.tag_name == "option").then_some(el.selected)
        });
        let invalid = el
            .get_attr("aria-invalid")
            .is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("false"));
        let required = el.get_attr("required").is_some()
            || el.get_attr("aria-required").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let readonly = el.get_attr("readonly").is_some()
            || el.get_attr("aria-readonly").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let modal = el.get_attr("aria-modal").is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || (el.tag_name == "dialog" && self.layout.modal_dialogs.contains(&dom_id));
        let pressed = match el.get_attr("aria-pressed") {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let multiselectable = el
            .get_attr("aria-multiselectable")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || (el.tag_name == "select" && el.get_attr("multiple").is_some());
        A11yStates {
            expanded,
            checked,
            disabled,
            selected,
            focused: self.focused == Some(dom_id),
            invalid,
            required,
            readonly,
            hidden,
            modal,
            pressed,
            multiselectable,
        }
    }

    fn has_disabled_fieldset_ancestor(&self, dom_id: NodeId) -> bool {
        let mut cur = self.doc.nodes[dom_id.0].parent;
        let mut prev = dom_id;
        while let Some(pid) = cur {
            if let Some(pel) = self.doc.as_element(pid)
                && pel.tag_name == "fieldset"
                && pel.get_attr("disabled").is_some()
            {
                let first_legend = self
                    .doc
                    .children(pid)
                    .into_iter()
                    .find(|&c| self.doc.as_element(c).is_some_and(|e| e.tag_name == "legend"));
                if first_legend != Some(prev) {
                    return true;
                }
            }
            prev = pid;
            cur = self.doc.nodes[pid.0].parent;
        }
        false
    }
}

fn implicit_role(el: &ElementData, in_sectioning: bool) -> A11yRole {
    match el.tag_name.as_str() {
        "a" | "area" if el.get_attr("href").is_some() => A11yRole::Link,
        "button" | "summary" => A11yRole::Button,
        "input" => match el.get_attr("type").unwrap_or("text").to_ascii_lowercase().as_str() {
            "checkbox" => A11yRole::CheckBox,
            "radio" => A11yRole::Radio,
            "range" => A11yRole::Slider,
            "search" => A11yRole::SearchBox,
            "submit" | "reset" | "button" | "image" => A11yRole::Button,
            "hidden" => A11yRole::Generic,
            _ => A11yRole::TextBox,
        },
        "textarea" => A11yRole::TextBox,
        "select" => {
            if el.get_attr("multiple").is_some()
                || el
                    .get_attr("size")
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_some_and(|s| s > 1)
            {
                A11yRole::ListBox
            } else {
                A11yRole::ComboBox
            }
        }
        "option" => A11yRole::Option,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => A11yRole::Heading,
        "p" => A11yRole::Paragraph,
        "nav" => A11yRole::Navigation,
        "main" => A11yRole::Main,
        "header" if !in_sectioning => A11yRole::Banner,
        "footer" if !in_sectioning => A11yRole::ContentInfo,
        "aside" => A11yRole::Complementary,
        "article" => A11yRole::Article,
        "section" => A11yRole::Region,
        "form" => A11yRole::Form,
        "ul" | "ol" => A11yRole::List,
        "li" => A11yRole::ListItem,
        "table" => A11yRole::Table,
        "tr" => A11yRole::Row,
        "td" => A11yRole::Cell,
        "th" => {
            if el.get_attr("scope").is_some_and(|s| s.eq_ignore_ascii_case("row")) {
                A11yRole::RowHeader
            } else {
                A11yRole::ColumnHeader
            }
        }
        "img" => A11yRole::Image,
        "figure" => A11yRole::Figure,
        "dialog" => A11yRole::Dialog,
        "output" => A11yRole::Status,
        "progress" => A11yRole::ProgressBar,
        "meter" => A11yRole::Meter,
        "hr" => A11yRole::Separator,
        "fieldset" => A11yRole::Group,
        "menu" => A11yRole::Menu,
        _ => A11yRole::Generic,
    }
}

fn heading_level_for(el: &ElementData, role: A11yRole) -> u8 {
    if role != A11yRole::Heading {
        return 0;
    }
    if let Some(level) = el
        .get_attr("aria-level")
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|&l| (1..=6).contains(&l))
    {
        return level;
    }
    match el.tag_name.as_str() {
        "h1" => 1,
        "h2" => 2,
        "h3" => 3,
        "h4" => 4,
        "h5" => 5,
        "h6" => 6,
        _ => 2,
    }
}

fn compute_value(el: &ElementData, role: A11yRole) -> String {
    if let Some(vt) = el.get_attr("aria-valuetext") {
        return vt.to_owned();
    }
    if let Some(vn) = el.get_attr("aria-valuenow") {
        return vn.to_owned();
    }
    match (el.tag_name.as_str(), role) {
        ("input", A11yRole::TextBox | A11yRole::SearchBox | A11yRole::Slider) => {
            if el
                .get_attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("password"))
            {
                "•".repeat(el.input_value.chars().count())
            } else {
                el.input_value.clone()
            }
        }
        ("textarea", _) => el.input_value.clone(),
        ("progress" | "meter", _) => el.get_attr("value").unwrap_or("").to_owned(),
        _ => String::new(),
    }
}

fn is_element_hidden(el: &ElementData) -> bool {
    el.get_attr("hidden").is_some()
        || el
            .get_attr("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || (el.tag_name == "input"
            && el
                .get_attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden")))
        || (el.tag_name == "dialog" && el.get_attr("open").is_none())
}

fn parse_aria_bool(raw: Option<&str>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn collect_labels_by_for(doc: &Document) -> HashMap<String, Vec<NodeId>> {
    let mut map: HashMap<String, Vec<NodeId>> = HashMap::new();
    for lid in doc.get_elements_by_tag_name(doc.root(), "label") {
        if let Some(el) = doc.as_element(lid)
            && let Some(target) = el.get_attr("for")
            && !target.is_empty()
        {
            map.entry(target.to_owned()).or_default().push(lid);
        }
    }
    map
}

fn find_document_title(doc: &Document, root: NodeId) -> String {
    if let Some(title_id) = doc.get_elements_by_tag_name(root, "title").into_iter().next() {
        return collapse_ws(&doc.text_content(title_id));
    }
    String::new()
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                out.push(' ');
                in_ws = false;
            }
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_layout_tree, LayoutContext};
    use ferrum_css::{compute_styles, InteractionState, MediaViewport};
    use ferrum_html::parse_html;
    use ferrum_render::FontSystem;

    fn build(html: &str, focused_id: Option<&str>) -> (Document, A11yTree) {
        let doc = parse_html(html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 800.0,
                height: 600.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let layout = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut FontSystem::new(),
            images: &HashMap::new(),
            viewport_w: 800.0,
            viewport_h: 600.0,
        });
        let focused = focused_id.and_then(|id| doc.get_element_by_id(id));
        let tree = build_a11y_tree(&doc, &layout, focused);
        (doc, tree)
    }

    #[test]
    fn implicit_roles_accname_precedence_and_states() {
        let (doc, tree) = build(
            r#"<!doctype html><html><head><title>A11y Test</title></head><body>
                <header><nav aria-label="Main nav"><a id="lnk" href="/docs">Docs</a></nav></header>
                <main>
                    <h1 id="h">Welcome</h1>
                    <span id="lbl" hidden>Full Name</span>
                    <input id="inp" type="text" aria-labelledby="lbl" required aria-invalid="true">
                    <label for="chk">Accept terms</label>
                    <input id="chk" type="checkbox" checked>
                    <button id="btn" aria-expanded="false" aria-label="Toggle Menu">X</button>
                    <img id="pic" src="a.png" alt="Logo">
                    <div id="custom" role="tab" aria-selected="true">Tab 1</div>
                    <div id="ghost" aria-hidden="true"><button>Hidden</button></div>
                    <fieldset disabled><input id="dis" type="text" placeholder="Disabled"></fieldset>
                </main>
            </body></html>"#,
            Some("inp"),
        );

        assert_eq!(tree.node(tree.root).unwrap().name, "A11y Test");

        let h = tree.node_for_dom(doc.get_element_by_id("h").unwrap()).unwrap();
        assert_eq!(h.role, A11yRole::Heading);
        assert_eq!(h.heading_level, 1);
        assert_eq!(h.name, "Welcome");

        let inp = tree.node_for_dom(doc.get_element_by_id("inp").unwrap()).unwrap();
        assert_eq!(inp.role, A11yRole::TextBox);
        assert_eq!(inp.name, "Full Name");
        assert!(inp.states.focused && inp.states.required && inp.states.invalid);

        let chk = tree.node_for_dom(doc.get_element_by_id("chk").unwrap()).unwrap();
        assert_eq!(chk.role, A11yRole::CheckBox);
        assert_eq!(chk.name, "Accept terms");
        assert_eq!(chk.states.checked, Some(CheckedState::True));

        let btn = tree.node_for_dom(doc.get_element_by_id("btn").unwrap()).unwrap();
        assert_eq!(btn.role, A11yRole::Button);
        assert_eq!(btn.name, "Toggle Menu");
        assert_eq!(btn.states.expanded, Some(false));

        let tab = tree.node_for_dom(doc.get_element_by_id("custom").unwrap()).unwrap();
        assert_eq!(tab.role, A11yRole::Tab);
        assert_eq!(tab.states.selected, Some(true));

        let dis = tree.node_for_dom(doc.get_element_by_id("dis").unwrap()).unwrap();
        assert!(dis.states.disabled);
        assert_eq!(dis.name, "Disabled");

        assert!(tree.node_for_dom(doc.get_element_by_id("ghost").unwrap()).is_none());

        let pic = tree.node_for_dom(doc.get_element_by_id("pic").unwrap()).unwrap();
        assert_eq!(pic.role, A11yRole::Image);
        assert_eq!(pic.name, "Logo");

        let snap = tree.to_uia_snapshot((0.0, 112.0), (0.0, 0.0), 1.0, 7);
        assert!(snap.focused.is_some());
        assert!(snap.nodes.iter().any(|n| n.name == "Toggle Menu"));
    }

    #[test]
    fn aria_labelledby_cycle_terminates_cleanly() {
        let (doc, tree) = build(
            r#"<button id="a" aria-labelledby="b">Alpha</button>
               <button id="b" aria-labelledby="a">Beta</button>"#,
            None,
        );
        assert!(tree.node_for_dom(doc.get_element_by_id("a").unwrap()).is_some());
        assert!(tree.node_for_dom(doc.get_element_by_id("b").unwrap()).is_some());
    }
}
