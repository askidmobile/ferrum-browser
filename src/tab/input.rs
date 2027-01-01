//! Keyboard defaults run after the page has had a chance to cancel them.
use super::*;

fn dom_key(key: Key, shift: bool) -> String {
    match key {
        Key::Char(ch) if shift => ch.to_uppercase().collect(),
        Key::Char(ch) => ch.to_string(),
        Key::Space => " ".into(),
        Key::Down => "ArrowDown".into(),
        Key::Up => "ArrowUp".into(),
        Key::Left => "ArrowLeft".into(),
        Key::Right => "ArrowRight".into(),
        Key::Plus => if shift { "+" } else { "=" }.into(),
        Key::Minus => if shift { "_" } else { "-" }.into(),
        Key::Unknown(k) => match k {
            16 => "Shift",
            17 => "Control",
            18 => "Alt",
            20 => "CapsLock",
            _ => "Unidentified",
        }
        .into(),
        _ => format!("{key:?}"),
    }
}

fn event(js: &mut JsRuntime, id: NodeId, kind: &str, bubbles: bool) {
    dispatch_dom_event(
        js,
        Some(id),
        DomEventInit {
            event_type: kind.into(),
            bubbles,
            ..Default::default()
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpecialEvent {
    None,
    InputAndChange,
}

#[derive(Clone, Copy)]
struct SpecialEdit {
    event: SpecialEvent,
    mutate: bool,
    edited: bool,
}

impl SpecialEdit {
    fn none() -> Self {
        Self {
            event: SpecialEvent::None,
            mutate: false,
            edited: false,
        }
    }
}

fn dispatch_beforeinput_event(
    js: &mut JsRuntime,
    id: NodeId,
    input_type: &str,
    data: Option<String>,
) -> bool {
    dispatch_dom_event(
        js,
        Some(id),
        DomEventInit {
            event_type: "beforeinput".into(),
            input_type: input_type.into(),
            data,
            bubbles: true,
            cancelable: true,
            ..Default::default()
        },
    )
}

fn dispatch_input_event(
    js: &mut JsRuntime,
    id: NodeId,
    input_type: &str,
    data: Option<String>,
) {
    dispatch_dom_event(
        js,
        Some(id),
        DomEventInit {
            event_type: "input".into(),
            input_type: input_type.into(),
            data,
            bubbles: true,
            cancelable: false,
            ..Default::default()
        },
    );
}

/// Shared keyboard model for date/time inputs. Used by both the main document
/// and in-heap iframe mirror paths so their value/event behavior cannot drift
/// apart. Number inputs are handled separately because their pre-edit
/// `beforeinput` event must be dispatched before mutating the buffer.
fn special_key_edit(js: &mut JsRuntime, id: NodeId, key: Key) -> Option<SpecialEdit> {
    let kind = js.doc.as_element(id)?.input_kind();
    if !matches!(kind, ferrum_html::InputKind::Temporal(_)) {
        return None;
    }
    let relevant = matches!(
        key,
        Key::Up | Key::Down | Key::Left | Key::Right | Key::Backspace | Key::Delete
    );
    if !relevant {
        return None;
    }
    if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
        return Some(SpecialEdit::none());
    }
    let el = js.doc.as_element_mut(id)?;
    Some(match key {
        Key::Left | Key::Right => {
            if el.temporal_segment_move(key == Key::Right) {
                SpecialEdit {
                    event: SpecialEvent::None,
                    mutate: true,
                    edited: false,
                }
            } else {
                SpecialEdit::none()
            }
        }
        Key::Up | Key::Down => match el.temporal_segment_step(key == Key::Up) {
            ferrum_html::SegmentOutcome::ValueChanged => SpecialEdit {
                event: SpecialEvent::InputAndChange,
                mutate: true,
                edited: false,
            },
            ferrum_html::SegmentOutcome::StateOnly => SpecialEdit {
                event: SpecialEvent::None,
                mutate: true,
                edited: false,
            },
            ferrum_html::SegmentOutcome::Unchanged => SpecialEdit::none(),
        },
        Key::Backspace | Key::Delete => match el.temporal_segment_clear() {
            ferrum_html::SegmentOutcome::ValueChanged => SpecialEdit {
                event: SpecialEvent::InputAndChange,
                mutate: true,
                edited: false,
            },
            ferrum_html::SegmentOutcome::StateOnly => SpecialEdit {
                event: SpecialEvent::None,
                mutate: true,
                edited: false,
            },
            ferrum_html::SegmentOutcome::Unchanged => SpecialEdit::none(),
        },
        _ => SpecialEdit::none(),
    })
}

fn special_char_edit(js: &mut JsRuntime, id: NodeId, ch: char) -> Option<SpecialEdit> {
    let kind = js.doc.as_element(id)?.input_kind();
    if !matches!(kind, ferrum_html::InputKind::Temporal(_)) {
        return None;
    }
    if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
        return Some(SpecialEdit::none());
    }
    let el = js.doc.as_element_mut(id)?;
    Some(match el.temporal_segment_input(ch) {
        ferrum_html::SegmentOutcome::ValueChanged => SpecialEdit {
            event: SpecialEvent::InputAndChange,
            mutate: true,
            edited: false,
        },
        ferrum_html::SegmentOutcome::StateOnly => SpecialEdit {
            event: SpecialEvent::None,
            mutate: true,
            edited: false,
        },
        ferrum_html::SegmentOutcome::Unchanged => SpecialEdit::none(),
    })
}

fn dispatch_special_event(js: &mut JsRuntime, id: NodeId, edit: SpecialEdit) {
    if edit.event == SpecialEvent::InputAndChange {
        ferrum_js::forms::changed(js, id);
    }
}

fn number_key_relevant(key: Key) -> bool {
    matches!(key, Key::Up | Key::Down | Key::Backspace | Key::Delete)
}

fn number_delete_input_type(key: Key, word: bool) -> &'static str {
    match (word, key == Key::Backspace) {
        (true, true) => "deleteWordBackward",
        (true, false) => "deleteWordForward",
        (false, true) => "deleteContentBackward",
        (false, false) => "deleteContentForward",
    }
}

fn delete_number_key(el: &mut ferrum_html::ElementData, key: Key, word: bool) -> bool {
    if !word {
        return if key == Key::Backspace {
            el.number_backspace()
        } else {
            el.number_delete()
        };
    }
    let mut range = el.selection_range();
    if range.is_empty() {
        if key == Key::Backspace {
            range.start = next_position(&el.input_value, range.start, false, true);
        } else {
            range.end = next_position(&el.input_value, range.end, true, true);
        }
    }
    if range.is_empty() {
        return false;
    }
    el.replace_range(range, "");
    el.user_edited = true;
    true
}

pub(super) fn move_focus(js: &mut JsRuntime, next: Option<NodeId>, edited: &mut Option<NodeId>) {
    if js.focused_node == next {
        return;
    }
    ferrum_js::content_editable::reset_composition(js);
    let prev = js.focused_node.take();
    let old_chain = prev
        .map(|o| js.focused_child_realm_chain(o))
        .unwrap_or_default();
    let new_chain = next
        .map(|n| js.focused_child_realm_chain(n))
        .unwrap_or_default();
    let common = old_chain
        .iter()
        .zip(new_chain.iter())
        .take_while(|(a, b)| a == b)
        .count();
    js.focus_changed = true;
    if let Some(old) = prev {
        js.doc.mark_tree_mutated(old);
        let old_realm = js.active_realm_for_node(old);
        let saved = old_realm.and_then(|r| js.enter_active_realm(r));
        if edited.take() == Some(old) {
            event(js, old, "change", true);
        }
        event(js, old, "blur", false);
        event(js, old, "focusout", true);
        if let Some(s) = saved {
            js.leave_realm(s);
        }
    }
    if js.focused_node.is_none() {
        for &r in old_chain[common..].iter().rev() {
            if js.focused_node.is_some() {
                break;
            }
            js.dispatch_window_focus_blur(r, "blur");
        }
    }
    // An onblur handler may have moved focus itself.
    if js.focused_node.is_none()
        && let Some(id) = next
    {
        js.focused_node = Some(id);
        js.doc.mark_tree_mutated(id);
        for &r in &new_chain[common..] {
            if js.focused_node != Some(id) {
                break;
            }
            js.dispatch_window_focus_blur(r, "focus");
        }
        if js.focused_node == Some(id) {
            let next_realm = js.active_realm_for_node(id);
            let saved = next_realm.and_then(|r| js.enter_active_realm(r));
            event(js, id, "focus", false);
            if js.focused_node == Some(id) {
                event(js, id, "focusin", true);
            }
            if let Some(s) = saved {
                js.leave_realm(s);
            }
        }
    }
}

const MAX_NAV_SCOPE_DEPTH: usize = 32;
const MAX_NAV_FRAME_DEPTH: usize = 16;

#[derive(Clone, Copy, Default)]
struct NavDepth {
    scopes: usize,
    frames: usize,
}

#[derive(Clone, Copy)]
enum NavOwnerKind {
    Host,
    Slot,
    Frame(u16),
}

#[derive(Clone, Copy)]
enum NavEntryKind {
    Control(NodeId),
    Host {
        node: NodeId,
        child: usize,
        emit_self: bool,
    },
    Slot {
        child: usize,
    },
    Frame {
        node: NodeId,
        child: usize,
    },
}

struct NavEntry {
    kind: NavEntryKind,
    tabindex: Option<i32>,
    order: usize,
}

struct NavScope {
    entries: Vec<NavEntry>,
    parent: Option<usize>,
    owner_order: usize,
    owner_entry: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopRole {
    Control,
    OwnerSelf,
}

#[derive(Default)]
struct FocusNav {
    scopes: Vec<NavScope>,
    root: usize,
    node_scope: HashMap<NodeId, (usize, usize)>,
    stop_role: HashMap<NodeId, (usize, usize, StopRole)>,
    frame_scopes: HashMap<NodeId, usize>,
}

enum PendingNavKind {
    Control(NodeId),
    Owner {
        node: NodeId,
        kind: NavOwnerKind,
        emit_self: bool,
        excluded: bool,
    },
}

struct PendingNav {
    order: usize,
    tabindex: Option<i32>,
    kind: PendingNavKind,
}

fn push_empty_nav_scope(nav: &mut FocusNav, parent: Option<(usize, usize)>) -> usize {
    let (parent_scope, owner_order) = match parent {
        Some((scope, order)) => (Some(scope), order),
        None => (None, 0),
    };
    let idx = nav.scopes.len();
    nav.scopes.push(NavScope {
        entries: Vec::new(),
        parent: parent_scope,
        owner_order,
        owner_entry: None,
    });
    idx
}

impl FocusNav {
    /// `depth` counts scope nesting only (the same limit as
    /// [`Self::build_nav_scope`]): entries belong to their scope's level.
    fn first_stop_in_scope(&self, scope: usize, depth: usize) -> Option<NodeId> {
        if depth > MAX_NAV_SCOPE_DEPTH {
            return None;
        }
        let entries = self.scopes.get(scope)?.entries.as_slice();
        for entry in entries {
            if let Some(node) = self.first_stop_in_entry(entry, depth) {
                return Some(node);
            }
        }
        None
    }

