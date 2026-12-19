//! CSSOM View §9. Geometry is sampled from the current layout, in client
//! coordinates. A DOM range is live, but previously returned rects are not.
use super::{
    Document, JsRuntime, JsVal, NodeId, NodeKind, ObjId, ObjectKind, RangeState,
    ancestor_chain_from_root, common_ancestor, get_range_idx, next_node_following_subtree,
    next_node_in_tree_order,
};
use ferrum_css::style::{TextTransform, WhiteSpace};
use ferrum_layout::{Rect, TextRun};
use ferrum_net::unicode::breaks::grapheme_boundaries;
use ferrum_render::FontSystem;
use std::collections::{HashMap, HashSet};

pub(super) fn install(rt: &mut JsRuntime, range: ObjId) {
    let list = rt.alloc_plain_obj();
    let ctor = rt.alloc_native_fn("DOMRectList", |rt, _, _| {
        Err(rt.throw_str("TypeError: Illegal constructor"))
    });
    rt.set_prop_raw(ctor, "prototype", JsVal::Object(list));
    rt.set_hidden(list, "constructor", JsVal::Object(ctor));
    rt.set_hidden(list, "@@toStringTag", JsVal::str("DOMRectList"));
    rt.dom_interfaces.insert("DOMRectList", list);
    rt.set_global("DOMRectList", JsVal::Object(ctor));
    if let Some(iter) = rt.heap[rt.array_proto.0]
        .props
        .get("@@iterator")
        .map(|s| s.value.clone())
    {
        rt.set_hidden(list, "@@iterator", iter);
    }
    rt.set_native_method(list, "item", |rt, this, args| {
        let Some(index) = args.first() else {
            return Err(rt.throw_str("TypeError: DOMRectList.item requires an index"));
        };
        let i = JsVal::Number(rt.number_checked(index)?).to_u32();
        let value = rt.get_prop(&this, &i.to_string())?;
        Ok(if value.is_nullish() {
            JsVal::Null
        } else {
            value
        })
    });
    rt.set_native_method(range, "getClientRects", |rt, this, _| {
        let index = get_range_idx(rt, &this)?;
        let items = rects(rt, index).into_iter().map(|r| to_js(rt, r)).collect();
        Ok(rect_list(rt, items))
    });
    rt.set_native_method(range, "getBoundingClientRect", |rt, this, _| {
        let index = get_range_idx(rt, &this)?;
        let parts = rects(rt, index);
        let bounds = parts
            .iter()
            .copied()
            .filter(|r| r.width > 0. && r.height > 0.)
            .reduce(union)
            .or_else(|| parts.first().copied())
            .unwrap_or_default();
        Ok(to_js(rt, bounds))
    });
}

pub(crate) fn rect_list(rt: &mut JsRuntime, items: Vec<JsVal>) -> JsVal {
    let list = rt.alloc_obj(Some(rt.dom_interfaces["DOMRectList"]), ObjectKind::Ordinary);
    rt.set_hidden(list, "length", JsVal::Number(items.len() as f64));
    rt.heap[list.0].props.get_mut("length").unwrap().writable = false;
    for (index, value) in items.into_iter().enumerate() {
        let key = index.to_string();
        rt.set_prop_raw(list, &key, value);
        rt.heap[list.0].props.get_mut(&key).unwrap().writable = false;
    }
    JsVal::Object(list)
}

fn to_js(rt: &mut JsRuntime, rect: Rect) -> JsVal {
    crate::geometry::rect(rt, [rect.x, rect.y, rect.width, rect.height].map(f64::from))
}

fn union(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect {
        x,
        y,
        width: a.right().max(b.right()) - x,
        height: a.bottom().max(b.bottom()) - y,
    }
}

fn rects(rt: &mut JsRuntime, index: usize) -> Vec<Rect> {
    let r = rt.ranges[index].clone();
    let owner = rt.doc.nodes[r.start_container.0].owner_doc;
    if owner != rt.doc.root() {
        if let Some(realm) = rt.realms.active_realm_for_doc(owner) {
            return measure_in_realm(rt, &r, realm);
        }
        return crate::frames::live::range(rt, &r, measure).unwrap_or_default();
    }
    measure_in_realm(rt, &r, 0)
}

// Translate a DOM boundary into the first node to visit, or the first node
// after the range. A text endpoint participates even for a collapsed caret.
fn boundary(
    doc: &Document,
    root: NodeId,
    node: NodeId,
    offset: usize,
    end: bool,
) -> Option<NodeId> {
    if matches!(
        doc.nodes[node.0].kind,
        NodeKind::Text(_) | NodeKind::Comment(_)
    ) {
        return if end {
            next_node_following_subtree(doc, root, node)
        } else {
            Some(node)
        };
    }
    doc.child_ids(node)
        .nth(offset)
        .or_else(|| next_node_following_subtree(doc, root, node))
}

fn measure(rt: &mut JsRuntime, r: &RangeState) -> Vec<Rect> {
    measure_in_realm(rt, r, 0)
}

