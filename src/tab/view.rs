//! Publish the painted layout and the same scroll offsets to CSSOM View.
//! All sizes here are in CSS pixels, irrespective of browser zoom.
use super::*;
use std::rc::Rc;

pub(super) fn publish(
    js: &mut JsRuntime,
    tree: &LayoutTree,
    styles: &Rc<HashMap<NodeId, ComputedStyle>>,
    offsets: &mut HashMap<NodeId, f32>,
) {
    js.view
        .capture(&js.doc, &mut js.node_bounds, tree, Rc::clone(styles), &mut js.fonts);
    offsets.retain(|id, y| {
        let Some(m) = js.view.boxes.get(id) else {
            return false;
        };
        *y = (*y).min((m.scroll_height - m.client_height).max(0.));
        *y > 0.
    });
    js.view
        .offsets
        .retain(|id, _| js.view.pending_elements.contains(id));
    for (&id, &y) in offsets.iter() {
        js.view.offsets.entry(id).or_insert(y);
    }
    js.after_layout();
}

pub(super) fn notify(js: &mut JsRuntime, target: Option<NodeId>) {
    js.view_changed();
    let _ = dispatch_dom_event(
        js,
        target,
        DomEventInit {
            event_type: "scroll".into(),
            bubbles: false,
            ..Default::default()
        },
    );
}