    fn first_stop_in_entry(&self, entry: &NavEntry, depth: usize) -> Option<NodeId> {
        if depth > MAX_NAV_SCOPE_DEPTH {
            return None;
        }
        match entry.kind {
            NavEntryKind::Control(node) => Some(node),
            NavEntryKind::Host {
                node,
                child,
                emit_self,
            } => {
                if emit_self {
                    Some(node)
                } else {
                    self.first_stop_in_scope(child, depth + 1)
                }
            }
            NavEntryKind::Slot { child, .. } | NavEntryKind::Frame { child, .. } => {
                self.first_stop_in_scope(child, depth + 1)
            }
        }
    }

    fn last_stop_in_scope(&self, scope: usize, depth: usize) -> Option<NodeId> {
        if depth > MAX_NAV_SCOPE_DEPTH {
            return None;
        }
        let entries = self.scopes.get(scope)?.entries.as_slice();
        for entry in entries.iter().rev() {
            if let Some(node) = self.last_stop_in_entry(entry, depth) {
                return Some(node);
            }
        }
        None
    }

    fn last_stop_in_entry(&self, entry: &NavEntry, depth: usize) -> Option<NodeId> {
        if depth > MAX_NAV_SCOPE_DEPTH {
            return None;
        }
        match entry.kind {
            NavEntryKind::Control(node) => Some(node),
            NavEntryKind::Host {
                node,
                child,
                emit_self,
            } => self
                .last_stop_in_scope(child, depth + 1)
                .or_else(|| emit_self.then_some(node)),
            NavEntryKind::Slot { child, .. } | NavEntryKind::Frame { child, .. } => {
                self.last_stop_in_scope(child, depth + 1)
            }
        }
    }

    fn next_entry_after(&self, scope: usize, idx: usize) -> Option<NodeId> {
        let entries = self.scopes.get(scope)?.entries.as_slice();
        for entry in entries.iter().skip(idx + 1) {
            if let Some(node) = self.first_stop_in_entry(entry, 0) {
                return Some(node);
            }
        }
        None
    }

    fn prev_entry_before(&self, scope: usize, idx: usize) -> Option<NodeId> {
        let entries = self.scopes.get(scope)?.entries.as_slice();
        for entry in entries.iter().take(idx).rev() {
            if let Some(node) = self.last_stop_in_entry(entry, 0) {
                return Some(node);
            }
        }
        None
    }

    fn dom_next(&self, scope: usize, order: usize) -> Option<NodeId> {
        let entries = self.scopes.get(scope)?.entries.as_slice();
        let mut candidates: Vec<(usize, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.order > order)
            .map(|(idx, entry)| (entry.order, idx))
            .collect();
        candidates.sort_by_key(|&(order, _)| order);
        for (_, idx) in candidates {
            if let Some(node) = self.first_stop_in_entry(&entries[idx], 0) {
                return Some(node);
            }
        }
        None
    }

    fn dom_prev(&self, scope: usize, order: usize) -> Option<NodeId> {
        let entries = self.scopes.get(scope)?.entries.as_slice();
        let mut candidates: Vec<(usize, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.order < order)
            .map(|(idx, entry)| (entry.order, idx))
            .collect();
        candidates.sort_by_key(|&(order, _)| std::cmp::Reverse(order));
        for (_, idx) in candidates {
            if let Some(node) = self.last_stop_in_entry(&entries[idx], 0) {
                return Some(node);
            }
        }
        None
    }

    /// Next stop after a node that is in a scope but is not a stop itself
    /// (for example `tabindex="-1"`). When nothing follows it anywhere, the
    /// search wraps to the first stop, like navigation from a regular stop.
    fn forward_from_order(&self, scope: usize, order: usize) -> Option<NodeId> {
        let mut scope = scope;
        let mut anchor = order;
        loop {
            if let Some(node) = self.dom_next(scope, anchor) {
                return Some(node);
            }
            let current = self.scopes.get(scope)?;
            let Some(parent) = current.parent else {
                return self.first_stop_in_scope(self.root, 0);
            };
            anchor = current.owner_order;
            scope = parent;
        }
    }

    /// Previous stop before a node that is in a scope but is not a stop
    /// itself. A focusable non-delegating host is a stop that precedes its
    /// whole shadow tree, so leaving its scope backwards lands on the host
    /// (like `backward_from_stop` from the first regular shadow stop); at the
    /// document edge the search wraps to the last stop.
    fn backward_from_order(&self, scope: usize, order: usize) -> Option<NodeId> {
        let mut scope = scope;
        let mut anchor = order;
        loop {
            if let Some(node) = self.dom_prev(scope, anchor) {
                return Some(node);
            }
            let current = self.scopes.get(scope)?;
            let Some(parent) = current.parent else {
                return self.last_stop_in_scope(self.root, 0);
            };
            if let Some(node) = Self::focusable_host_owner(current, &self.scopes, parent) {
                return Some(node);
            }
            anchor = current.owner_order;
            scope = parent;
        }
    }

    /// The host owning `current` when that host is itself a sequential stop.
    fn focusable_host_owner(
        current: &NavScope,
        scopes: &[NavScope],
        parent: usize,
    ) -> Option<NodeId> {
        let entry = current
            .owner_entry
            .and_then(|idx| scopes.get(parent).and_then(|s| s.entries.get(idx)))?;
        match entry.kind {
            NavEntryKind::Host {
                node,
                emit_self: true,
                ..
            } => Some(node),
            _ => None,
        }
    }

    fn forward_from_stop(&self, scope: usize, idx: usize, role: StopRole) -> Option<NodeId> {
        if role == StopRole::OwnerSelf
            && let Some(entry) = self.scopes.get(scope).and_then(|s| s.entries.get(idx))
            && let NavEntryKind::Host { child, .. } = entry.kind
            && let Some(node) = self.first_stop_in_scope(child, 0)
        {
            return Some(node);
        }
        if let Some(node) = self.next_entry_after(scope, idx) {
            return Some(node);
        }
        let mut scope = scope;
        loop {
            let current = self.scopes.get(scope)?;
            let Some(parent) = current.parent else {
                return self.first_stop_in_scope(self.root, 0);
            };
            if let Some(parent_entry) = current.owner_entry {
                if let Some(node) = self.next_entry_after(parent, parent_entry) {
                    return Some(node);
                }
                scope = parent;
            } else {
                return self.forward_from_order(parent, current.owner_order);
            }
        }
    }

    fn backward_from_stop(&self, scope: usize, idx: usize, _role: StopRole) -> Option<NodeId> {
        if let Some(node) = self.prev_entry_before(scope, idx) {
            return Some(node);
        }
        let mut scope = scope;
        loop {
            let current = self.scopes.get(scope)?;
            let Some(parent) = current.parent else {
                return self.last_stop_in_scope(self.root, 0);
            };
            if let Some(parent_entry) = current.owner_entry {
                if let Some(entry) = self.scopes.get(parent).and_then(|s| s.entries.get(parent_entry))
                    && let NavEntryKind::Host {
                        node,
                        emit_self: true,
                        ..
                    } = entry.kind
                {
                    return Some(node);
                }
                if let Some(node) = self.prev_entry_before(parent, parent_entry) {
                    return Some(node);
                }
                scope = parent;
            } else {
                return self.backward_from_order(parent, current.owner_order);
            }
        }
    }
}

fn nav_step(nav: &FocusNav, cur: Option<NodeId>, backward: bool) -> Option<NodeId> {
    let Some(cur_id) = cur else {
        return if backward {
            nav.last_stop_in_scope(nav.root, 0)
        } else {
            nav.first_stop_in_scope(nav.root, 0)
        };
    };
    if let Some(&child_scope) = nav.frame_scopes.get(&cur_id) {
        let child_stop = if backward {
            nav.last_stop_in_scope(child_scope, 0)
        } else {
            nav.first_stop_in_scope(child_scope, 0)
        };
        if child_stop.is_some() {
            return child_stop;
        }
    }
    if let Some(&(scope, idx, role)) = nav.stop_role.get(&cur_id) {
        return if backward {
            nav.backward_from_stop(scope, idx, role)
        } else {
            nav.forward_from_stop(scope, idx, role)
        };
    }
    if let Some(&(scope, order)) = nav.node_scope.get(&cur_id) {
        return if backward {
            nav.backward_from_order(scope, order)
        } else {
            nav.forward_from_order(scope, order)
        };
    }
    if backward {
        nav.last_stop_in_scope(nav.root, 0)
    } else {
        nav.first_stop_in_scope(nav.root, 0)
    }
}

fn next_position(s:&str,pos:usize,right:bool,word:bool)->usize {
    use ferrum_net::unicode::breaks::*;
    if word{
        word_position(s,pos,right)
    }else if right{
        next_grapheme(s,pos)
    }else{
        previous_grapheme(s,pos)
    }
}
fn line_position(value: &str, caret: usize, key: Key, ctrl: bool) -> usize {
    let start = value[..caret].rfind('\n').map_or(0, |i| i + 1);
    let end = value[caret..].find('\n').map_or(value.len(), |i| caret + i);
    let col=ferrum_net::unicode::breaks::grapheme_boundaries(&value[start..caret]).count()-1;
    let across=|a:usize,b:usize| {
        ferrum_net::unicode::breaks::grapheme_boundaries(&value[a..b]).nth(col).map_or(b,|i|a+i)
    };
    match key {
        Key::Home => {
            if ctrl {
                0
            } else {
                start
            }
        }
        Key::End => {
            if ctrl {
                value.len()
            } else {
                end
            }
        }
        Key::Up if start > 0 => across(
            value[..start - 1].rfind('\n').map_or(0, |i| i + 1),
            start - 1,
        ),
        Key::Down if end < value.len() => across(
            end + 1,
            value[end + 1..]
                .find('\n')
                .map_or(value.len(), |i| end + 1 + i),
        ),
        Key::Up => 0,
        _ => value.len(),
    }
}
impl Tab {
    /// Synchronizes host focus state and keyboard-routing targets (`interaction.focused`,
    /// `frames.focus`, `frames.mirror_focus_realm`, and visual-mirror `interaction.focused`)
    /// from live `JsRuntime` focus changes (including programmatic `element.focus()`/`blur()`).
    pub(super) fn sync_focus_from_js(&mut self) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let stale_mirror_focus = self
            .frames
            .mirror_focus_realm
            .is_some_and(|r| js.realm_doc_root(r).is_none());
        if !std::mem::take(&mut js.focus_changed) && !stale_mirror_focus {
            return false;
        }
        let main_focused = js.focused_node_in_main_realm();
        let in_heap_chain = js.focused_in_heap_frame_chain();
        let mut changed = false;
        if self.interaction.focused != main_focused {
            self.interaction.focused = main_focused;
            changed = true;
        }
        let mut blurred_remote: Option<NodeId> = None;
        match in_heap_chain {
            Some((top_frame, child_realm)) => {
                if let Some(prev) = self.frames.focus
                    && prev != top_frame
                    && !self.frames.is_visual_mirror(prev)
                {
                    blurred_remote = Some(prev);
                }
                if self.frames.focus != Some(top_frame)
                    || self.frames.mirror_focus_realm != Some(child_realm)
                {
                    self.frames.focus = Some(top_frame);
                    self.frames.mirror_focus_realm = Some(child_realm);
                    changed = true;
                }
            }
            None => {
                let keep_remote = self.frames.focus.is_some_and(|f| {
                    !self.frames.is_visual_mirror(f)
                        && self.frames.has_child(f)
                        && main_focused == Some(f)
                });
                if !keep_remote && self.frames.focus.is_some() {
                    let prev = self.frames.focus.take();
                    if let Some(p) = prev
                        && !self.frames.is_visual_mirror(p)
                    {
                        blurred_remote = Some(p);
                    }
                    changed = true;
                }
                if self.frames.mirror_focus_realm.is_some() {
                    self.frames.mirror_focus_realm = None;
                    changed = true;
                }
            }
        }
        if let Some(old_id) = blurred_remote {
            self.focus_remote_child(old_id, false);
        }
        if in_heap_chain.is_none()
            && let Some(id) = main_focused
            && self.frames.focus != Some(id)
            && self.frames.has_child(id)
            && !self.frames.is_visual_mirror(id)
            && self.js.as_ref().is_some_and(|js| js.focused_node == Some(id))
        {
            self.focus_remote_child(id, true);
            changed = true;
        }
        if let Some(js) = self.js.as_ref() {
            changed |= self.frames.sync_mirror_focus(js);
        }
        if changed {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        changed
    }

