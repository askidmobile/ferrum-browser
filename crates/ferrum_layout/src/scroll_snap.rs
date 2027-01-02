//! CSS Scroll Snap geometry for the document viewport and inner scrollports.
//!
//! Snap positions are computed from the laid-out box tree, resolved
//! `scroll-padding`/`scroll-margin`, and the container's `scroll-snap-type`.
//! The wheel, smooth-scroll, and CSSOM scroll paths call this solver after
//! clamping a proposed offset to the achievable scroll range.

use crate::box_model::{LayoutNode, LayoutTree, Rect};
use ferrum_css::matrix::Affine;
use ferrum_css::style::{ScrollSnapAlign, SnapStrictness};
use ferrum_css::{ComputedStyle, LengthVal};
use ferrum_html::NodeId;

fn find_dom_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
    if node.dom_node == Some(id) {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_dom_node(child, id) {
            return Some(found);
        }
    }
    None
}

fn is_scroll_container(style: &ComputedStyle) -> bool {
    style.overflow_hidden || style.overflow_y_scrollable
}

fn node_local_transform(node: &LayoutNode) -> Affine {
    if !node.style.transforms.active() {
        return Affine::IDENTITY;
    }
    let bb = node.dims.border_box();
    let m = node.style.transforms.resolve(bb.width, bb.height);
    if m.a == 1.0 && m.b == 0.0 && m.c == 0.0 && m.d == 1.0 {
        return Affine::IDENTITY;
    }
    let (ox, oy) = node.style.transforms.pivot(bb.width, bb.height);
    Affine { e: 0.0, f: 0.0, ..m }.in_space(bb.x + ox, bb.y + oy, 1.0)
}

fn collect_snap_areas<'a>(
    node: &'a LayoutNode,
    parent_world: Affine,
    out: &mut Vec<(&'a LayoutNode, Affine)>,
) {
    for child in &node.children {
        let world = parent_world * node_local_transform(child);
        out.push((child, world));
        if is_scroll_container(&child.style) {
            // Descendants of a nested scrollport belong to that scrollport's
            // own snap context, not to the enclosing container.
            continue;
        }
        collect_snap_areas(child, world, out);
    }
}

fn resolve_padding(value: &LengthVal, extent: f32) -> f32 {
    match value {
        LengthVal::Auto | LengthVal::None => 0.0,
        other => other.resolve_or(extent, 0.0).max(0.0),
    }
}

fn max_right(node: &LayoutNode) -> f32 {
    let mut right = node.dims.border_box().right();
    for child in &node.children {
        right = right.max(max_right(child));
    }
    right
}

impl LayoutTree {
    /// Resolve the snapped scroll offset for `container` (`None` = document
    /// viewport) along physical axis `0 = x`, `1 = y`. `proposed` is the
    /// clamped target offset in CSS pixels, `current` the scroll offset before
    /// the operation, and `direction` its sign when known. Returns `proposed`
    /// unchanged when snapping is disabled or no snap position applies.
    pub fn snap_scroll_offset(
        &self,
        container: Option<NodeId>,
        axis: usize,
        proposed: f32,
        current: f32,
        direction: f32,
        enforce_stop: bool,
    ) -> f32 {
        self.snap_scroll_offset_inner(
            container,
            axis,
            proposed,
            current,
            direction,
            enforce_stop,
            false,
        )
    }

