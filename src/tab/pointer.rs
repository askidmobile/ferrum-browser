//! Mouse pointer boundaries for a single document. Keep paths, not just the
//! hit node: transitions between descendants must not leave their container.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Location {
    pub vp: Rect,
    pub x: f32,
    pub y: f32,
    pub mods: Modifiers,
}

#[derive(Default)]
pub(super) struct Pointer {
    path: Vec<NodeId>, // target first, through slots and shadow hosts
    pub(super) last: Option<Location>,
    child: Option<NodeId>,
    pub retest: bool,
    retest_after: Option<std::time::Instant>,
    last_scroll_at: Option<std::time::Instant>,
    pub suppress_mouse: bool,
}

impl Pointer {
    pub(super) fn request_retest(&mut self) {
        self.retest = true;
        self.retest_after = None;
    }

    /// Retests immediately on an isolated scroll (preserving synchronous CSSOM/input
    /// expectations on a single scroll step), while debouncing hover/cascade work by
    /// `delay` during continuous rapid scrolling until scrolling stops.
    pub(super) fn defer_retest(&mut self, delay: std::time::Duration) {
        let now = std::time::Instant::now();
        let rapid_scroll = self.last_scroll_at.is_some_and(|prev| {
            now.saturating_duration_since(prev) < std::time::Duration::from_millis(250)
        });
        self.last_scroll_at = Some(now);
        self.retest = true;
        if rapid_scroll {
            self.retest_after = Some(now + delay);
        } else {
            self.retest_after = None;
        }
    }

    pub(super) fn schedule_retest_after(&mut self, deadline: std::time::Instant) {
        self.last_scroll_at = Some(std::time::Instant::now());
        self.retest = true;
        self.retest_after = Some(deadline);
    }

    pub(super) fn has_pending_retest(&self) -> bool {
        self.retest && self.last.is_some()
    }

    #[inline]
    pub(super) fn top_node(&self) -> Option<NodeId> {
        self.path.first().copied()
    }
}

impl Location {
    fn client(self, zoom: f32) -> (f32, f32) {
        ((self.x - self.vp.x) / zoom, (self.y - self.vp.y) / zoom)
    }
    fn init(self, tab: &Tab, hit: Option<&HitResult>) -> DomEventInit {
        let (x, y) = self.client(tab.zoom);
        DomEventInit {
            client_x: x,
            client_y: y,
            offset_x: hit.map_or(x, |h| h.offset_x),
            offset_y: hit.map_or(y, |h| h.offset_y),
            buttons: tab.mouse_buttons_mask,
            ctrl_key: self.mods.ctrl,
            shift_key: self.mods.shift,
            alt_key: self.mods.alt,
            ..Default::default()
        }
    }
}

pub(super) fn boundaries(
    js: &mut JsRuntime,
    before: &[NodeId],
    after: &[NodeId],
    init: &DomEventInit,
    offset_for: impl Fn(&JsRuntime, NodeId, f32, f32) -> Option<(f32, f32)>,
) {
    let from = before.first().copied();
    let to = after.first().copied();
    let shared = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    for (out, leave, over, enter, button) in [
        (
            "pointerout",
            "pointerleave",
            "pointerover",
            "pointerenter",
            -1,
        ),
        ("mouseout", "mouseleave", "mouseover", "mouseenter", 0),
    ] {
        let mut emit = |id: NodeId, name: &str, related: Option<NodeId>, bubbles: bool| {
            if !js.pointer_event_observed(id, name, bubbles) {
                return;
            }
            let mut event = DomEventInit {
                event_type: name.into(),
                related_target: related,
                bubbles,
                cancelable: bubbles,
                button,
                ..init.clone()
            };
            if Some(id) != to
                && let Some((ox, oy)) = offset_for(js, id, event.client_x, event.client_y)
            {
                event.offset_x = ox;
                event.offset_y = oy;
            }
            dispatch_dom_event(js, Some(id), event);
        };
        if from != to
            && let Some(id) = from
        {
            emit(id, out, to, true);
        }
        for &id in &before[..before.len() - shared] {
            emit(id, leave, to, false);
        }
        if from != to
            && let Some(id) = to
        {
            emit(id, over, from, true);
        }
        for &id in after[..after.len() - shared].iter().rev() {
            emit(id, enter, from, false);
        }
    }
}