    fn sync_input(&mut self) {
        let _ = self.sync_focus_from_js();
        if let Some(js) = &self.js
            && js.dom_mutated
        {
            // Tab::tick consumes this flag after updating the title.
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
    }

    fn keyboard_event(
        &mut self,
        kind: &str,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let target = self
            .interaction
            .focused
            .or_else(|| js.doc.body())
            .unwrap_or_else(|| js.doc.root());
        let clipboard_feature = match key {
            Key::Char('v') => Some("clipboard-read"),
            Key::Char('c' | 'x') => Some("clipboard-write"),
            _ => None,
        };
        // Top-level document only: iframes (host-managed child Tabs with a
        // frame context, and in-heap realms mirrored without `allow_clipboard`)
        // never receive a trusted clipboard shortcut grant. Permissions-Policy
        // inheritance only propagates denials as defense in depth; it never
        // delegates the page-visible clipboard API into a frame.
        let allow_clipboard = kind == "keydown" && mods.ctrl && !mods.alt && !repeat
            && self.frames.context.is_none() && self.popup_sandbox.is_none()
            && !js.doc.get_attribute(target, "type").is_some_and(|s| s.eq_ignore_ascii_case("password"))
            && clipboard_feature.is_some_and(|f| self.permissions_policy.allows_self(f, &self.url.web_origin()));
        let cancelled = self.frames.with_children(js, |js| {
            dispatch_dom_event(
                js,
                Some(target),
                DomEventInit {
                    event_type: kind.into(),
                    key: dom_key(key, mods.shift),
                    code: code.into(),
                    key_code,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    allow_clipboard,
                    repeat,
                    bubbles: true,
                    cancelable: true,
                    ..Default::default()
                },
            )
        });
        self.sync_input();
        cancelled
    }

    pub fn handle_key_up(&mut self, key: Key, code: &str, key_code: u32, mods: Modifiers) {
        if let Some(w) = &self.worker {
            let code=code.to_owned();
            w.post(Command::KeyUp(key,code,key_code,mods));
            return;
        }
        let _ = self.sync_focus_from_js();
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_key_up(key, code, key_code, mods));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm(self.js.as_ref()) {
            self.mirror_key_up(realm, key, code, key_code, mods);
            return;
        }
        self.suppress_char = false;
        self.keyboard_event("keyup", key, code, key_code, mods, false);
    }