fn measure_in_realm(rt: &mut JsRuntime, r: &RangeState, realm: u16) -> Vec<Rect> {
    let start = r.start_container;
    let end = r.end_container;
    let doc_root = if realm == 0 {
        rt.doc.root()
    } else {
        let Some(root) = rt
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .map(|m| m.document_root)
        else {
            return Vec::new();
        };
        root
    };
    if rt.doc.composed_root(start) != doc_root
        || rt.doc.tree_root(start) != rt.doc.tree_root(end)
    {
        return Vec::new();
    }
    if realm == 0 {
        rt.flush_element_layout(start);
    } else {
        rt.flush_child_realm_layout(realm);
    }
    let scroll = rt.realms.scroll_pos_for(realm, rt.scroll_pos);
    let (layout, live_to_mirror, mirror_to_live, child_off_x, child_off_y) = if realm == 0 {
        let Some(layout) = rt.view.layout.clone() else {
            return Vec::new();
        };
        (layout, None, None, HashMap::new(), HashMap::new())
    } else {
        let Some((tree, l2m, m2l, _, _, _)) = rt.realms.hit_test_layout_for(realm) else {
            return Vec::new();
        };
        let mut off_x = HashMap::new();
        let mut off_y = HashMap::new();
        for (&live, &v) in &rt.view.offsets_x {
            if let Some(&mirror) = l2m.get(&live) {
                off_x.insert(mirror, v);
            }
        }
        for (&live, &v) in &rt.view.offsets {
            if let Some(&mirror) = l2m.get(&live) {
                off_y.insert(mirror, v);
            }
        }
        (
            std::rc::Rc::clone(tree),
            Some(l2m.clone()),
            Some(m2l.clone()),
            off_x,
            off_y,
        )
    };
    rt.with_realm(realm, |rt| {
        // Text editors frequently ask about a single character or caret.
        // Keep that path free of per-document maps and subtree scans.
        if start == end
            && let NodeKind::Text(text) = &rt.doc.nodes[start.0].kind
        {
            let match_node = match live_to_mirror.as_ref() {
                Some(map) => match map.get(&start) {
                    Some(&m) => m,
                    None => return Vec::new(),
                },
                None => start,
            };
            let mut span = TextSpan::new(text, r.start_offset, r.end_offset);
            let mut out = Vec::new();
            let axes = if realm == 0 {
                rt.view.scroll_axes()
            } else {
                ferrum_layout::ScrollAxes {
                    x: &child_off_x,
                    y: &child_off_y,
                }
            };
            for (_, rect) in layout.selected_text_rects(scroll, &axes, |run| {
                if run.text_node != match_node {
                    return None;
                }
                span.fragment(run, &mut rt.fonts)
            }) {
                append(&mut out, rect);
            }
            return out;
        }

    let root = common_ancestor(&rt.doc, start, end);
    let partial: HashSet<_> = ancestor_chain_from_root(&rt.doc, start)
        .into_iter()
        .chain(ancestor_chain_from_root(&rt.doc, end))
        .collect();
    let mut order = Vec::new();
    let mut text = HashMap::new();
    let mut by_node = HashMap::<NodeId, Vec<Rect>>::new();
    let stop = boundary(&rt.doc, root, end, r.end_offset, true);
    let mut cursor = boundary(&rt.doc, root, start, r.start_offset, false);
    while let Some(node) = cursor {
        if Some(node) == stop {
            break;
        }
        match &rt.doc.nodes[node.0].kind {
            NodeKind::Text(s) => {
                let lo = if node == start { r.start_offset } else { 0 };
                let hi = if node == end {
                    r.end_offset
                } else {
                    usize::MAX
                };
                if let Some(map) = live_to_mirror.as_ref() {
                    if let Some(&mirror_node) = map.get(&node) {
                        text.insert(mirror_node, TextSpan::new(s, lo, hi));
                        order.push(node);
                    }
                } else {
                    text.insert(node, TextSpan::new(s, lo, hi));
                    order.push(node);
                }
            }
            NodeKind::Element(_)
                if !partial.contains(&node)
                    && rt.doc.nodes[node.0]
                        .parent
                        .is_some_and(|p| partial.contains(&p))
                    && let Some((x, y, width, height)) = crate::view::rect(rt, node) =>
            {
                order.push(node);
                by_node.insert(
                    node,
                    vec![Rect {
                        x,
                        y,
                        width,
                        height,
                    }],
                );
            }
            _ => {}
        }
        cursor = next_node_in_tree_order(&rt.doc, root, node);
    }
    if !text.is_empty() {
        let axes = if realm == 0 {
            rt.view.scroll_axes()
        } else {
            ferrum_layout::ScrollAxes {
                x: &child_off_x,
                y: &child_off_y,
            }
        };
        for (node, rect) in layout.selected_text_rects(scroll, &axes, |run| {
            text.get_mut(&run.text_node)?.fragment(run, &mut rt.fonts)
        }) {
            let live_node = match mirror_to_live.as_ref() {
                Some(map) => match map.get(&node) {
                    Some(&l) => l,
                    None => continue,
                },
                None => node,
            };
            append(by_node.entry(live_node).or_default(), rect);
        }
    }
    let mut out = Vec::new();
    for id in order {
        if let Some(mut rects) = by_node.remove(&id) {
            out.append(&mut rects);
        }
    }
    out
    })
}

