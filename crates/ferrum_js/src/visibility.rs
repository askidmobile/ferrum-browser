//! Page visibility and focus are different. A visible tab can lose
//! keyboard focus to the address bar or to another window.
use crate::{JsRuntime, JsVal, events};

impl JsRuntime {
    /// Set the initial state before evaluating the first parser script.
    pub fn initialize_visibility(&mut self, visible: bool, focused: bool) {
        self.page_visible = visible;
        self.page_focused = visible && focused;
        if !self.page_focused {
            crate::web_apis::gamepad::suspend(self);
        }
    }

    pub fn update_visibility(&mut self, visible: bool, focused: bool) {
        let old_visibility = self.page_visible;
        let old_focus = self.page_focused;
        self.initialize_visibility(visible, focused);
        if !self.scripting_enabled {
            return;
        }
        if old_visibility != visible {
            let ev = events::create(self, "visibilitychange", true);
            self.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
            events::dispatch_dom(self, Some(self.doc.root()), ev);
            let child_realms = self.realms.active_child_realms();
            for realm in child_realms {
                let Some(doc_root) = self
                    .realms
                    .meta(realm)
                    .filter(|m| m.active)
                    .map(|m| m.document_root)
                else {
                    continue;
                };
                self.with_realm(realm, |rt| {
                    let ev = events::create(rt, "visibilitychange", true);
                    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
                    events::dispatch_dom(rt, Some(doc_root), ev);
                });
            }
        }
        if old_focus != self.page_focused {
            let name = if self.page_focused { "focus" } else { "blur" };
            let mut focused_children = self
                .focused_node
                .map(|nid| crate::realms::focused_child_realm_chain(self, nid))
                .unwrap_or_default();
            if !self.page_focused {
                focused_children.reverse();
            }
            let ev = events::create(self, name, true);
            events::dispatch(self, self.global_obj, ev);
            for realm in focused_children {
                if !self.realms.is_active(realm) {
                    continue;
                }
                self.with_realm(realm, |rt| {
                    let ev = events::create(rt, name, true);
                    events::dispatch(rt, rt.global_obj, ev);
                });
            }
        }
    }
}