    fn edit(&mut self, id: NodeId, kind: &str, insert: &str, word: bool) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(el) = js.doc.as_element(id).filter(|el| el.can_edit()) else {
            return false;
        };
        let text = el.prepare_input(insert);
        if !insert.is_empty() && text.is_empty() {
            return true;
        }
        let data = if kind.starts_with("delete") || kind == "insertLineBreak" {
            None
        } else {
            Some(text.clone())
        };
        let data_transfer = if matches!(kind, "insertFromPaste" | "deleteByCut") {
            let value = if kind == "deleteByCut" {
                js.doc
                    .as_element(id)
                    .map(|el| {
                        let r = el.selection_range();
                        el.input_value[r].to_owned()
                    })
                    .unwrap_or_default()
            } else {
                text.clone()
            };
            Some(ferrum_js::clipboard_input_transfer(js, &value))
        } else {
            None
        };
        let cancelled = self.frames.with_children(js, |js| {
            dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "beforeinput".into(),
                    input_type: kind.into(),
                    data: data.clone(),
                    bubbles: true,
                    cancelable: true,
                    data_transfer,
                    ..Default::default()
                },
            )
        });
        if cancelled || js.focused_node != Some(id) {
            self.sync_input();
            return true;
        }
        let Some(el) = js.doc.as_element_mut(id).filter(|el| el.can_edit()) else {
            return true;
        };
        let mut range = el.selection_range();
        if range.is_empty() && kind.starts_with("delete") {
            if kind.ends_with("Backward") {
                range.start = next_position(&el.input_value, range.start, false, word);
            }
            if kind.ends_with("Forward") {
                range.end = next_position(&el.input_value, range.end, true, word);
            }
        }
        if range.is_empty() && text.is_empty() {
            return true;
        }
        let was_empty = el.input_value.is_empty();
        el.replace_range(range, &text);
        if matches!(
            el.input_kind(),
            ferrum_html::InputKind::Number | ferrum_html::InputKind::Temporal(_)
        ) {
            el.sanitize_after_paste();
        }
        let placeholder_toggled =
            was_empty != el.input_value.is_empty() && el.get_attr("placeholder").is_some();
        el.user_edited = true;
        // Value changes are not attribute mutations: bump the mutation stamps
        // and layout/visual generations like the mirror path does, so a
        // synchronous `getComputedStyle` in an input listener sees the new
        // `:placeholder-shown`/state style.
        js.doc.mark_tree_mutated(id);
        if placeholder_toggled {
            js.view.invalidate();
            self.needs_style_and_layout = true;
        }
        self.edited_field = Some(id);
        self.frames.with_children(js, |js| {
            dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "input".into(),
                    input_type: kind.into(),
                    data,
                    bubbles: true,
                    data_transfer,
                    ..Default::default()
                },
            );
        });
        self.sync_input();
        self.needs_repaint = true;
        true
    }

    pub fn handle_char_input(&mut self, ch: char) -> bool {
        if let Some(w) = &self.worker {
            w.post(Command::Char(ch));
            return true;
        }
        let _ = self.sync_focus_from_js();
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_char_input(ch));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm(self.js.as_ref()) {
            return self.mirror_char_input(realm, ch);
        }
        if std::mem::take(&mut self.suppress_char) || ch.is_control() {
            return false;
        }
        let Some(id) = self.interaction.focused else {
            return false;
        };
        let decimal_comma = self.language.decimal_comma();
        if let Some(js) = &mut self.js {
            if js
                .doc
                .as_element(id)
                .is_some_and(|el| matches!(el.input_kind(), ferrum_html::InputKind::Number))
            {
                if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
                    return true;
                }
                if ferrum_html::number_typing_char(ch, decimal_comma) {
                    let canceled = self.frames.with_children(js, |js| {
                        dispatch_beforeinput_event(js, id, "insertText", Some(ch.to_string()))
                    });
                    if canceled || js.focused_node != Some(id) {
                        self.sync_input();
                        return true;
                    }
                    let changed = js
                        .doc
                        .as_element_mut(id)
                        .filter(|el| el.can_edit())
                        .is_some_and(|el| el.number_insert_char(ch, decimal_comma));
                    if changed {
                        js.doc.mark_tree_mutated(id);
                        self.edited_field = Some(id);
                        self.frames.with_children(js, |js| {
                            dispatch_input_event(js, id, "insertText", Some(ch.to_string()));
                        });
                        self.sync_input();
                        self.needs_repaint = true;
                    }
                }
                return true;
            }
            if let Some(edit) = special_char_edit(js, id, ch) {
                if edit.mutate {
                    js.doc.mark_tree_mutated(id);
                }
                if edit.edited {
                    self.edited_field = Some(id);
                }
                if edit.event != SpecialEvent::None {
                    self.frames.with_children(js, |js| {
                        dispatch_special_event(js, id, edit);
                    });
                    self.sync_input();
                    self.needs_repaint = true;
                } else if edit.mutate {
                    self.sync_input();
                    self.needs_repaint = true;
                }
                return true;
            }
        }
        if let Some(host) = self
            .js
            .as_ref()
            .and_then(|js| ferrum_js::content_editable::editing_host(js, id))
        {
            return self.edit_contenteditable(host, "insertText", ch.encode_utf8(&mut [0; 4]), false);
        }
        self.edit(id, "insertText", ch.encode_utf8(&mut [0; 4]), false)
    }

    fn edit_contenteditable(&mut self, host: NodeId, kind: &str, insert: &str, word: bool) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let changed = self.frames.with_children(js, |js| {
            ferrum_js::content_editable::apply_input(js, host, kind, insert, word)
        });
        self.sync_input();
        if changed {
            self.needs_repaint = true;
        }
        true
    }

    /// Starts a trusted IME composition session on the focused editing host.
    pub fn composition_start(&mut self, data: &str) -> bool {
        self.composition_op(data, 0)
    }

    /// Updates the active composition text on the focused editing host.
    pub fn composition_update(&mut self, data: &str) -> bool {
        self.composition_op(data, 1)
    }

    /// Commits the active composition on the focused editing host.
    pub fn composition_end(&mut self, data: &str) -> bool {
        self.composition_op(data, 2)
    }

    /// Cancels the active composition on the focused editing host.
    pub fn composition_cancel(&mut self) -> bool {
        self.composition_op("", 3)
    }

    fn composition_op(&mut self, data: &str, op: u8) -> bool {
        let _ = self.sync_focus_from_js();
        if let Some(realm) = self.frames.mirror_keyboard_realm(self.js.as_ref()) {
            let Some(js) = &mut self.js else {
                return false;
            };
            let Some(id) = Self::mirror_focused_node(js, realm) else {
                return false;
            };
            let Some(host) = ferrum_js::content_editable::editing_host(js, id) else {
                return false;
            };
            let Some(prev) = js.enter_active_realm(realm) else {
                return false;
            };
            let ok = match op {
                0 => ferrum_js::content_editable::composition_start(js, host, data),
                1 => ferrum_js::content_editable::composition_update(js, host, data),
                2 => ferrum_js::content_editable::composition_end(js, host, data),
                _ => ferrum_js::content_editable::composition_cancel(js, host),
            };
            js.doc.mark_dirty();
            js.leave_realm(prev);
            self.sync_input();
            if ok {
                self.needs_repaint = true;
            }
            return ok;
        }
        if let Some(child) = self.frames.keyboard_target() {
            let ok = child.composition_op(data, op);
            if ok {
                self.needs_repaint = true;
            }
            return ok;
        }
        let Some(id) = self.interaction.focused else {
            return false;
        };
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(host) = ferrum_js::content_editable::editing_host(js, id) else {
            return false;
        };
        let ok = match op {
            0 => ferrum_js::content_editable::composition_start(js, host, data),
            1 => ferrum_js::content_editable::composition_update(js, host, data),
            2 => ferrum_js::content_editable::composition_end(js, host, data),
            _ => ferrum_js::content_editable::composition_cancel(js, host),
        };
        self.sync_input();
        if ok {
            self.needs_repaint = true;
        }
        ok
    }

    fn focus_style_flags(&self, js: &JsRuntime, id: NodeId, realm: u16) -> (bool, bool) {
        let style = if realm == 0 {
            self.styles.get(&id)
        } else {
            js.view.styles.get(&id)
        };
        match style {
            Some(style) => (
                style.display == ferrum_css::Display::None,
                style.visibility_hidden,
            ),
            None => (false, false),
        }
    }

    /// Sequential navigation skip for an ordinary element. SVG container
    /// elements (`<a>`, `<g>`) get no box of their own but are rendered: for
    /// them only the style flags matter — an SVG hyperlink is a Tab stop even
    /// when empty (Chrome 159, `svg_anchor_probe.py`).
    fn focus_hidden_for_nav(
        &self,
        js: &JsRuntime,
        id: NodeId,
        realm: u16,
        has_child_bounds: bool,
    ) -> bool {
        if js
            .doc
            .as_element(id)
            .is_some_and(|el| el.namespace == ferrum_html::Namespace::Svg)
        {
            let style = if realm == 0 {
                self.styles.get(&id)
            } else {
                js.view.styles.get(&id)
            };
            return style.is_some_and(|s| {
                s.display == ferrum_css::Display::None || s.visibility_hidden
            });
        }
        self.focus_hidden_by_style_or_layout(js, id, realm, has_child_bounds)
    }

    fn focus_hidden_by_style_or_layout(
        &self,
        js: &JsRuntime,
        id: NodeId,
        realm: u16,
        has_child_bounds: bool,
    ) -> bool {
        if realm == 0 {
            self.styles.get(&id).is_some_and(|s| {
                s.display == ferrum_css::Display::None || s.visibility_hidden
            }) || self
                .layout
                .as_ref()
                .is_some_and(|l| !l.node_bounds.contains_key(&id))
        } else {
            js.view.styles.get(&id).is_some_and(|s| {
                s.display == ferrum_css::Display::None || s.visibility_hidden
            }) || (has_child_bounds && !js.node_bounds.contains_key(&id))
        }
    }

    fn build_nav_document_scope(
        &mut self,
        nav: &mut FocusNav,
        realm: u16,
        parent: Option<(usize, usize)>,
        depth: NavDepth,
    ) -> usize {
        if depth.frames > MAX_NAV_FRAME_DEPTH || depth.scopes > MAX_NAV_SCOPE_DEPTH {
            return push_empty_nav_scope(nav, parent);
        }
        if realm != 0
            && let Some(js) = &mut self.js
        {
            js.ensure_child_layout(realm);
        }
        let (has_child_bounds, roots) = {
            let Some(js) = self.js.as_ref() else {
                return push_empty_nav_scope(nav, parent);
            };
            let Some(root) = js.realm_doc_root(realm) else {
                return push_empty_nav_scope(nav, parent);
            };
            let has_child_bounds = if realm != 0 {
                js.doc
                    .flat_tree_order(root)
                    .iter()
                    .any(|n| js.node_bounds.contains_key(n))
            } else {
                false
            };
            (has_child_bounds, js.doc.children(root))
        };
        self.build_nav_scope(nav, realm, has_child_bounds, roots, parent, depth)
    }

    fn build_nav_child_scope(
        &mut self,
        nav: &mut FocusNav,
        kind: NavOwnerKind,
        node: NodeId,
        parent_scope: usize,
        owner_order: usize,
        realm: u16,
        has_child_bounds: bool,
        mut depth: NavDepth,
    ) -> usize {
        let parent = Some((parent_scope, owner_order));
        depth.scopes += 1;
        match kind {
            NavOwnerKind::Frame(child_realm) => {
                depth.frames += 1;
                self.build_nav_document_scope(nav, child_realm, parent, depth)
            }
            NavOwnerKind::Host | NavOwnerKind::Slot => {
                let roots = {
                    let Some(js) = self.js.as_ref() else {
                        return push_empty_nav_scope(nav, parent);
                    };
                    let doc = &js.doc;
                    match kind {
                        NavOwnerKind::Host => doc
                            .shadow_root(node)
                            .map(|root| doc.children(root))
                            .unwrap_or_default(),
                        NavOwnerKind::Slot => {
                            let assigned = doc.assigned_nodes(node);
                            if assigned.is_empty() {
                                doc.children(node)
                            } else {
                                assigned
                            }
                        }
                        NavOwnerKind::Frame(_) => Vec::new(),
                    }
                };
                self.build_nav_scope(nav, realm, has_child_bounds, roots, parent, depth)
            }
        }
    }

    fn build_nav_scope(
        &mut self,
        nav: &mut FocusNav,
        realm: u16,
        has_child_bounds: bool,
        roots: Vec<NodeId>,
        parent: Option<(usize, usize)>,
        depth: NavDepth,
    ) -> usize {
        let scope_idx = push_empty_nav_scope(nav, parent);
        if depth.scopes > MAX_NAV_SCOPE_DEPTH {
            return scope_idx;
        }
        let mut pending: Vec<PendingNav> = Vec::new();
        {
            let Some(js) = self.js.as_ref() else {
                return scope_idx;
            };
            let doc = &js.doc;
            let mut stack: Vec<NodeId> = roots.into_iter().rev().collect();
            let mut order = 0usize;
            while let Some(id) = stack.pop() {
                let Some(el) = doc.as_element(id) else {
                    continue;
                };
                if ferrum_js::focus::is_inert_flat(doc, id) {
                    continue;
                }
                let (display_none, vis_hidden) = self.focus_style_flags(js, id, realm);
                if display_none {
                    continue;
                }
                let shadow_root = doc.shadow_root(id);
                let slot_owner =
                    shadow_root.is_none() && doc.is_slot(id) && doc.shadow_scope(id).is_some();
                let frame_realm = if shadow_root.is_none()
                    && !slot_owner
                    && el.tag_name == "iframe"
                {
                    js.realm_for_frame(id)
                } else {
                    None
                };
                let ord = order;
                order += 1;
                nav.node_scope.insert(id, (scope_idx, ord));
                if shadow_root.is_some() {
                    let raw_ti = ferrum_js::focus::tabindex_value(doc, id);
                    let excluded = raw_ti.is_some_and(|i| i < 0);
                    let delegating = ferrum_js::focus::is_delegating_host(doc, id).is_some();
                    // A host is a stop itself only when it is rendered: e.g. a
                    // `tabindex="0"` host with `display: contents` generates
                    // no box and is skipped, while its shadow tree is still
                    // traversed in place (Chrome 159).
                    let emit_self = !delegating
                        && !excluded
                        && !vis_hidden
                        && !ferrum_js::focus::is_actually_disabled(doc, id)
                        && !self.focus_hidden_by_style_or_layout(
                            js,
                            id,
                            realm,
                            has_child_bounds,
                        )
                        && (ferrum_js::focus::is_natively_focusable(doc, id)
                            || ferrum_js::content_editable::is_editing_host(js, id)
                            || raw_ti.is_some());
                    pending.push(PendingNav {
                        order: ord,
                        tabindex: raw_ti,
                        kind: PendingNavKind::Owner {
                            node: id,
                            kind: NavOwnerKind::Host,
                            emit_self,
                            excluded,
                        },
                    });
                    continue;
                }
                if slot_owner {
                    let raw_ti = ferrum_js::focus::tabindex_value(doc, id);
                    let excluded = raw_ti.is_some_and(|i| i < 0);
                    pending.push(PendingNav {
                        order: ord,
                        tabindex: raw_ti,
                        kind: PendingNavKind::Owner {
                            node: id,
                            kind: NavOwnerKind::Slot,
                            emit_self: false,
                            excluded,
                        },
                    });
                    continue;
                }
                if let Some(child_realm) = frame_realm {
                    if !vis_hidden
                        && !self.focus_hidden_by_style_or_layout(
                            js,
                            id,
                            realm,
                            has_child_bounds,
                        )
                    {
                        let raw_ti = ferrum_js::focus::tabindex_value(doc, id);
                        let excluded = raw_ti.is_some_and(|i| i < 0);
                        pending.push(PendingNav {
                            order: ord,
                            tabindex: raw_ti,
                            kind: PendingNavKind::Owner {
                                node: id,
                                kind: NavOwnerKind::Frame(child_realm),
                                emit_self: false,
                                excluded,
                            },
                        });
                    }
                    continue;
                }
                // Ordinary element.
                if !vis_hidden
                    && !self.focus_hidden_for_nav(js, id, realm, has_child_bounds)
                    && !ferrum_js::focus::is_actually_disabled(doc, id)
                    && !el
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
                {
                    let raw_ti = ferrum_js::focus::tabindex_value(doc, id);
                    if !raw_ti.is_some_and(|i| i < 0) {
                        let focusable = matches!(
                            el.tag_name.as_str(),
                            "input" | "textarea" | "button" | "select" | "summary"
                        ) || (el.tag_name == "a" && el.get_attr("href").is_some())
                            || ferrum_js::content_editable::is_editing_host(js, id);
                        if focusable || raw_ti.is_some() {
                            pending.push(PendingNav {
                                order: ord,
                                tabindex: raw_ti,
                                kind: PendingNavKind::Control(id),
                            });
                        }
                    }
                }
                for child in doc.children(id).into_iter().rev() {
                    stack.push(child);
                }
            }
        }
        let mut entries: Vec<NavEntry> = Vec::new();
        for item in pending {
            match item.kind {
                PendingNavKind::Control(node) => entries.push(NavEntry {
                    kind: NavEntryKind::Control(node),
                    tabindex: item.tabindex,
                    order: item.order,
                }),
                PendingNavKind::Owner {
                    node,
                    kind,
                    emit_self,
                    excluded,
                } => {
                    let child = self.build_nav_child_scope(
                        nav,
                        kind,
                        node,
                        scope_idx,
                        item.order,
                        realm,
                        has_child_bounds,
                        depth,
                    );
                    if excluded {
                        continue;
                    }
                    let entry_kind = match kind {
                        NavOwnerKind::Host => NavEntryKind::Host {
                            node,
                            child,
                            emit_self,
                        },
                        NavOwnerKind::Slot => NavEntryKind::Slot { child },
                        NavOwnerKind::Frame(_) => NavEntryKind::Frame { node, child },
                    };
                    entries.push(NavEntry {
                        kind: entry_kind,
                        tabindex: item.tabindex,
                        order: item.order,
                    });
                }
            }
        }
        entries.sort_by_key(|entry| match entry.tabindex {
            Some(value) if value > 0 => (0i32, value),
            _ => (1i32, 0),
        });
        for (idx, entry) in entries.iter().enumerate() {
            match &entry.kind {
                NavEntryKind::Control(node) => {
                    nav.stop_role
                        .insert(*node, (scope_idx, idx, StopRole::Control));
                }
                NavEntryKind::Host {
                    node,
                    child,
                    emit_self,
                } => {
                    if *emit_self {
                        nav.stop_role
                            .insert(*node, (scope_idx, idx, StopRole::OwnerSelf));
                    }
                    nav.scopes[*child].owner_entry = Some(idx);
                }
                NavEntryKind::Slot { child, .. } => {
                    nav.scopes[*child].owner_entry = Some(idx);
                }
                NavEntryKind::Frame { node, child } => {
                    nav.scopes[*child].owner_entry = Some(idx);
                    nav.frame_scopes.insert(*node, *child);
                }
            }
        }
        nav.scopes[scope_idx].entries = entries;
        scope_idx
    }

    fn build_focus_nav(&mut self) -> Option<FocusNav> {
        self.js.as_ref()?;
        let mut nav = FocusNav::default();
        let root = self.build_nav_document_scope(&mut nav, 0, None, NavDepth::default());
        nav.root = root;
        Some(nav)
    }

    fn scroll_focused_target_into_view(&mut self, id: NodeId) {
        let target_realm = self
            .js
            .as_ref()
            .and_then(|js| js.active_realm_for_node(id))
            .unwrap_or(0);
        if target_realm != 0
            && let Some(js) = &mut self.js
        {
            js.scroll_child_node_into_view(target_realm, id);
            // Walk up enclosing child realms so nested iframes are also scrolled into view.
            let mut cur_realm = target_realm;
            for _ in 0..=16 {
                let Some(parent_realm) = js.realm_parent(cur_realm) else {
                    break;
                };
                if parent_realm == 0 {
                    break;
                }
                if let Some(frame) = js.realm_frame_node(cur_realm) {
                    js.scroll_child_node_into_view(parent_realm, frame);
                }
                cur_realm = parent_realm;
            }
        }
        let main_node = self
            .js
            .as_ref()
            .and_then(|js| js.focused_node_in_main_realm())
            .unwrap_or(id);
        if let Some(bounds) = self
            .layout
            .as_ref()
            .and_then(|l| l.node_bounds.get(&main_node))
        {
            let y = bounds.y * self.zoom;
            let bottom = (bounds.y + bounds.height) * self.zoom;
            if y < self.scroll_y {
                self.scroll_y = (y - 16.).max(0.);
            } else if bottom > self.scroll_y + self.viewport_h {
                self.scroll_y = bottom - self.viewport_h + 16.;
            }
            self.clamp_scroll();
        }
    }

    fn focus_next(&mut self, backward: bool) -> bool {
        let Some(nav) = self.build_focus_nav() else {
            return false;
        };
        let cur = self.js.as_ref().and_then(|js| js.focused_node);
        let Some(next_id) = nav_step(&nav, cur, backward) else {
            return false;
        };
        if let Some(js) = &mut self.js {
            move_focus(js, Some(next_id), &mut self.edited_field);
            if ferrum_js::content_editable::is_editing_host(js, next_id) {
                ferrum_js::content_editable::select_start(js, next_id);
            }
            js.doc.mark_dirty();
        }
        self.sync_input();
        self.scroll_focused_target_into_view(next_id);
        self.needs_repaint = true;
        true
    }

    fn handle_select_popup_key_down(&mut self, key: Key) -> bool {
        self.sync_select_popup();
        if self.select_popup.is_none() {
            return false;
        }
        match key {
            Key::Escape => {
                self.select_popup = None;
                self.bump_paint_epoch();
                self.needs_repaint = true;
                true
            }
            Key::Down | Key::Up | Key::PageDown | Key::PageUp => {
                let vis = self.select_popup_visible_count();
                let page = (vis as isize).max(1);
                let delta = match key {
                    Key::Down => 1,
                    Key::Up => -1,
                    Key::PageDown => page,
                    _ => -page,
                };
                if let Some(popup) = &mut self.select_popup
                    && popup.move_highlight(delta, vis)
                {
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                true
            }
            Key::Home | Key::End => {
                let vis = self.select_popup_visible_count();
                if let Some(popup) = &mut self.select_popup
                    && popup.highlight_edge(key == Key::End, vis)
                {
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                true
            }
            Key::Enter | Key::Space => {
                if let Some(popup) = self.select_popup.take() {
                    if let Some(opt_id) = popup.highlighted_option() {
                        self.commit_select_option(popup.select_node, opt_id);
                    } else {
                        self.bump_paint_epoch();
                        self.needs_repaint = true;
                    }
                }
                self.suppress_char = key == Key::Space;
                true
            }
            Key::Tab => {
                self.select_popup = None;
                self.bump_paint_epoch();
                self.needs_repaint = true;
                false
            }
            _ => false,
        }
    }

    pub fn handle_key_down(
        &mut self,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
        storage: &mut BrowserStorage,
    ) -> bool {
        if let Some(w) = &self.worker {
            let code=code.to_owned();
            w.post(Command::KeyDown(key,code,key_code,mods,repeat));
            return true;
        }
        let _ = self.sync_focus_from_js();
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_key_down(key, code, key_code, mods, repeat, storage));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm(self.js.as_ref()) {
            return self.mirror_key_down(realm, key, code, key_code, mods, repeat);
        }
        self.suppress_char = false;
        if !mods.ctrl && !mods.alt && key != Key::Escape && let Some(js)=&mut self.js {js.note_user_input();}
        if self.keyboard_event("keydown", key, code, key_code, mods, repeat) {
            self.suppress_char = matches!(
                key,
                Key::Char(_) | Key::Space | Key::Plus | Key::Minus | Key::Unknown(_)
            );
            return true;
        }
        if self.handle_select_popup_key_down(key) {
            return true;
        }
        if key == Key::Escape
            && !mods.ctrl
            && !mods.alt
            && let Some(js) = &mut self.js
            && ferrum_js::forms::request_close_topmost_dialog(js)
        {
            self.needs_repaint = true;
            self.sync_input();
            return true;
        }
        if !mods.ctrl && !mods.alt && self.js.as_mut().is_some_and(|js|js.media_key(code)) {
            self.suppress_char=matches!(key,Key::Char(_)|Key::Space);
            self.needs_repaint=true;
            return true;
        }
        if mods.ctrl && !mods.alt && key == Key::Char('c') && !self.selected_text_str().is_empty() {
            let fallback = self.selected_text_str().to_owned();
            if let Some(js) = &mut self.js {
                let result = self.frames.with_children(js, |js| {
                    ferrum_js::clipboard_copy_event(js, false, &fallback)
                });
                if !result.prevented || result.modified {
                    let text = if result.modified || !result.plain.is_empty() {
                        result.plain
                    } else {
                        fallback
                    };
                    if !text.is_empty() {
                        set_clipboard(&self.http, &text);
                    }
                }
                self.sync_input();
                self.needs_repaint = true;
                return true;
            }
            self.copy_selected_text();
            return true;
        }
        if key == Key::Tab && !mods.ctrl && !mods.alt {
            return self.focus_next(mods.shift);
        }
        if matches!(key, Key::Enter | Key::Space) && !mods.ctrl && !mods.alt && !repeat
            && let Some(id) = self.interaction.focused
            && self.request_preferences(id)
        {
            self.suppress_char = key == Key::Space;
            return true;
        }
        if matches!(key, Key::Up | Key::Down)
            && self.interaction.focused.is_some()
            && self.needs_style_and_layout
        {
            // Caret line navigation needs geometry that includes edits from
            // the previous key in this frame.
            self.ensure_layout_inner();
        }
        if let Some(id) = self.interaction.focused
            && let Some(js) = &mut self.js
            && !ferrum_js::focus::is_actually_disabled(&js.doc, id)
        {
            if key != Key::Escape
                && let Some(host) = ferrum_js::content_editable::editing_host(js, id)
                && ferrum_js::content_editable::is_editing_host(js, host)
                && self.frames.with_children(js, |js| {
                    ferrum_js::content_editable::handle_key_with_layout(
                        js,
                        host,
                        key,
                        mods,
                        repeat,
                        self.layout.as_deref(),
                        self.zoom,
                    )
                })
            {
                self.sync_input();
                self.needs_repaint = true;
                return true;
            }
            if js
                .doc
                .as_element(id)
                .is_some_and(|el| matches!(el.input_kind(), ferrum_html::InputKind::Number))
                && number_key_relevant(key)
            {
                if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
                    return true;
                }
                match key {
                    Key::Up | Key::Down => {
                        let delta = if key == Key::Up { 1 } else { -1 };
                        let Some(mut preview) = js.doc.as_element(id).cloned() else {
                            return true;
                        };
                        if !preview.step_input_value(delta, true).unwrap_or(false) {
                            return true;
                        }
                        let new_value = preview.input_value.clone();
                        let canceled = self.frames.with_children(js, |js| {
                            dispatch_beforeinput_event(
                                js,
                                id,
                                "insertText",
                                Some(new_value),
                            )
                        });
                        if canceled || js.focused_node != Some(id) {
                            self.sync_input();
                            return true;
                        }
                        let changed = js
                            .doc
                            .as_element_mut(id)
                            .filter(|el| el.can_edit())
                            .and_then(|el| el.step_input_value(delta, true).ok())
                            .unwrap_or(false);
                        if changed {
                            js.doc.mark_tree_mutated(id);
                            self.frames.with_children(js, |js| {
                                ferrum_js::forms::changed(js, id);
                            });
                            self.sync_input();
                            self.bump_paint_epoch();
                            self.needs_repaint = true;
                        }
                        return true;
                    }
                    _ => {
                        let word = mods.ctrl && !mods.alt;
                        let input_type = number_delete_input_type(key, word);
                        let canceled = self.frames.with_children(js, |js| {
                            dispatch_beforeinput_event(js, id, input_type, None)
                        });
                        if canceled || js.focused_node != Some(id) {
                            self.sync_input();
                            return true;
                        }
                        let changed = js
                            .doc
                            .as_element_mut(id)
                            .filter(|el| el.can_edit())
                            .is_some_and(|el| delete_number_key(el, key, word));
                        if changed {
                            js.doc.mark_tree_mutated(id);
                            self.edited_field = Some(id);
                            self.frames.with_children(js, |js| {
                                dispatch_input_event(js, id, input_type, None);
                            });
                            self.sync_input();
                            self.needs_repaint = true;
                        }
                        return true;
                    }
                }
            }
            if let Some(edit) = special_key_edit(js, id, key) {
                if edit.mutate {
                    js.doc.mark_tree_mutated(id);
                }
                if edit.edited {
                    self.edited_field = Some(id);
                }
                if edit.event != SpecialEvent::None {
                    self.frames.with_children(js, |js| {
                        dispatch_special_event(js, id, edit);
                    });
                    self.sync_input();
                    if edit.event == SpecialEvent::InputAndChange {
                        self.bump_paint_epoch();
                    }
                    self.needs_repaint = true;
                } else if edit.mutate {
                    self.sync_input();
                    self.needs_repaint = true;
                }
                return true;
            }
            if let Some(el) = js.doc.as_element_mut(id) {
            if key == Key::Escape {
                self.frames.with_children(js, |js| {
                    move_focus(js, None, &mut self.edited_field);
                });
                self.sync_input();
                return true;
            }
            if el.is_text_control() {
                let (anchor, caret) = el.selection_ends();
                let range = el.selection_range();
                if mods.ctrl && !mods.alt {
                    match key {
                        Key::Char('a') => {
                            let before = el.selection;
                            el.selection = Some((0, el.input_value.len()));
                            if el.selection != before {
                                js.queue_select_event(id);
                            }
                            self.needs_repaint = true;
                            return true;
                        }
                        Key::Char('c' | 'x') => {
                            if el
                                .get_attr("type")
                                .is_some_and(|v| v.eq_ignore_ascii_case("password"))
                                || range.is_empty()
                            {
                                return true;
                            }
                            let cut = key == Key::Char('x');
                            let selected = el.input_value[range].to_owned();
                            let result = self.frames.with_children(js, |js| {
                                ferrum_js::clipboard_copy_event(js, cut, &selected)
                            });
                            let cut_target = result.cut_target;
                            let mut text_to_write: Option<String> = None;
                            if !result.prevented || result.modified {
                                let text = if result.modified || !result.plain.is_empty() {
                                    result.plain
                                } else {
                                    selected
                                };
                                if !text.is_empty() {
                                    text_to_write = Some(text);
                                }
                            }
                            let wrote = match text_to_write.as_deref() {
                                Some(text) => set_clipboard(&self.http, text),
                                None => false,
                            };
                            if !cut || result.prevented {
                                // A canceled cut leaves the deletion to the page;
                                // a copy only fails when it attempted a write and
                                // the host rejected it.
                                return text_to_write.is_none() || wrote;
                            }
                            // Explicit contract: Ctrl+X removes the selection only
                            // after the clipboard write succeeded and the default
                            // `deleteByCut` was not canceled. Otherwise the key is
                            // reported unhandled and the text stays in place.
                            // The deletion is bound to the target captured before
                            // the `cut` event and runs with child runtimes linked
                            // so event handlers can call same-origin iframes.
                            let deleted = wrote
                                && self.frames.with_children(js, |js| {
                                    ferrum_js::clipboard_default_cut_for(js, cut_target)
                                });
                            if deleted {
                                self.edited_field = Some(id);
                            }
                            self.sync_input();
                            if deleted {
                                self.needs_repaint = true;
                            }
                            return deleted;
                        }
                        Key::Char('v') => {
                            let can_edit = el.can_edit();
                            if can_edit
                                && let Some(text) = get_clipboard(&self.http)
                            {
                                let result = ferrum_js::clipboard_paste_event(js, &text, None);
                                if !result.prevented {
                                    self.edit(id, "insertFromPaste", &text, false);
                                }
                            }
                            return true;
                        }
                        _ => {}
                    }
                }
                if !mods.alt {
                    match key {
                        Key::Left | Key::Right | Key::Home | Key::End | Key::Up | Key::Down => {
                            let to = match key {
                                Key::Left | Key::Right if !mods.shift && !range.is_empty() => {
                                    if key == Key::Left {
                                        range.start
                                    } else {
                                        range.end
                                    }
                                }
                                Key::Left | Key::Right => next_position(
                                    &el.input_value,
                                    caret,
                                    key == Key::Right,
                                    mods.ctrl,
                                ),
                                Key::Up | Key::Down if el.get_attr("role") == Some("combobox") => {
                                    return true;
                                }
                                _ => line_position(&el.input_value, caret, key, mods.ctrl),
                            };
                            let before = el.selection;
                            el.selection = Some((if mods.shift { anchor } else { to }, to));
                            if el.selection != before {
                                js.queue_select_event(id);
                            }
                            self.needs_repaint = true;
                            return true;
                        }
                        Key::Backspace | Key::Delete => {
                            let kind = match (mods.ctrl, key == Key::Backspace) {
                                (true, true) => "deleteWordBackward",
                                (true, false) => "deleteWordForward",
                                (false, true) => "deleteContentBackward",
                                (false, false) => "deleteContentForward",
                            };
                            self.edit(id, kind, "", mods.ctrl);
                            return true;
                        }
                        Key::Enter => {
                            let multiline = el.tag_name == "textarea";
                            let search = el.get_attr("role") == Some("combobox");
                            let form = ferrum_js::forms::owner(&js.doc, id);
                            if multiline && (mods.shift || !search || form.is_none()) {
                                self.edit(id, "insertLineBreak", "\n", false);
                            } else if let Some(form) = form
                                && js.pending_navigation.is_none()
                            {
                                self.frames.with_children(js, |js| {
                                    if self.edited_field.take() == Some(id) {
                                        event(js, id, "change", true);
                                    }
                                    if js.pending_form.is_none() {
                                        ferrum_js::forms::implicit_submit(js, form);
                                    }
                                });
                                if let Some(req) = js.pending_form.take() {
                                    self.send_request(req, true, storage);
                                } else {
                                    self.sync_input();
                                }
                            }
                            return true;
                        }
                        Key::Space => return true,
                        _ => {}
                    }
                }
            } else if el.is_range_control()
                && !mods.ctrl
                && !mods.alt
                && matches!(
                    key,
                    Key::Left
                        | Key::Right
                        | Key::Up
                        | Key::Down
                        | Key::Home
                        | Key::End
                        | Key::PageUp
                        | Key::PageDown
                )
            {
                let spec = el.range_spec();
                let cur = el.range_value();
                let old_str = el.range_value_string();
                let rtl = self.styles.get(&id).is_some_and(|s| s.direction_rtl);
                let next_val = match key {
                    Key::Home => spec.min,
                    Key::End => spec.max,
                    Key::Left => spec.step_by(cur, if rtl { spec.step_delta() } else { -spec.step_delta() }),
                    Key::Right => spec.step_by(cur, if rtl { -spec.step_delta() } else { spec.step_delta() }),
                    Key::Down => spec.step_by(cur, -spec.step_delta()),
                    Key::Up => spec.step_by(cur, spec.step_delta()),
                    Key::PageDown => spec.step_by(cur, -spec.page_delta()),
                    Key::PageUp => spec.step_by(cur, spec.page_delta()),
                    _ => cur,
                };
                let new_str = spec.format(next_val);
                if new_str != old_str {
                    el.assign_value(new_str);
                    self.frames.with_children(js, |js| {
                        ferrum_js::forms::changed(js, id);
                    });
                    self.sync_input();
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                return true;
            } else if el.tag_name == "select"
                && !mods.ctrl
                && (matches!(key, Key::Space | Key::Enter) || (mods.alt && key == Key::Down))
            {
                self.open_select_popup(id);
                self.suppress_char = key == Key::Space;
                return true;
            } else if el.tag_name == "select"
                && matches!(key, Key::Down | Key::Up | Key::Home | Key::End)
            {
                let is_hidden = |node: NodeId| {
                    self.styles.get(&node).map_or_else(
                        || js.doc.as_element(node).is_some_and(|e| e.get_attr("hidden").is_some()),
                        |st| st.display == ferrum_css::Display::None,
                    )
                };
                let all_opts = ferrum_js::forms::options(&js.doc, id);
                let is_eligible = |n: NodeId| {
                    !ferrum_js::forms::disabled(&js.doc, n)
                        && !is_hidden(n)
                        && !js.doc.ancestors(n).into_iter().take_while(|&a| a != id).any(|a| {
                            js.doc
                                .as_element(a)
                                .is_some_and(|e| e.tag_name == "optgroup")
                                && is_hidden(a)
                        })
                };
                let current = ferrum_js::forms::selected(&js.doc, id);
                let cur_pos = all_opts.iter().position(|n| current.contains(n));
                let choice = match key {
                    Key::Home => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    Key::End => all_opts.iter().rev().copied().find(|&n| is_eligible(n)),
                    Key::Up => match cur_pos {
                        Some(pos) => all_opts[..pos].iter().rev().copied().find(|&n| is_eligible(n)),
                        None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    },
                    _ => match cur_pos {
                        Some(pos) => all_opts[pos + 1..].iter().copied().find(|&n| is_eligible(n)),
                        None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    },
                };
                if let Some(choice) = choice
                    && !current.contains(&choice)
                {
                    ferrum_js::forms::select_option(&mut js.doc, id, Some(choice));
                    self.frames.with_children(js, |js| {
                        ferrum_js::forms::changed(js, id);
                    });
                    self.sync_input();
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                return true;
            } else if matches!(key, Key::Enter | Key::Space) && !mods.alt && !mods.ctrl {
                let trigger = matches!(el.tag_name.as_str(), "button" | "input" | "summary")
                    || (el.tag_name == "a" && key == Key::Enter);
                if trigger {
                    self.frames.with_children(js, |js| {
                        let node = ferrum_js::wrap_dom_node(js, id);
                        if let Ok(ferrum_js::JsVal::Object(cb)) = js.get_prop(&node, "click") {
                            let _ = js.call_function(cb, node, &[]);
                        }
                    });
                    self.sync_input();
                    return true;
                }
            }
            }
        }
        // Native Ctrl+C/X/V defaults are browser-level user actions and are
        // intentionally NOT gated by Permissions-Policy clipboard-read/write:
        // that policy only governs the page-visible clipboard API (tested by
        // tests/page_input.rs::native_clipboard_shortcuts_are_not_blocked_by_permissions_policy).
        if mods.ctrl && !mods.alt && matches!(key, Key::Char('c' | 'x' | 'v')) {
            let fallback = self.selected_text_str().to_owned();
            let mut handled = false;
            let mut repaint = false;
            let mut cut_failed = false;
            if key == Key::Char('v') {
                if let Some(text) = get_clipboard(&self.http)
                    && let Some(js) = &mut self.js
                {
                    let result = ferrum_js::clipboard_paste_action(js, &text, None);
                    handled = result.handled;
                    repaint = result.inserted || result.prevented;
                }
            } else {
                let cut = key == Key::Char('x');
                let mut write_text = None;
                let mut should_delete = false;
                let mut cut_target = None;
                if let Some(js) = &mut self.js {
                    let result = self.frames.with_children(js, |js| {
                        ferrum_js::clipboard_copy_event(js, cut, &fallback)
                    });
                    cut_target = result.cut_target;
                    handled = if cut {
                        result.editable || result.prevented || result.modified
                    } else {
                        result.has_selection
                            || result.editable
                            || result.prevented
                            || result.modified
                    };
                    if handled {
                        if !result.prevented || result.modified {
                            let text = if result.modified || !result.plain.is_empty() {
                                result.plain
                            } else {
                                fallback
                            };
                            if !text.is_empty() {
                                write_text = Some(text);
                            }
                        }
                        should_delete = cut && result.editable && !result.prevented;
                    }
                }
                if handled {
                    // A cut removes the selection only after the clipboard
                    // write succeeded; a failed write must keep the content.
                    let wrote = match write_text {
                        Some(text) => set_clipboard(&self.http, &text),
                        None => false,
                    };
                    if should_delete {
                        // Explicit contract: Ctrl+X reports handled only if the
                        // cut completed. When the write failed or `beforeinput`
                        // canceled / moved the selection, the clipboard may
                        // already hold the text but the key is reported false.
                        // The deletion stays bound to the target captured before
                        // the `cut` event and runs with child runtimes linked.
                        cut_failed = !wrote;
                        if wrote && let Some(js) = &mut self.js {
                            cut_failed = !self.frames.with_children(js, |js| {
                                ferrum_js::clipboard_default_cut_for(js, cut_target)
                            });
                        }
                    }
                    repaint = true;
                }
            }
            if handled {
                self.sync_input();
                if repaint {
                    self.needs_repaint = true;
                }
                return !cut_failed;
            }
        }
        if mods.ctrl || mods.alt {
            return false;
        }
        let page_step = (self.viewport_h * 0.85).round().max(1.0);
        let delta = match key {
            Key::Down => 56.,
            Key::Up => -56.,
            Key::PageDown => page_step,
            Key::PageUp => -page_step,
            Key::Space => (if mods.shift { -1. } else { 1. }) * page_step,
            Key::Home => -1.0e8,
            Key::End => 1.0e8,
            _ => return false,
        };
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: self.viewport_w,
            height: self.viewport_h,
        };
        self.scroll_at_without_wheel(vp, self.viewport_w / 2., self.viewport_h / 2., 0., delta);
        true
    }

    fn mirror_key_target(js: &JsRuntime, realm: u16) -> Option<NodeId> {
        let doc_root = js.realm_doc_root(realm)?;
        if let Some(fid) = js.focused_node
            && js.doc.composed_root(fid) == doc_root
        {
            return Some(fid);
        }
        js.doc
            .child_ids(doc_root)
            .find(|&id| js.doc.as_element(id).is_some())
            .and_then(|html| {
                js.doc
                    .child_ids(html)
                    .find(|&id| js.doc.as_element(id).is_some_and(|e| e.tag_name == "body"))
            })
            .or(Some(doc_root))
    }

    fn mirror_focused_node(js: &JsRuntime, realm: u16) -> Option<NodeId> {
        let doc_root = js.realm_doc_root(realm)?;
        let fid = js.focused_node?;
        (js.doc.composed_root(fid) == doc_root).then_some(fid)
    }

    fn mirror_keyboard_event(
        &mut self,
        realm: u16,
        kind: &str,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        let cancelled = if let Some(target) = Self::mirror_key_target(js, realm) {
            // Deliberately leaves `allow_clipboard` false: in-heap iframe realms
            // must fail closed for the page-visible clipboard API even when the
            // parent document's policy would allow clipboard features.
            dispatch_dom_event(
                js,
                Some(target),
                DomEventInit {
                    event_type: kind.into(),
                    key: dom_key(key, mods.shift),
                    code: code.into(),
                    key_code,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    repeat,
                    bubbles: true,
                    cancelable: true,
                    ..Default::default()
                },
            )
        } else {
            false
        };
        js.doc.mark_dirty();
        js.leave_realm(prev);
        self.needs_repaint = true;
        cancelled
    }

    fn mirror_edit(
        &mut self,
        realm: u16,
        id: NodeId,
        kind: &str,
        insert: &str,
        word: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        let handled = (|| {
            if ferrum_js::content_editable::is_editing_host(js, id) {
                let changed =
                    ferrum_js::content_editable::apply_input(js, id, kind, insert, word);
                js.doc.mark_tree_mutated(id);
                return (true, changed);
            }
            let Some(el) = js.doc.as_element(id).filter(|el| el.can_edit()) else {
                return (false, false);
            };
            let text = el.prepare_input(insert);
            if !insert.is_empty() && text.is_empty() {
                return (true, false);
            }
            let data = if kind.starts_with("delete") || kind == "insertLineBreak" {
                None
            } else {
                Some(text.clone())
            };
            let data_transfer = if matches!(kind, "insertFromPaste" | "deleteByCut") {
                let value = if kind == "deleteByCut" {
                    js.doc
                        .as_element(id)
                        .map(|el| {
                            let r = el.selection_range();
                            el.input_value[r].to_owned()
                        })
                        .unwrap_or_default()
                } else {
                    text.clone()
                };
                Some(ferrum_js::clipboard_input_transfer(js, &value))
            } else {
                None
            };
            let cancelled = dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "beforeinput".into(),
                    input_type: kind.into(),
                    data: data.clone(),
                    bubbles: true,
                    cancelable: true,
                    data_transfer,
                    ..Default::default()
                },
            );
            if cancelled || js.focused_node != Some(id) {
                return (true, false);
            }
            let Some(el) = js.doc.as_element_mut(id).filter(|el| el.can_edit()) else {
                return (true, false);
            };
            let mut range = el.selection_range();
            if range.is_empty() && kind.starts_with("delete") {
                if kind.ends_with("Backward") {
                    range.start = next_position(&el.input_value, range.start, false, word);
                }
                if kind.ends_with("Forward") {
                    range.end = next_position(&el.input_value, range.end, true, word);
                }
            }
            if range.is_empty() && text.is_empty() {
                return (true, false);
            }
            let was_empty = el.input_value.is_empty();
            el.replace_range(range, &text);
            if matches!(
                el.input_kind(),
                ferrum_html::InputKind::Number | ferrum_html::InputKind::Temporal(_)
            ) {
                el.sanitize_after_paste();
            }
            let placeholder_toggled =
                was_empty != el.input_value.is_empty() && el.get_attr("placeholder").is_some();
            el.user_edited = true;
            self.edited_field = Some(id);
            js.doc.mark_tree_mutated(id);
            if placeholder_toggled {
                js.invalidate_child_layout(realm);
            }
            dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "input".into(),
                    input_type: kind.into(),
                    data,
                    bubbles: true,
                    data_transfer,
                    ..Default::default()
                },
            );
            (true, placeholder_toggled)
        })();
        js.leave_realm(prev);
        if handled.1 {
            self.needs_style_and_layout = true;
        }
        if handled.0 {
            self.needs_repaint = true;
        }
        handled.0
    }

    fn mirror_key_up(&mut self, realm: u16, key: Key, code: &str, key_code: u32, mods: Modifiers) {
        self.suppress_char = false;
        self.mirror_keyboard_event(realm, "keyup", key, code, key_code, mods, false);
    }

    fn mirror_char_input(&mut self, realm: u16, ch: char) -> bool {
        if std::mem::take(&mut self.suppress_char) || ch.is_control() {
            return false;
        }
        let decimal_comma = self.language.decimal_comma();
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(id) = Self::mirror_focused_node(js, realm) else {
            return false;
        };
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        if js
            .doc
            .as_element(id)
            .is_some_and(|el| matches!(el.input_kind(), ferrum_html::InputKind::Number))
        {
            if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
                js.leave_realm(prev);
                return true;
            }
            if ferrum_html::number_typing_char(ch, decimal_comma) {
                let canceled = dispatch_beforeinput_event(
                    js,
                    id,
                    "insertText",
                    Some(ch.to_string()),
                );
                if canceled || js.focused_node != Some(id) {
                    js.leave_realm(prev);
                    self.sync_input();
                    return true;
                }
                let changed = js
                    .doc
                    .as_element_mut(id)
                    .filter(|el| el.can_edit())
                    .is_some_and(|el| el.number_insert_char(ch, decimal_comma));
                if changed {
                    js.doc.mark_tree_mutated(id);
                    js.doc.mark_dirty();
                    dispatch_input_event(js, id, "insertText", Some(ch.to_string()));
                    js.leave_realm(prev);
                    self.edited_field = Some(id);
                    self.sync_input();
                    self.needs_repaint = true;
                } else {
                    js.leave_realm(prev);
                }
                return true;
            }
            js.leave_realm(prev);
            return true;
        }
        if let Some(edit) = special_char_edit(js, id, ch) {
            if edit.mutate {
                js.doc.mark_tree_mutated(id);
                js.doc.mark_dirty();
            }
            dispatch_special_event(js, id, edit);
            js.leave_realm(prev);
            if edit.edited {
                self.edited_field = Some(id);
            }
            if edit.mutate || edit.event != SpecialEvent::None {
                self.sync_input();
                self.needs_repaint = true;
            }
            return true;
        }
        js.leave_realm(prev);
        self.mirror_edit(realm, id, "insertText", ch.encode_utf8(&mut [0; 4]), false)
    }

    fn mirror_key_down(
        &mut self,
        realm: u16,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        self.suppress_char = false;
        if !mods.ctrl
            && !mods.alt
            && key != Key::Escape
            && let Some(js) = &mut self.js
        {
            js.note_user_input();
        }
        if self.mirror_keyboard_event(realm, "keydown", key, code, key_code, mods, repeat) {
            self.suppress_char = matches!(
                key,
                Key::Char(_) | Key::Space | Key::Plus | Key::Minus | Key::Unknown(_)
            );
            return true;
        }
        if self.handle_select_popup_key_down(key) {
            return true;
        }
        if key == Key::Escape
            && !mods.ctrl
            && !mods.alt
            && let Some(js) = &mut self.js
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let handled = ferrum_js::forms::request_close_topmost_dialog(js);
            js.leave_realm(prev);
            if handled {
                self.needs_repaint = true;
                self.sync_input();
                return true;
            }
        }
        if !mods.ctrl
            && !mods.alt
            && let Some(js) = &mut self.js
            && Self::mirror_focused_node(js, realm).is_some()
            && let Some(prev) = js.enter_active_realm(realm)
        {
            let handled = js.media_key(code);
            js.leave_realm(prev);
            if handled {
                self.suppress_char = matches!(key, Key::Char(_) | Key::Space);
                self.needs_repaint = true;
                return true;
            }
        }
        if mods.ctrl
            && !mods.alt
            && key == Key::Char('c')
            && !self.selected_text_str().is_empty()
            && !self.js.as_ref().is_some_and(|js| {
                Self::mirror_focused_node(js, realm)
                    .and_then(|id| js.doc.as_element(id))
                    .is_some_and(|el| el.is_text_control() && !el.selection_range().is_empty())
            })
        {
            self.copy_selected_text();
            return true;
        }
        if key == Key::Tab && !mods.ctrl && !mods.alt {
            return self.focus_next(mods.shift);
        }
        let Some(id) = self
            .js
            .as_ref()
            .and_then(|js| Self::mirror_focused_node(js, realm))
        else {
            return self.mirror_keyboard_scroll(realm, key, mods);
        };
        let Some(js) = &mut self.js else {
            return false;
        };
        if ferrum_js::focus::is_actually_disabled(&js.doc, id) {
            return self.mirror_keyboard_scroll(realm, key, mods);
        }
        if matches!(key, Key::Up | Key::Down)
            && !mods.alt
            && ferrum_js::content_editable::is_editing_host(js, id)
        {
            // Up/Down stay inside the editing host using the child realm's
            // published mirror layout instead of falling back to DOM order.
            js.ensure_child_layout(realm);
        }
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        if key == Key::Escape {
            move_focus(js, None, &mut self.edited_field);
            js.doc.mark_dirty();
            js.leave_realm(prev);
            let _ = self.sync_focus_from_js();
            self.needs_repaint = true;
            return true;
        }
        if ferrum_js::content_editable::is_editing_host(js, id) {
            let handled = ferrum_js::content_editable::handle_key_with_mirror_layout(
                js, id, realm, key, mods, repeat, self.zoom,
            );
            if handled {
                js.doc.mark_dirty();
                js.leave_realm(prev);
                self.sync_input();
                self.needs_repaint = true;
                return true;
            }
        }
        if js
            .doc
            .as_element(id)
            .is_some_and(|el| matches!(el.input_kind(), ferrum_html::InputKind::Number))
            && number_key_relevant(key)
        {
            if !js.doc.as_element(id).is_some_and(|el| el.can_edit()) {
                js.leave_realm(prev);
                return true;
            }
            match key {
                Key::Up | Key::Down => {
                    let delta = if key == Key::Up { 1 } else { -1 };
                    let Some(mut preview) = js.doc.as_element(id).cloned() else {
                        js.leave_realm(prev);
                        return true;
                    };
                    if !preview.step_input_value(delta, true).unwrap_or(false) {
                        js.leave_realm(prev);
                        return true;
                    }
                    let new_value = preview.input_value.clone();
                    let canceled =
                        dispatch_beforeinput_event(js, id, "insertText", Some(new_value));
                    if canceled || js.focused_node != Some(id) {
                        js.leave_realm(prev);
                        self.sync_input();
                        return true;
                    }
                    let changed = js
                        .doc
                        .as_element_mut(id)
                        .filter(|el| el.can_edit())
                        .and_then(|el| el.step_input_value(delta, true).ok())
                        .unwrap_or(false);
                    if changed {
                        js.doc.mark_tree_mutated(id);
                        js.doc.mark_dirty();
                        ferrum_js::forms::changed(js, id);
                        js.leave_realm(prev);
                        self.sync_input();
                        self.bump_paint_epoch();
                        self.needs_repaint = true;
                    } else {
                        js.leave_realm(prev);
                    }
                    return true;
                }
                _ => {
                    let word = mods.ctrl && !mods.alt;
                    let input_type = number_delete_input_type(key, word);
                    let canceled = dispatch_beforeinput_event(js, id, input_type, None);
                    if canceled || js.focused_node != Some(id) {
                        js.leave_realm(prev);
                        self.sync_input();
                        return true;
                    }
                    let changed = js
                        .doc
                        .as_element_mut(id)
                        .filter(|el| el.can_edit())
                        .is_some_and(|el| delete_number_key(el, key, word));
                    if changed {
                        js.doc.mark_tree_mutated(id);
                        js.doc.mark_dirty();
                        dispatch_input_event(js, id, input_type, None);
                        js.leave_realm(prev);
                        self.edited_field = Some(id);
                        self.sync_input();
                        self.needs_repaint = true;
                    } else {
                        js.leave_realm(prev);
                    }
                    return true;
                }
            }
        }
        if let Some(edit) = special_key_edit(js, id, key) {
            if edit.mutate {
                js.doc.mark_tree_mutated(id);
                js.doc.mark_dirty();
            }
            dispatch_special_event(js, id, edit);
            js.leave_realm(prev);
            if edit.edited {
                self.edited_field = Some(id);
            }
            if edit.mutate || edit.event != SpecialEvent::None {
                self.sync_input();
                if edit.event == SpecialEvent::InputAndChange {
                    self.bump_paint_epoch();
                }
                self.needs_repaint = true;
            }
            return true;
        }
        let control_info = js.doc.as_element(id).map(|el| {
            (
                el.is_text_control(),
                el.tag_name.clone(),
                el.get_attr("type")
                    .is_some_and(|v| v.eq_ignore_ascii_case("password")),
                el.get_attr("role") == Some("combobox"),
                el.can_edit(),
                el.selection_ends(),
                el.selection_range(),
                el.input_value.clone(),
            )
        });
        let Some((is_text, tag_name, is_password, is_combobox, can_edit, (anchor, caret), range, value)) =
            control_info
        else {
            js.leave_realm(prev);
            return false;
        };
        if is_text {
            if mods.ctrl && !mods.alt {
                match key {
                    Key::Char('a') => {
                        if let Some(el) = js.doc.as_element_mut(id) {
                            let before = el.selection;
                            el.selection = Some((0, el.input_value.len()));
                            if el.selection != before {
                                js.queue_select_event(id);
                            }
                        }
                        js.doc.mark_tree_mutated(id);
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Char('c' | 'x') => {
                        let eligible = !is_password && !range.is_empty();
                        let wrote = eligible && set_clipboard(&self.http, &value[range.clone()]);
                        let cut = key == Key::Char('x');
                        // Same contract as the top-level text control: the cut
                        // removes the selection only when the write succeeded
                        // and `deleteByCut` was not canceled. The page runs in
                        // this realm, so the default deletion uses the editing
                        // helper instead of `mirror_edit` (which reports a
                        // canceled `beforeinput` as handled). Bind the deletion
                        // to the target captured before the `cut` event.
                        let cut_target = if cut && eligible {
                            Some(ferrum_js::ClipboardCutTarget::Text {
                                node: id,
                                start: range.start,
                                end: range.end,
                            })
                        } else {
                            None
                        };
                        let deleted = cut
                            && wrote
                            && ferrum_js::clipboard_default_cut_for(js, cut_target);
                        js.leave_realm(prev);
                        if deleted {
                            self.edited_field = Some(id);
                        }
                        self.sync_input();
                        if deleted {
                            self.needs_repaint = true;
                        }
                        return if cut {
                            !eligible || deleted
                        } else {
                            !eligible || wrote
                        };
                    }
                    Key::Char('v') => {
                        js.leave_realm(prev);
                        if can_edit
                            && let Some(text) = get_clipboard(&self.http)
                        {
                            self.mirror_edit(realm, id, "insertFromPaste", &text, false);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            if !mods.alt {
                match key {
                    Key::Left | Key::Right | Key::Home | Key::End | Key::Up | Key::Down => {
                        let to = match key {
                            Key::Left | Key::Right if !mods.shift && !range.is_empty() => {
                                if key == Key::Left {
                                    range.start
                                } else {
                                    range.end
                                }
                            }
                            Key::Left | Key::Right => {
                                next_position(&value, caret, key == Key::Right, mods.ctrl)
                            }
                            Key::Up | Key::Down if is_combobox => {
                                js.leave_realm(prev);
                                return true;
                            }
                            _ => line_position(&value, caret, key, mods.ctrl),
                        };
                        if let Some(el) = js.doc.as_element_mut(id) {
                            let before = el.selection;
                            el.selection = Some((if mods.shift { anchor } else { to }, to));
                            if el.selection != before {
                                js.queue_select_event(id);
                            }
                        }
                        js.doc.mark_tree_mutated(id);
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Backspace | Key::Delete => {
                        let kind = match (mods.ctrl, key == Key::Backspace) {
                            (true, true) => "deleteWordBackward",
                            (true, false) => "deleteWordForward",
                            (false, true) => "deleteContentBackward",
                            (false, false) => "deleteContentForward",
                        };
                        js.leave_realm(prev);
                        self.mirror_edit(realm, id, kind, "", mods.ctrl);
                        return true;
                    }
                    Key::Enter => {
                        let multiline = tag_name == "textarea";
                        let form = ferrum_js::forms::owner(&js.doc, id);
                        if multiline && (mods.shift || !is_combobox || form.is_none()) {
                            js.leave_realm(prev);
                            self.mirror_edit(realm, id, "insertLineBreak", "\n", false);
                            return true;
                        }
                        if let Some(form) = form {
                            if self.edited_field.take() == Some(id) {
                                event(js, id, "change", true);
                            }
                            ferrum_js::forms::implicit_submit(js, form);
                            js.doc.mark_dirty();
                        }
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Space => {
                        js.leave_realm(prev);
                        return true;
                    }
                    _ => {}
                }
            }
        } else if js
            .doc
            .as_element(id)
            .is_some_and(|el| el.is_range_control())
            && !mods.ctrl
            && !mods.alt
            && matches!(
                key,
                Key::Left
                    | Key::Right
                    | Key::Up
                    | Key::Down
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
            )
        {
            let rtl = js.view.styles.get(&id).is_some_and(|s| s.direction_rtl);
            let changed = if let Some(el) = js.doc.as_element_mut(id) {
                let spec = el.range_spec();
                let cur = el.range_value();
                let old_str = el.range_value_string();
                let next_val = match key {
                    Key::Home => spec.min,
                    Key::End => spec.max,
                    Key::Left => spec.step_by(
                        cur,
                        if rtl {
                            spec.step_delta()
                        } else {
                            -spec.step_delta()
                        },
                    ),
                    Key::Right => spec.step_by(
                        cur,
                        if rtl {
                            -spec.step_delta()
                        } else {
                            spec.step_delta()
                        },
                    ),
                    Key::Down => spec.step_by(cur, -spec.step_delta()),
                    Key::Up => spec.step_by(cur, spec.step_delta()),
                    Key::PageDown => spec.step_by(cur, -spec.page_delta()),
                    Key::PageUp => spec.step_by(cur, spec.page_delta()),
                    _ => cur,
                };
                let new_str = spec.format(next_val);
                if new_str != old_str {
                    el.assign_value(new_str);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                js.doc.mark_tree_mutated(id);
                ferrum_js::forms::changed(js, id);
                self.needs_repaint = true;
            }
            js.leave_realm(prev);
            return true;
        } else if tag_name == "select"
            && !mods.ctrl
            && (matches!(key, Key::Space | Key::Enter) || (mods.alt && key == Key::Down))
        {
            js.leave_realm(prev);
            self.open_select_popup(id);
            self.suppress_char = key == Key::Space;
            return true;
        } else if tag_name == "select"
            && matches!(key, Key::Down | Key::Up | Key::Home | Key::End)
        {
            let is_hidden = |node: NodeId| {
                js.view.styles.get(&node).map_or_else(
                    || {
                        js.doc
                            .as_element(node)
                            .is_some_and(|e| e.get_attr("hidden").is_some())
                    },
                    |st| st.display == ferrum_css::Display::None,
                )
            };
            let all_opts = ferrum_js::forms::options(&js.doc, id);
            let is_eligible = |n: NodeId| {
                !ferrum_js::forms::disabled(&js.doc, n)
                    && !is_hidden(n)
                    && !js
                        .doc
                        .ancestors(n)
                        .into_iter()
                        .take_while(|&a| a != id)
                        .any(|a| {
                            js.doc
                                .as_element(a)
                                .is_some_and(|e| e.tag_name == "optgroup")
                                && is_hidden(a)
                        })
            };
            let current = ferrum_js::forms::selected(&js.doc, id);
            let cur_pos = all_opts.iter().position(|n| current.contains(n));
            let choice = match key {
                Key::Home => all_opts.iter().copied().find(|&n| is_eligible(n)),
                Key::End => all_opts.iter().rev().copied().find(|&n| is_eligible(n)),
                Key::Up => match cur_pos {
                    Some(pos) => all_opts[..pos].iter().rev().copied().find(|&n| is_eligible(n)),
                    None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                },
                _ => match cur_pos {
                    Some(pos) => all_opts[pos + 1..].iter().copied().find(|&n| is_eligible(n)),
                    None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                },
            };
            if let Some(choice) = choice
                && !current.contains(&choice)
            {
                ferrum_js::forms::select_option(&mut js.doc, id, Some(choice));
                ferrum_js::forms::changed(js, id);
                self.needs_repaint = true;
            }
            js.leave_realm(prev);
            return true;
        } else if matches!(key, Key::Enter | Key::Space) && !mods.alt && !mods.ctrl {
            let trigger = matches!(tag_name.as_str(), "button" | "input" | "summary")
                || (tag_name == "a" && key == Key::Enter);
            if trigger {
                let node = ferrum_js::wrap_dom_node(js, id);
                if let Ok(ferrum_js::JsVal::Object(cb)) = js.get_prop(&node, "click") {
                    let _ = js.call_function(cb, node, &[]);
                }
                js.doc.mark_dirty();
                js.leave_realm(prev);
                self.suppress_char = key == Key::Space;
                self.needs_repaint = true;
                return true;
            }
        }
        js.leave_realm(prev);
        self.mirror_keyboard_scroll(realm, key, mods)
    }
}
