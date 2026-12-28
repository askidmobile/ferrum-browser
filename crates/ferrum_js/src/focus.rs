//! HTML focus processing model helpers shared by the script bindings and
//! the browser's sequential focus navigation: focus delegate resolution for
//! `delegatesFocus` shadow roots, flat-tree focusability and inertness.
use crate::JsRuntime;
use ferrum_html::{Document, Namespace, NodeId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTrigger {
    Other,
    Click,
}

/// HTML rules for parsing integers: ASCII whitespace at both ends, an
/// optional sign, then ASCII digits up to the first non-digit character;
/// the result must fit in `i32`.
fn parse_html_integer(raw: &str) -> Option<i32> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\x0C' | b'\r') {
        i += 1;
    }
    let negative = if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        let sign = bytes[i] == b'-';
        i += 1;
        sign
    } else {
        false
    };
    let start = i;
    let mut value: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
    }
    if i == start {
        return None;
    }
    let signed = if negative { -value } else { value };
    if signed < i64::from(i32::MIN) || signed > i64::from(i32::MAX) {
        return None;
    }
    Some(signed as i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabIndexState {
    /// No `tabindex` attribute at all.
    Absent,
    /// Attribute parsed to an integer in the `i32` range.
    Valid(i32),
    /// Attribute present but did not parse as an HTML integer.
    Invalid,
}

/// State of the `tabindex` content attribute. An invalid attribute is not
/// the same as an absent one: it suppresses default focusability.
pub fn tabindex_state(doc: &Document, id: NodeId) -> TabIndexState {
    let Some(raw) = doc.as_element(id).and_then(|el| el.get_attr("tabindex")) else {
        return TabIndexState::Absent;
    };
    match parse_html_integer(raw) {
        Some(value) => TabIndexState::Valid(value),
        None => TabIndexState::Invalid,
    }
}

/// Parsed `tabindex` attribute value, or `None` when absent/invalid.
pub fn tabindex_value(doc: &Document, id: NodeId) -> Option<i32> {
    match tabindex_state(doc, id) {
        TabIndexState::Valid(value) => Some(value),
        TabIndexState::Absent | TabIndexState::Invalid => None,
    }
}

/// HTML `tabIndex` IDL getter fallback: natively tab-focusable tags default
/// to 0; everything else defaults to −1.
pub fn default_tab_index(doc: &Document, id: NodeId) -> i32 {
    let Some(el) = doc.as_element(id) else {
        return -1;
    };
    if el.namespace == Namespace::Svg {
        // An SVG hyperlink reports 0 with or without `href` (Chrome 159);
        // only one with `href` is a focusable area, see
        // [`is_natively_focusable`].
        return if el.tag_name == "a" { 0 } else { -1 };
    }
    if el.namespace != Namespace::Html {
        return -1;
    }
    match el.tag_name.as_str() {
        "a" | "area" | "button" | "frame" | "iframe" | "input" | "object" | "select"
        | "textarea" | "summary" => 0,
        _ => -1,
    }
}

/// Element `tabIndex` IDL getter value.
pub fn tab_index_property(doc: &Document, id: NodeId) -> i32 {
    match tabindex_state(doc, id) {
        TabIndexState::Valid(value) => value,
        TabIndexState::Absent | TabIndexState::Invalid => default_tab_index(doc, id),
    }
}

/// Shadow root of `id` when `id` is a shadow host that delegates focus.
pub fn is_delegating_host(doc: &Document, id: NodeId) -> Option<NodeId> {
    let root = doc.shadow_root(id)?;
    doc.shadow(root)
        .filter(|shadow| shadow.delegates_focus)
        .map(|_| root)
}

fn is_hidden_input(el: &ferrum_html::ElementData) -> bool {
    el.tag_name == "input"
        && el
            .get_attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
}

/// Elements the user agent considers focusable by nature (HTML Standard
/// "focusable area" suggestions, minus tabindex-only elements).
pub fn is_natively_focusable(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.as_element(id) else {
        return false;
    };
    if el.namespace == Namespace::Svg {
        // An SVG hyperlink with `href` is a focusable area by nature; the
        // sequential navigation collector recognizes it too.
        return el.tag_name == "a" && el.get_attr("href").is_some();
    }
    if el.namespace != Namespace::Html {
        return false;
    }
    match el.tag_name.as_str() {
        "input" => !is_hidden_input(el),
        "textarea" | "select" | "button" | "summary" => true,
        "a" => el.get_attr("href").is_some(),
        "iframe" => true,
        "video" | "audio" => el.get_attr("controls").is_some(),
        _ => false,
    }
}

/// Controls whose disabled state prevents focus. Chrome 159 still accepts
/// `.focus()` and Tab on a disabled `fieldset` with a valid `tabindex`,
/// even though the fieldset itself matches `:disabled`.
fn is_disableable_control(el: &ferrum_html::ElementData) -> bool {
    el.namespace == Namespace::Html
        && matches!(
            el.tag_name.as_str(),
            "button" | "input" | "select" | "textarea" | "optgroup" | "option"
        )
}

/// HTML "actually disabled" for focus purposes. Only form controls are
/// affected by their own `disabled` attribute, by a disabled ancestor
/// `optgroup` and by a disabled ancestor `fieldset` (outside its first
/// `legend`). Links, editing hosts and `tabindex` elements inside a disabled
/// `fieldset`, and a bare `disabled` attribute on any other element, leave
/// the element focusable (Chrome 159).
pub fn is_actually_disabled(doc: &Document, id: NodeId) -> bool {
    doc.as_element(id).is_some_and(is_disableable_control) && crate::forms::disabled(doc, id)
}

/// Inertness crosses slots and shadow hosts. Unlike `inert`, the UA rule
/// for `[hidden]` can be overridden and is checked via computed display.
pub fn is_inert_flat(doc: &Document, id: NodeId) -> bool {
    let mut cur = Some(id);
    let mut hops = 0usize;
    let limit = doc.nodes.slot_len().saturating_add(1);
    while let Some(node) = cur {
        hops += 1;
        if hops > limit {
            break;
        }
        if doc
            .as_element(node)
            .is_some_and(|el| el.get_attr("inert").is_some())
        {
            return true;
        }
        cur = doc.flat_parent(node);
    }
    false
}

struct FocusCtx<'a> {
    doc: &'a Document,
    rt: &'a JsRuntime,
}

