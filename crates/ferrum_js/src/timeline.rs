//! Runtime resolution of CSS scroll-driven animation timelines.
//! Geometry is read from the current layout snapshot and CSSOM View scroll
//! offsets; the pure range arithmetic lives in `ferrum_css::timeline`.
use crate::JsRuntime;
use ferrum_css::style::{ComputedStyle, Overflow};
use ferrum_css::timeline::{
    TimelineAxis, TimelineReference, ScrollTimelineSpec, ViewRangeGeometry, ViewTimelineInset,
    active_progress,
};
use ferrum_html::NodeId;

#[derive(Clone, Debug)]
pub(crate) enum ResolvedTimeline {
    Inactive,
    Scroll {
        scroller: Option<NodeId>,
        axis: TimelineAxis,
    },
    View {
        scroller: Option<NodeId>,
        subject: NodeId,
        axis: TimelineAxis,
        inset: ViewTimelineInset,
    },
}

fn parent_of(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    rt.doc
        .assigned_slot(node)
        .or_else(|| rt.doc.nodes.get(node.0).and_then(|n| n.parent))
        .or_else(|| rt.doc.shadow(node).map(|root| root.host))
}

fn root_writing_mode(rt: &JsRuntime) -> ferrum_css::WritingMode {
    rt.doc
        .document_element()
        .and_then(|id| rt.view.styles.get(&id))
        .map(|s| s.writing_mode)
        .unwrap_or_default()
}
fn scrollable(overflow: Overflow) -> bool {
    matches!(overflow, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
}
fn scrollable_axis(style: &ComputedStyle, axis: TimelineAxis) -> bool {
    if axis.horizontal(style.writing_mode) {
        scrollable(style.overflow_x)
    } else {
        scrollable(style.overflow_y)
    }
}

fn normalize_scroller(rt: &JsRuntime, node: NodeId) -> Option<NodeId> {
    if rt.doc.document_element() == Some(node) {
        None
    } else {
        Some(node)
    }
}

fn nearest_scroller(rt: &JsRuntime, from: NodeId) -> Option<NodeId> {
    let mut cur = parent_of(rt, from);
    let mut steps = 0usize;
    while let Some(node) = cur {
        if let Some(style) = rt.view.styles.get(&node)
            && (scrollable(style.overflow_x) || scrollable(style.overflow_y))
        {
            return normalize_scroller(rt, node);
        }
        steps += 1;
        if steps > 512 {
            break;
        }
        cur = parent_of(rt, node);
    }
    None
}

fn find_name_index(names: &[Option<String>], target: &str) -> Option<usize> {
    names
        .iter()
        .enumerate()
        .rev()
        .find(|(_, item)| item.as_deref().is_some_and(|n| n == target))
        .map(|(idx, _)| idx)
}

fn cycle_axis(axes: &[TimelineAxis], idx: usize) -> TimelineAxis {
    if axes.is_empty() {
        TimelineAxis::Block
    } else {
        axes[idx % axes.len()]
    }
}

fn cycle_inset(insets: &[ViewTimelineInset], idx: usize) -> ViewTimelineInset {
    if insets.is_empty() {
        ViewTimelineInset::default()
    } else {
        insets[idx % insets.len()].clone()
    }
}

fn find_named(rt: &JsRuntime, target: NodeId, name: &str) -> ResolvedTimeline {
    let mut cur = Some(target);
    let mut steps = 0usize;
    while let Some(node) = cur {
        if let Some(style) = rt.view.styles.get(&node) {
            if let Some(idx) = find_name_index(&style.scroll_timeline_names, name) {
                return ResolvedTimeline::Scroll {
                    scroller: normalize_scroller(rt, node),
                    axis: cycle_axis(&style.scroll_timeline_axes, idx),
                };
            }
            if let Some(idx) = find_name_index(&style.view_timeline_names, name) {
                return ResolvedTimeline::View {
                    scroller: nearest_scroller(rt, node),
                    subject: node,
                    axis: cycle_axis(&style.view_timeline_axes, idx),
                    inset: cycle_inset(&style.view_timeline_insets, idx),
                };
            }
        }
        steps += 1;
        if steps > 512 {
            break;
        }
        cur = parent_of(rt, node);
    }
    ResolvedTimeline::Inactive
}

fn find_named_scroller(rt: &JsRuntime, target: NodeId, name: &str) -> Option<NodeId> {
    let mut cur = Some(target);
    let mut steps = 0usize;
    while let Some(node) = cur {
        if let Some(style) = rt.view.styles.get(&node)
            && find_name_index(&style.scroll_timeline_names, name).is_some()
        {
            return Some(node);
        }
        steps += 1;
        if steps > 512 {
            break;
        }
        cur = parent_of(rt, node);
    }
    None
}

fn resolve_scroller(
    rt: &JsRuntime,
    target: NodeId,
    scroller: &ferrum_css::timeline::ScrollScroller,
) -> Option<Option<NodeId>> {
    use ferrum_css::timeline::ScrollScroller;
    Some(match scroller {
        ScrollScroller::Root => None,
        ScrollScroller::SelfEl => normalize_scroller(rt, target),
        ScrollScroller::Auto | ScrollScroller::Nearest => nearest_scroller(rt, target),
        ScrollScroller::Named(name) => {
            normalize_scroller(rt, find_named_scroller(rt, target, name)?)
        }
    })
}

pub(crate) fn resolve(
    rt: &JsRuntime,
    target: NodeId,
    reference: &TimelineReference,
) -> ResolvedTimeline {
    match reference {
        TimelineReference::Auto | TimelineReference::None => ResolvedTimeline::Inactive,
        TimelineReference::Named(name) => find_named(rt, target, name),
        TimelineReference::Scroll { scroller, axis } => {
            let Some(scroller) = resolve_scroller(rt, target, scroller) else {
                return ResolvedTimeline::Inactive;
            };
            ResolvedTimeline::Scroll {
                scroller,
                axis: (*axis).unwrap_or(TimelineAxis::Block),
            }
        }
        TimelineReference::View {
            scroller,
            axis,
            inset,
        } => {
            let Some(scroller) = resolve_scroller(rt, target, scroller) else {
                return ResolvedTimeline::Inactive;
            };
            ResolvedTimeline::View {
                scroller,
                subject: target,
                axis: (*axis).unwrap_or(TimelineAxis::Block),
                inset: inset.clone(),
            }
        }
    }
}

fn node_rect_in_viewport(rt: &JsRuntime, node: NodeId) -> Option<ferrum_layout::Rect> {
    let scroll = rt.realms.scroll_pos_for(0, rt.scroll_pos);
    if let Some(tree) = rt.view.layout.as_ref()
        && let Some(rect) = tree.node_border_box_in_viewport(
            node,
            scroll.0,
            scroll.1,
            Some(&rt.view.scroll_axes()),
        )
    {
        return Some(rect);
    }
    let &(x, y, width, height) = rt.node_bounds.get(&node)?;
    Some(ferrum_layout::Rect {
        x: x - scroll.0,
        y: y - scroll.1,
        width,
        height,
    })
}

struct ScrollMetrics {
    fraction: f32,
    max: f32,
}

fn scroll_metrics(
    rt: &JsRuntime,
    scroller: Option<NodeId>,
    axis: TimelineAxis,
) -> Option<ScrollMetrics> {
    let scroller = scroller.and_then(|id| normalize_scroller(rt, id));
    match scroller {
        None => {
            let vp = rt.viewport_size;
            let content = rt.view.content_size;
            let scroll = rt.realms.scroll_pos_for(0, rt.scroll_pos);
            let (offset, max) = if axis.horizontal(root_writing_mode(rt)) {
                (scroll.0, (content.0 - vp.0).max(0.0))
            } else {
                (scroll.1, (content.1 - vp.1).max(0.0))
            };
            if max <= 0.0 {
                return None;
            }
            Some(ScrollMetrics {
                fraction: (offset / max).clamp(0.0, 1.0),
                max,
            })
        }
        Some(id) => {
            let style = rt.view.styles.get(&id)?;
            if !scrollable_axis(style, axis) {
                return None;
            }
            let (limit_x, limit_y) = rt.view.scroll_limits(id);
            if axis.horizontal(style.writing_mode) {
                let offset = rt.view.offsets_x.get(&id).copied().unwrap_or(0.0);
                if limit_x < 0.0 {
                    let span = -limit_x;
                    Some(ScrollMetrics {
                        fraction: ((-offset) / span).clamp(0.0, 1.0),
                        max: span,
                    })
                } else if limit_x > 0.0 {
                    Some(ScrollMetrics {
                        fraction: (offset / limit_x).clamp(0.0, 1.0),
                        max: limit_x,
                    })
                } else {
                    None
                }
            } else {
                let offset = rt.view.offsets.get(&id).copied().unwrap_or(0.0);
                if limit_y < 0.0 {
                    let span = -limit_y;
                    Some(ScrollMetrics {
                        fraction: ((-offset) / span).clamp(0.0, 1.0),
                        max: span,
                    })
                } else if limit_y > 0.0 {
                    Some(ScrollMetrics {
                        fraction: (offset / limit_y).clamp(0.0, 1.0),
                        max: limit_y,
                    })
                } else {
                    None
                }
            }
        }
    }
}

struct ViewMetrics {
    fraction: f32,
    geometry: ViewRangeGeometry,
}

fn view_metrics(
    rt: &JsRuntime,
    subject: NodeId,
    scroller: Option<NodeId>,
    axis: TimelineAxis,
    inset: &ViewTimelineInset,
) -> Option<ViewMetrics> {
    let scroller = scroller.and_then(|id| normalize_scroller(rt, id));
    let subject_rect = node_rect_in_viewport(rt, subject)?;
    let (origin_x, origin_y, port_w, port_h) = match scroller {
        None => {
            let vp = rt.viewport_size;
            (0.0f32, 0.0f32, vp.0, vp.1)
        }
        Some(id) => {
            let border = node_rect_in_viewport(rt, id)?;
            let metrics = rt.view.boxes.get(&id)?;
            (
                border.x + metrics.left,
                border.y + metrics.top,
                metrics.client_width,
                metrics.client_height,
            )
        }
    };
    let scroller_wm = match scroller {
        Some(id) => rt
            .view
            .styles
            .get(&id)
            .map(|s| s.writing_mode)
            .unwrap_or_default(),
        None => root_writing_mode(rt),
    };
    let horizontal = axis.horizontal(scroller_wm);
    let reverse = if horizontal {
        scroller.is_some_and(|id| rt.view.scroll_limits(id).0 < 0.0)
    } else {
        scroller.is_some_and(|id| rt.view.scroll_limits(id).1 < 0.0)
    };
    let port_extent = if horizontal { port_w } else { port_h };
    let (pad_start, pad_end) = match scroller
        .and_then(|id| rt.view.styles.get(&id))
        .or_else(|| {
            if scroller.is_none() {
                rt.doc
                    .document_element()
                    .and_then(|id| rt.view.styles.get(&id))
            } else {
                None
            }
        }) {
        Some(st) if horizontal => (
            st.scroll_padding_left.resolve_or(port_w, 0.0).max(0.0),
            st.scroll_padding_right.resolve_or(port_w, 0.0).max(0.0),
        ),
        Some(st) => (
            st.scroll_padding_top.resolve_or(port_h, 0.0).max(0.0),
            st.scroll_padding_bottom.resolve_or(port_h, 0.0).max(0.0),
        ),
        None => (0.0, 0.0),
    };
    let (pad_start, pad_end) = if reverse {
        (pad_end, pad_start)
    } else {
        (pad_start, pad_end)
    };
    let resolve_edge = |v: &ferrum_css::timeline::ViewInsetValue, fallback: f32| match v {
        ferrum_css::timeline::ViewInsetValue::Auto => fallback,
        other => other.resolve_px(port_extent),
    };
    let inset_start = resolve_edge(&inset.start, pad_start);
    let inset_end = resolve_edge(&inset.end, pad_end);
    let effective = (port_extent - inset_start - inset_end).max(0.0);
    let (subject_rel, subject_extent) = if horizontal {
        let rel = if reverse {
            (origin_x + port_w - inset_start) - subject_rect.right()
        } else {
            subject_rect.x - origin_x - inset_start
        };
        (rel, subject_rect.width)
    } else {
        let rel = if reverse {
            (origin_y + port_h - inset_start) - subject_rect.bottom()
        } else {
            subject_rect.y - origin_y - inset_start
        };
        (rel, subject_rect.height)
    };
    let geometry = ViewRangeGeometry {
        viewport: effective,
        subject: subject_extent.max(0.0),
    };
    let distance = geometry.distance();
    if distance <= 0.0 {
        return None;
    }
    let fraction = (effective - subject_rel) / distance;
    Some(ViewMetrics { fraction, geometry })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollSample {
    /// Normalized progress within the animation range (0 = range start,
    /// 1 = range end, outside values select before/after fill phases).
    pub q: f64,
}

/// Resolves the current active-range progress for a scroll-driven effect.
/// Returns `None` when the timeline is inactive (e.g. no scroll range).
pub(crate) fn scroll_sample(
    rt: &JsRuntime,
    target: NodeId,
    spec: &ScrollTimelineSpec,
) -> Option<ScrollSample> {
    match resolve(rt, target, &spec.reference) {
        ResolvedTimeline::Inactive => None,
        ResolvedTimeline::Scroll { scroller, axis } => {
            let metrics = scroll_metrics(rt, scroller, axis)?;
            let q = active_progress(metrics.fraction, None, Some(metrics.max), spec);
            Some(ScrollSample { q: q as f64 })
        }
        ResolvedTimeline::View {
            scroller,
            subject,
            axis,
            inset,
        } => {
            let metrics = view_metrics(rt, subject, scroller, axis, &inset)?;
            let q = active_progress(metrics.fraction, Some(metrics.geometry), None, spec);
            Some(ScrollSample { q: q as f64 })
        }
    }
}
