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

/// Parsed `tabindex` attribute value, or `None` when absent/invalid.
pub fn tabindex_value(doc: &Document, id: NodeId) -> Option<i32> {
    doc.as_element(id)?
        .get_attr("tabindex")?
        .trim()
        .parse::<i32>()
        .ok()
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
    if el.namespace != Namespace::Html {
        return false;
    }
    match el.tag_name.as_str() {
        "input" => !is_hidden_input(el),
        "textarea" | "select" | "button" | "summary" => true,
        "a" => el.get_attr("href").is_some(),
        "iframe" => true,
        _ => false,
    }
}

/// True when `id` or any flat-tree ancestor carries `hidden` or `inert`.
/// The flat-tree walk crosses assigned slots and shadow hosts, so a hidden
/// slot wrapper hides its slotted light content as well.
pub fn is_hidden_or_inert_flat(doc: &Document, id: NodeId) -> bool {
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
            .is_some_and(|el| el.get_attr("hidden").is_some() || el.get_attr("inert").is_some())
        {
            return true;
        }
        cur = doc.flat_parent(node);
    }
    false
}

struct FocusCtx<'a> {
    doc: &'a Document,
    rt: Option<&'a JsRuntime>,
}

impl<'a> FocusCtx<'a> {
    fn is_editing_host(&self, id: NodeId) -> bool {
        if let Some(rt) = self.rt {
            return crate::content_editable::is_editing_host(rt, id);
        }
        // Parse-time approximation before the runtime exists: an element
        // carrying a contenteditable attribute in the true state.
        self.doc.as_element(id).is_some_and(|el| {
            el.namespace == Namespace::Html
                && el
                    .get_attr("contenteditable")
                    .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
        })
    }

    /// True when the element takes part in the flat tree and its computed
    /// style (when available) is neither `display: none` nor
    /// `visibility: hidden`. Missing style entries are treated as rendered
    /// so programmatic focus before the first layout still works.
    fn is_rendered(&self, id: NodeId) -> bool {
        if !self.doc.is_in_flat_tree(id) {
            return false;
        }
        let Some(rt) = self.rt else {
            return true;
        };
        let mut cur = Some(id);
        let mut hops = 0usize;
        let limit = self.doc.nodes.slot_len().saturating_add(1);
        while let Some(node) = cur {
            hops += 1;
            if hops > limit {
                break;
            }
            if let Some(style) = rt.view.styles.get(&node)
                && (style.display == ferrum_css::Display::None || style.visibility_hidden)
            {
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
        if crate::forms::disabled(self.doc, id) {
            return false;
        }
        if is_hidden_or_inert_flat(self.doc, id) {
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

    /// True when `id` is a delegating shadow host with no focusable
    /// descendant: callers treat it as the fallback focus target so the host
    /// focuses itself when nothing in its shadow tree can take focus.
    fn is_fallback_focus_host(&self, id: NodeId) -> bool {
        is_delegating_host(self.doc, id).is_some()
            && self.focus_delegate(id, FocusTrigger::Other).is_none()
            && self.focusable_host_fallback(id)
    }

    /// Checks shared by a delegating host used as the fallback focus target
    /// when its shadow root has no focusable descendant.
    fn focusable_host_fallback(&self, id: NodeId) -> bool {
        let Some(el) = self.doc.as_element(id) else {
            return false;
        };
        if is_hidden_input(el) {
            return false;
        }
        if crate::forms::disabled(self.doc, id) || is_hidden_or_inert_flat(self.doc, id) {
            return false;
        }
        self.is_rendered(id)
    }

    fn autofocus_target(&self, id: NodeId) -> Option<NodeId> {
        let el = self.doc.as_element(id)?;
        if el.get_attr("autofocus").is_none() {
            return None;
        }
        if is_hidden_or_inert_flat(self.doc, id) {
            return None;
        }
        if self.is_focusable_area(id) {
            return Some(id);
        }
        if is_delegating_host(self.doc, id).is_some() {
            return self
                .focus_delegate(id, FocusTrigger::Other)
                .or_else(|| self.focusable_host_fallback(id).then_some(id));
        }
        None
    }
}

/// True when `id` is a focusable area in the current document state.
pub fn is_focusable_area(rt: &JsRuntime, id: NodeId) -> bool {
    let ctx = FocusCtx {
        doc: &rt.doc,
        rt: Some(rt),
    };
    ctx.is_focusable_area(id) || ctx.is_fallback_focus_host(id)
}

/// Resolves the focus delegate of a shadow host whose root delegates focus.
/// Returns `None` when `host` does not delegate or has no focusable
/// descendant (a delegating host is then not focusable at all).
pub fn focus_delegate(rt: &JsRuntime, host: NodeId, trigger: FocusTrigger) -> Option<NodeId> {
    FocusCtx {
        doc: &rt.doc,
        rt: Some(rt),
    }
    .focus_delegate(host, trigger)
}

/// Resolves the element that an `autofocus` attribute focuses. A delegating
/// shadow host delegates to its focus delegate; other elements must be
/// focusable areas themselves.
pub fn autofocus_target(rt: &JsRuntime, id: NodeId) -> Option<NodeId> {
    FocusCtx {
        doc: &rt.doc,
        rt: Some(rt),
    }
    .autofocus_target(id)
}

/// Parse-time variant of [`autofocus_target`] that only relies on the DOM
/// (no computed styles or editing host state).
pub fn autofocus_target_light(doc: &Document, id: NodeId) -> Option<NodeId> {
    FocusCtx { doc, rt: None }.autofocus_target(id)
}