impl Tab {
    fn update_path(&mut self, target: Option<NodeId>, event: &DomEventInit) {
        let Some(js) = &self.js else { return };
        let path: Vec<_> = target
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(js.doc.event_path(id, true)))
            .filter(|&id| js.doc.as_element(id).is_some())
            .collect();
        if path == self.pointer.path {
            return;
        }
        let old = std::mem::replace(&mut self.pointer.path, path);
        self.interaction.hovered.clear();
        self.interaction
            .hovered
            .extend(self.pointer.path.iter().copied());
        if self.stylesheets_use_hover() {
            for &id in &old {
                if !self.pointer.path.contains(&id) && !self.hover_changed_nodes.contains(&id) {
                    self.hover_changed_nodes.push(id);
                }
            }
            for &id in &self.pointer.path {
                if !old.contains(&id) && !self.hover_changed_nodes.contains(&id) {
                    self.hover_changed_nodes.push(id);
                }
            }
            self.hover_style_dirty = true;
        }
        let layout = self.layout.as_deref();
        let scroll_x = self.scroll_x;
        let scroll_y = self.scroll_y;
        let zoom = self.zoom;
        let elem_scroll_x = &self.elem_scroll_x;
        let elem_scroll_y = &self.elem_scroll_y;
        let js = self.js.as_mut().unwrap();
        js.view
            .sources
            .interaction
            .hovered
            .clone_from(&self.interaction.hovered);
        if self.hover_style_dirty {
            // Synchronous `getComputedStyle`/geometry reads inside the
            // pointerover/mouseover handlers must not reuse the pre-hover
            // style or layout snapshot.
            js.view.invalidate_interaction_styles();
        }
        boundaries(js, &old, &self.pointer.path, event, |rt, nid, cx, cy| {
            Self::local_offset_for_node(
                layout,
                scroll_x,
                scroll_y,
                zoom,
                elem_scroll_x,
                elem_scroll_y,
                rt,
                nid,
                cx,
                cy,
            )
        });
        if js.dom_mutated {
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
    }

    pub(super) fn leave_child(&mut self, next: Option<NodeId>) {
        let old = std::mem::replace(&mut self.pointer.child, next);
        if let Some(old) = old
            && next != Some(old)
            && self.frames.has_child(old)
        {
            if self.frames.is_visual_mirror(old) {
                self.mirror_leave_pointer();
            }
            self.in_frame(old, |child| child.leave_pointer());
            self.needs_repaint = true;
        } else if next.is_none() && self.frames.mirror_pointer.realm.is_some() {
            self.mirror_leave_pointer();
            self.needs_repaint = true;
        }
    }

    pub(super) fn leave_pointer(&mut self) {
        self.leave_child(None);
        self.set_active_node(None);
        if let Some(last) = self.pointer.last.take() {
            // Never expose the pointer's location in browser controls to a document.
            self.update_path(None, &last.init(self, None));
        }
        if let Some(js) = &mut self.js
            && !js.has_any_pointer_capture(1)
        {
            js.set_pointer_active(1, false, self.mouse_buttons_mask != 0);
        }
        self.pointer.retest = false;
        self.pointer.retest_after = None;
        if self.hovered_link.take().is_some() {
            self.needs_repaint = true;
        }
        if self.hover_style_dirty && !self.needs_style_and_layout {
            self.apply_hover_styles();
        }
    }