// Inline layout emits one run per word. Return a single contiguous rect
// for adjacent pieces of one text node on the same line.
fn append(out: &mut Vec<Rect>, rect: Rect) {
    if let Some(last) = out.last_mut()
        && (last.y - rect.y).abs() < 0.01
        && (last.height - rect.height).abs() < 0.01
        && rect.x <= last.right() + 0.25
        && rect.right() >= last.x - 0.25
    {
        *last = union(*last, rect);
    } else {
        out.push(rect);
    }
}

struct TextSpan<'a> {
    source: &'a str,
    from: usize,
    to: usize,
    cursor: usize,
    previous: Option<Rect>,
    emitted_caret: bool,
}
impl<'a> TextSpan<'a> {
    fn new(source: &'a str, start: usize, end: usize) -> Self {
        // DOM offsets count UTF-16 code units. Cover a whole typographic
        // character even if a boundary splits a surrogate pair or cluster.
        let (from, to) = if source.is_ascii() {
            (start.min(source.len()), end.min(source.len()))
        } else {
            let mut lo = 0;
            let mut hi = source.len();
            let mut units = 0;
            let mut prev = 0;
            for byte in grapheme_boundaries(source) {
                units += crate::value::JsString::utf16_len_str(&source[prev..byte]);
                if units <= start {
                    lo = byte;
                }
                if units >= end {
                    hi = byte;
                    break;
                }
                prev = byte;
            }
            (lo, if start == end { lo } else { hi })
        };
        Self {
            source,
            from,
            to,
            cursor: 0,
            previous: None,
            emitted_caret: false,
        }
    }

    fn fragment(&mut self, run: &TextRun, fonts: &mut FontSystem) -> Option<Rect> {
        if self.emitted_caret || self.cursor > self.to || run.text.is_empty() {
            return None;
        }
        let gap = self.cursor;
        let remaining = &self.source[gap..];
        let text = if run.style.white_space == WhiteSpace::Pre {
            remaining.trim_start_matches(['\r', '\n'])
        } else {
            remaining.trim_start_matches(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n' | '\x0c'))
        };
        let base = self.source.len() - text.len();
        let (end, lo, hi) = if text.starts_with(&run.text) {
            let end = base + run.text.len();
            (
                end,
                self.from.clamp(base, end) - base,
                self.to.clamp(base, end) - base,
            )
        } else {
            self.transformed(run, base)
        };
        self.cursor = end;
        let (ascent, descent) = fonts.font_vertical_metrics(
            &run.style.font_family,
            run.style.font_size,
            run.style.font_weight,
            run.style.italic,
        );
        let full = Rect {
            y: run.baseline_y - ascent,
            height: (ascent - descent).max(0.),
            ..run.rect
        };
        let previous = self.previous.replace(full);
        let caret = self.from == self.to;
        let space = previous.filter(|p| {
            gap < base && self.from < base && self.to > gap && (p.y - full.y).abs() < 0.01
        });
        if caret {
            let trailing = self.from > end && self.source[end..].trim().is_empty();
            if self.from < gap || (self.from > end && !trailing) {
                return None;
            }
            self.emitted_caret = true;
        } else if lo >= hi && space.is_none() {
            return None;
        }
        let mut x = |at: usize| {
            if at == 0 {
                return full.x;
            }
            if at == run.text.len() {
                return full.right();
            }
            full.x
                + fonts
                    .measure_style(&run.text[..at], &run.style)
                    .clamp(0., full.width.max(0.))
        };
        let left = if !caret && let Some(p) = space {
            p.right()
        } else {
            x(lo)
        };
        let right = if caret { left } else { x(hi) };
        Some(Rect {
            x: left,
            width: (right - left).max(0.),
            ..full
        })
    }

    // Tabs in preserved whitespace and case transformations can change
    // byte and scalar counts. Walk the source and painted text in tandem.
    fn transformed(&self, run: &TextRun, base: usize) -> (usize, usize, usize) {
        let mut source = base;
        let mut displayed = 0;
        let mut glyphs = run.text.chars();
        let (mut lo, mut hi) = (0, 0);
        let mut capitalize = self.source[..base]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        for ch in self.source[base..].chars() {
            if displayed == run.text.len() {
                break;
            }
            let count = match run.style.text_transform {
                _ if ch == '\t' => 4,
                TextTransform::Uppercase => ch.to_uppercase().count(),
                TextTransform::Lowercase => ch.to_lowercase().count(),
                TextTransform::Capitalize if capitalize => ch.to_uppercase().count(),
                _ => 1,
            };
            capitalize = ch.is_whitespace();
            source += ch.len_utf8();
            for c in glyphs.by_ref().take(count) {
                displayed += c.len_utf8();
            }
            if source <= self.from {
                lo = displayed;
            }
            if source <= self.to {
                hi = displayed;
            }
        }
        (source, lo, hi)
    }
}