impl<'a> FocusCtx<'a> {
    fn is_editing_host(&self, id: NodeId) -> bool {
        crate::content_editable::is_editing_host(self.rt, id)
    }

    /// True when the element takes part in the flat tree and is rendered:
    /// neither it nor any flat-tree ancestor is `display: none`, the element
    /// itself generates a box (not `display: contents`), and its own computed
    /// `visibility` is not `hidden`. `visibility` is inherited, so a hidden
    /// ancestor is overridable by the target (`visibility: visible`), unlike
    /// `display: none`. Missing style entries are treated as rendered so
    /// programmatic focus before the first layout still works.
    fn is_rendered(&self, id: NodeId) -> bool {
        if !self.doc.is_in_flat_tree(id) {
            return false;
        }
        let mut cur = Some(id);
        let mut hops = 0usize;
        let limit = self.doc.nodes.slot_len().saturating_add(1);
        while let Some(node) = cur {
            hops += 1;
            if hops > limit {
                break;
            }
            if let Some(style) = self.rt.view.styles.get(&node) {
                if style.display == ferrum_css::Display::None
                    || (node == id && style.visibility_hidden)
                {
                    return false;
                }
                if node == id && style.display == ferrum_css::Display::Contents {
                    // `display: contents` generates no box, so the element is
                    // not rendered and not a focusable area: a `tabindex="0"`
                    // host with it is neither a Tab stop nor `.focus()`-able
                    // (Chrome 159), same as the UA `display: contents` slot.
                    return false;
                }
            } else if (node == id && self.doc.is_slot(node))
                || self.doc.as_element(node).is_some_and(|el| el.get_attr("hidden").is_some())
            {
                // No style yet: fall back to the UA defaults.
                return false;
            }
            cur = self.doc.flat_parent(node);
        }
        true
    }

    /// HTML Standard "focusable area": non-null tabindex or natively
    /// focusable or an editing host; not a delegating shadow host; not
    /// actually disabled; not inert; rendered.
    fn is_focusable_area(&self, id: NodeId) -> bool {
        let Some(el) = self.doc.as_element(id) else {
            return false;
        };
        if is_hidden_input(el) {
            return false;
        }
        if is_delegating_host(self.doc, id).is_some() {
            // A shadow host whose root delegates focus is not itself a
            // focusable area; focusing it resolves to its focus delegate.
            return false;
        }
        let has_tabindex = tabindex_value(self.doc, id).is_some();
        if !has_tabindex && !is_natively_focusable(self.doc, id) && !self.is_editing_host(id) {
            return false;
        }
        if is_actually_disabled(self.doc, id) {
            return false;
        }
        if is_inert_flat(self.doc, id) {
            return false;
        }
        self.is_rendered(id)
    }

    /// UA-determined click focusability. Every focusable area we support is
    /// click focusable (natively focusable controls, tabindex anchors and
    /// editing hosts).
    fn is_click_focusable(&self, id: NodeId) -> bool {
        self.is_focusable_area(id)
    }

