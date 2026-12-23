//! Publish the painted layout and the same scroll offsets to CSSOM View.
//! All sizes here are in CSS pixels, irrespective of browser zoom.
use super::*;
use std::rc::Rc;

pub(super) fn publish(
    js: &mut JsRuntime,
    tree: &LayoutTree,
    styles: &Rc<HashMap<NodeId, ComputedStyle>>,
    offsets_x: &mut HashMap<NodeId, f32>,
    offsets: &mut HashMap<NodeId, f32>,
) {
    js.view
        .capture(&js.doc, &mut js.node_bounds, tree, Rc::clone(styles), &mut js.fonts);
    // Remember the map this tree was built with: script-side incremental
    // reflows diff their cascade against it (style-only flushes may have
    // refreshed `view.styles` past the tree in between).
    js.view.layout_styles = Rc::downgrade(styles);
    for (map, horizontal) in [(offsets_x, true), (offsets, false)] {
        map.retain(|&id, value| {
            let (x, y) = js.view.scroll_limits(id);
            let limit = if horizontal { x } else { y };
            *value = value.clamp(limit.min(0.), limit.max(0.));
            *value != 0.
        });
        let pending = &js.view.pending_elements;
        let current = if horizontal { &mut js.view.offsets_x } else { &mut js.view.offsets };
        current.retain(|id, _| pending.contains(id));
        for (&id, &v) in map.iter() {
            // Zero is represented by absence, including an explicit reset
            // that a script queued before the new layout was published.
            if !pending.contains(&id) {
                current.insert(id, v);
            }
        }
    }
    js.after_layout();
}

pub(super) fn copy_scroll(
    dst: &mut HashMap<NodeId, f32>,
    src: &HashMap<NodeId, f32>,
    id: NodeId,
) -> bool {
    let next = src.get(&id).copied().unwrap_or_default();
    if (dst.get(&id).copied().unwrap_or_default() - next).abs() <= 0.01 {
        return false;
    }
    if next != 0. {
        dst.insert(id, next);
    } else {
        dst.remove(&id);
    }
    true
}

pub(super) fn notify(js: &mut JsRuntime, target: Option<NodeId>) {
    js.queue_scroll_event(target);
}