    pub(super) fn point(
        &mut self,
        loc: Location,
        hit: Option<&HitResult>,
        child: Option<NodeId>,
        moving: bool,
    ) {
        let mut event = loc.init(self, hit);
        let captured = if let Some(js) = &mut self.js {
            js.set_pointer_active(1, true, self.mouse_buttons_mask != 0);
            js.process_pending_pointer_capture(1, &event)
        } else {
            None
        };
        let eff_child = if captured.is_some() { None } else { child };
        self.leave_child(eff_child);
        let previous = self.pointer.last.replace(loc);
        self.pointer.retest = false;
        self.pointer.retest_after = None;
        let Some(js) = self.js.as_ref() else { return };
        if let Some(cap) = captured
            && let Some((ox, oy)) = Self::local_offset_for_node(
                self.layout.as_deref(),
                self.scroll_x,
                self.scroll_y,
                self.zoom,
                &self.elem_scroll_x,
                &self.elem_scroll_y,
                js,
                cap,
                event.client_x,
                event.client_y,
            )
        {
            event.offset_x = ox;
            event.offset_y = oy;
        }
        let target = captured
            .or_else(|| hit.map(|h| h.node))
            .or_else(|| js.doc.document_element());
        self.update_path(target, &event);
        if eff_child.is_some() {
            if self.hover_style_dirty && !self.needs_style_and_layout {
                self.apply_hover_styles();
            }
            return;
        }
        let next_link = if captured.is_some() {
            None
        } else {
            hit.and_then(|h| h.link_href.as_ref()).map(|href| {
                self.resolve_base_url
                    .join(href)
                    .map(|url| url.to_string())
                    .unwrap_or_else(|_| href.clone())
            })
        };
        if next_link != self.hovered_link {
            self.hovered_link = next_link;
            self.needs_repaint = true;
        }
        if !moving {
            if self.hover_style_dirty && !self.needs_style_and_layout {
                self.apply_hover_styles();
            }
            return;
        }
        if let Some(old) = previous {
            let (x, y) = old.client(self.zoom);
            event.movement = (event.client_x - x, event.client_y - y);
        }
        let Some(js) = &mut self.js else { return };
        for (name, button) in [("pointermove", -1), ("mousemove", 0)] {
            if button == 0 && self.pointer.suppress_mouse {
                continue;
            }
            if target.is_some_and(|id| !js.pointer_event_observed(id, name, true)) {
                continue;
            }
            dispatch_dom_event(
                js,
                target,
                DomEventInit {
                    event_type: name.into(),
                    bubbles: true,
                    cancelable: true,
                    button,
                    ..event.clone()
                },
            );
        }
        if js.dom_mutated {
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
        if self.hover_style_dirty && !self.needs_style_and_layout {
            self.apply_hover_styles();
        }
    }

    // Coalesce layout changes between frames. Hit-testing after a scroll or
    // reflow may cross a boundary even when the mouse hasn't moved.
    pub(super) fn retest_pointer(&mut self) {
        if !self.pointer.retest || !self.page_visible {
            return;
        }
        if self
            .pointer
            .retest_after
            .is_some_and(|deadline| std::time::Instant::now() < deadline)
        {
            return;
        }
        self.pointer.retest = false;
        self.pointer.retest_after = None;
        let Some(loc) = self.pointer.last else { return };
        let frame = self.frame_at(loc.vp, loc.x, loc.y);
        let hit = self.hit_test(loc.vp, loc.x, loc.y);
        self.point(loc, hit.as_ref(), frame.map(|f| f.0), false);
        if let Some((id, vp, x, y)) = frame {
            if self.frames.is_visual_mirror(id) {
                self.mirror_retest_pointer(id, vp, x, y, loc.mods);
            } else {
                self.in_frame(id, |child| {
                    child.pointer.last = Some(Location {
                        vp,
                        x,
                        y,
                        mods: loc.mods,
                    });
                    child.pointer.retest = true;
                });
            }
        }
    }
}