    /// Shadow-tree descendants of `root` in tree order, skipping fallback
    /// children of slots that receive assigned nodes. Slotted light content
    /// is deliberately not visited: the focus delegate search only looks at
    /// the shadow root's own descendants.
    fn shadow_descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.doc.children(root).into_iter().rev().collect();
        let budget = self.doc.nodes.slot_len().saturating_add(1);
        while let Some(id) = stack.pop() {
            if out.len() >= budget {
                break;
            }
            out.push(id);
            let filled_slot = self.doc.is_slot(id) && !self.doc.assigned_nodes(id).is_empty();
            if filled_slot {
                continue;
            }
            let kids = self.doc.children(id);
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    fn focus_delegate_inner(
        &self,
        host: NodeId,
        trigger: FocusTrigger,
        depth: usize,
    ) -> Option<NodeId> {
        if depth > 32 {
            return None;
        }
        let root = is_delegating_host(self.doc, host)?;
        let descendants = self.shadow_descendants(root);
        // 1. The autofocus delegate takes precedence over tree order.
        for &descendant in &descendants {
            let Some(el) = self.doc.as_element(descendant) else {
                continue;
            };
            if el.get_attr("autofocus").is_none() {
                continue;
            }
            let area = if self.is_focusable_area(descendant) {
                Some(descendant)
            } else if is_delegating_host(self.doc, descendant).is_some() {
                self.focus_delegate_inner(descendant, trigger, depth + 1)
            } else {
                None
            };
            if let Some(area) = area {
                if trigger == FocusTrigger::Click && !self.is_click_focusable(area) {
                    continue;
                }
                return Some(area);
            }
        }
        // 2. First focusable area in shadow tree order, recursing into
        // nested delegating hosts (their light children are not examined).
        for &descendant in &descendants {
            if self.doc.as_element(descendant).is_none() {
                continue;
            }
            if self.is_focusable_area(descendant) {
                if trigger == FocusTrigger::Click && !self.is_click_focusable(descendant) {
                    continue;
                }
                return Some(descendant);
            }
            if is_delegating_host(self.doc, descendant).is_some()
                && let Some(area) = self.focus_delegate_inner(descendant, trigger, depth + 1)
            {
                return Some(area);
            }
        }
        None
    }

    fn focus_delegate(&self, host: NodeId, trigger: FocusTrigger) -> Option<NodeId> {
        self.focus_delegate_inner(host, trigger, 0)
    }

    fn autofocus_target(&self, id: NodeId) -> Option<NodeId> {
        if is_inert_flat(self.doc, id) {
            return None;
        }
        if is_delegating_host(self.doc, id).is_some() {
            // A delegating shadow host autofocus resolves to its focus
            // delegate; with no delegate the host is not focusable at all.
            return self.focus_delegate(id, FocusTrigger::Other);
        }
        if self.is_focusable_area(id) {
            return Some(id);
        }
        None
    }
}

/// True when `id` is a focusable area in the current document state.
pub fn is_focusable_area(rt: &JsRuntime, id: NodeId) -> bool {
    FocusCtx {
        doc: &rt.doc,
        rt,
    }
    .is_focusable_area(id)
}

/// Resolves the focus delegate of a shadow host whose root delegates focus.
/// Returns `None` when `host` does not delegate or has no focusable
/// descendant: a delegating host is never focusable itself.
pub fn focus_delegate(rt: &JsRuntime, host: NodeId, trigger: FocusTrigger) -> Option<NodeId> {
    is_delegating_host(&rt.doc, host)?;
    // Preserve a focused light descendant projected through a slot as well as
    // shadow descendants. A new delegate still comes from the shadow tree.
    if let Some(current) = rt.focused_node
        && rt.doc.composed_ancestors(current).contains(&host)
    {
        return Some(current);
    }
    FocusCtx {
        doc: &rt.doc,
        rt,
    }
    .focus_delegate(host, trigger)
}

/// The element focused by the `autofocus` attributes under `root` when the
/// focus is flushed: the first candidate in flat tree order that is a
/// focusable area at that moment (or a delegating shadow host with a focus
/// delegate). A candidate that lost focusability is skipped and one that
/// gained it counts (Chrome 159, `autofocus_flush_probe.py`).
pub(crate) fn find_autofocus_target(
    rt: &mut JsRuntime,
    root: NodeId,
    candidates: &std::collections::HashSet<NodeId>,
    skip_noscript: bool,
) -> Option<NodeId> {
    if candidates.is_empty() {
        return None;
    }
    for nid in rt.doc.flat_tree_order(root) {
        let doc = &rt.doc;
        if !candidates.contains(&nid) {
            continue;
        }
        if doc.flat_parent_chain(nid).iter().skip(1).any(|&a| {
            doc.as_element(a).is_some_and(|ae| {
                ae.tag_name == "template" || (skip_noscript && ae.tag_name == "noscript")
            })
        }) {
            continue;
        }
        if is_actually_disabled(doc, nid) || is_inert_flat(doc, nid) {
            continue;
        }
        // Focusability follows the styles as they are now, including those
        // changed by a script in the same task.
        rt.flush_element_style(nid);
        let ctx = FocusCtx {
            doc: &rt.doc,
            rt,
        };
        if let Some(target) = ctx.autofocus_target(nid) {
            return Some(target);
        }
    }
    None
}