    /// Resolve a discrete (non-smooth) wheel scroll offset so a small delta
    /// away from a snap point advances to the next snap target instead of
    /// trapping at `current`.
    pub fn snap_wheel_offset(
        &self,
        container: Option<NodeId>,
        axis: usize,
        proposed: f32,
        current: f32,
        direction: f32,
        enforce_stop: bool,
    ) -> f32 {
        self.snap_scroll_offset_inner(
            container,
            axis,
            proposed,
            current,
            direction,
            enforce_stop,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn snap_scroll_offset_inner(
        &self,
        container: Option<NodeId>,
        axis: usize,
        proposed: f32,
        current: f32,
        direction: f32,
        enforce_stop: bool,
        wheel_directional: bool,
    ) -> f32 {
        let container_node = match container {
            Some(id) => match find_dom_node(&self.root, id) {
                Some(node) => node,
                None => return proposed,
            },
            None => &self.root,
        };
        let style = &container_node.style;
        if !style.scroll_snap_enabled_on_axis(axis) {
            return proposed;
        }
        let (client, limits) = match container {
            Some(id) => {
                let client = container_node.dims.padding_box();
                let limits = self
                    .dom_to_index
                    .get(&id)
                    .map(|&index| self.static_nodes[index].scroll_limits)
                    .unwrap_or((0.0, 0.0));
                let x_limits = (limits.0.min(0.0), limits.0.max(0.0));
                let y_limits = (limits.1.min(0.0), limits.1.max(0.0));
                (client, (x_limits, y_limits))
            }
            None => {
                let client = Rect {
                    x: 0.0,
                    y: 0.0,
                    width: self.viewport_width,
                    height: self.viewport_height,
                };
                let max_x = (max_right(&self.root) - self.viewport_width).max(0.0);
                let max_y = (self.content_height - self.viewport_height).max(0.0);
                (client, ((0.0, max_x), (0.0, max_y)))
            }
        };
        let (pad_start, pad_end) = if axis == 0 {
            (
                resolve_padding(&style.scroll_padding_left, client.width),
                resolve_padding(&style.scroll_padding_right, client.width),
            )
        } else {
            (
                resolve_padding(&style.scroll_padding_top, client.height),
                resolve_padding(&style.scroll_padding_bottom, client.height),
            )
        };
        let (client_start, client_end) = if axis == 0 {
            (client.x, client.right())
        } else {
            (client.y, client.bottom())
        };
        let snapport_start = client_start + pad_start;
        let snapport_end = client_end - pad_end;
        let snapport_size = (snapport_end - snapport_start).max(0.0);
        let (min_limit, max_limit) = if axis == 0 { limits.0 } else { limits.1 };
        // Flip start/end alignment along reversed progression axes: RTL inline
        // horizontal, vertical-rl/sideways-rl block, and reversed vertical inline.
        let reversed = if axis == 0 {
            if style.writing_mode.is_vertical() {
                matches!(
                    style.writing_mode,
                    ferrum_css::WritingMode::VerticalRl | ferrum_css::WritingMode::SidewaysRl
                )
            } else {
                style.direction_rtl
            }
        } else {
            style.writing_mode.is_vertical()
                && (style.direction_rtl
                    ^ matches!(style.writing_mode, ferrum_css::WritingMode::SidewaysLr))
        };

        let container_vertical = style.writing_mode.is_vertical();
        let mut areas = Vec::new();
        collect_snap_areas(container_node, Affine::IDENTITY, &mut areas);
        let mut candidates: Vec<(f32, bool)> = Vec::with_capacity(areas.len());
        let mut cover_ranges: Vec<(f32, f32)> = Vec::new();
        for (area, world) in areas {
            let align = area
                .style
                .scroll_snap_align_on_axis(axis, container_vertical);
            if align == ScrollSnapAlign::None {
                continue;
            }
            let bb = crate::stacking::mapped(area.dims.border_box(), world);
            let (area_start, area_end) = if axis == 0 {
                (
                    bb.x - area.style.scroll_margin_left,
                    bb.right() + area.style.scroll_margin_right,
                )
            } else {
                (
                    bb.y - area.style.scroll_margin_top,
                    bb.bottom() + area.style.scroll_margin_bottom,
                )
            };
            let cover_lo = area_start - snapport_start;
            let cover_hi = area_end - snapport_end;
            if cover_hi > cover_lo + 0.01 {
                cover_ranges.push((
                    cover_lo.clamp(min_limit, max_limit),
                    cover_hi.clamp(min_limit, max_limit),
                ));
            }
            let position = match (align, reversed) {
                (ScrollSnapAlign::Start, false) | (ScrollSnapAlign::End, true) => cover_lo,
                (ScrollSnapAlign::End, false) | (ScrollSnapAlign::Start, true) => cover_hi,
                (ScrollSnapAlign::Center, _) => {
                    (area_start + area_end) * 0.5 - (snapport_start + snapport_end) * 0.5
                }
                (ScrollSnapAlign::None, _) => continue,
            };
            candidates.push((
                position.clamp(min_limit, max_limit),
                area.style.scroll_snap_stop_always,
            ));
        }
        if candidates.is_empty() {
            return proposed;
        }
        candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut dedup: Vec<(f32, bool)> = Vec::with_capacity(candidates.len());
        for (position, always) in candidates {
            if let Some(last) = dedup.last_mut()
                && (last.0 - position).abs() < 0.01
            {
                last.1 |= always;
            } else {
                dedup.push((position, always));
            }
        }

        if enforce_stop {
            let dir = if proposed > current + 0.01 {
                1.0
            } else if proposed < current - 0.01 {
                -1.0
            } else {
                direction
            };
            if dir != 0.0 {
                let mut passed: Vec<&(f32, bool)> = dedup
                    .iter()
                    .filter(|entry| {
                        let position = (*entry).0;
                        if dir > 0.0 {
                            position > current + 0.01 && position <= proposed + 0.01
                        } else {
                            position < current - 0.01 && position >= proposed - 0.01
                        }
                    })
                    .collect();
                if dir < 0.0 {
                    passed.reverse();
                }
                if let Some(entry) = passed.into_iter().find(|entry| (*entry).1) {
                    return (*entry).0;
                }
            }
        }

        if cover_ranges
            .iter()
            .any(|&(lo, hi)| proposed >= lo - 0.01 && proposed <= hi + 0.01)
        {
            return proposed;
        }

        let mut best = dedup[0];
        let mut best_distance = (best.0 - proposed).abs();
        for &(position, always) in dedup.iter().skip(1) {
            let distance = (position - proposed).abs();
            if distance < best_distance - 0.01
                || ((distance - best_distance).abs() <= 0.01 && position < best.0)
            {
                best = (position, always);
                best_distance = distance;
            }
        }
        if wheel_directional {
            let dir = if proposed > current + 0.01 {
                1.0
            } else if proposed < current - 0.01 {
                -1.0
            } else {
                direction
            };
            let traps = (dir > 0.0 && best.0 <= current + 0.01)
                || (dir < 0.0 && best.0 >= current - 0.01);
            if traps {
                if style.scroll_snap_type.strictness == SnapStrictness::Proximity {
                    return proposed;
                }
                if dir > 0.0
                    && let Some(&next) = dedup.iter().find(|entry| entry.0 > current + 0.01)
                {
                    return next.0;
                }
                if dir < 0.0
                    && let Some(&prev) = dedup.iter().rev().find(|entry| entry.0 < current - 0.01)
                {
                    return prev.0;
                }
            }
        }
        if style.scroll_snap_type.strictness == SnapStrictness::Proximity
            && best_distance >= snapport_size * 0.5
        {
            return proposed;
        }
        best.0
    }
}
