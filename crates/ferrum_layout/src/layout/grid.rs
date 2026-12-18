//! CSS Grid placement, track sizing and alignment. Item layout stays in
//! painting order. Intrinsic contributions are applied separately in span
//! order, so the first item in the DOM cannot consume a whole row twice.
use super::*;
mod intrinsic;
mod lines;
mod placement;
mod sizing;
use placement::{Cell, Extent};
pub(super) use intrinsic::intrinsic_columns;
const LIMIT: usize = 1024;

fn tracks(extent: Extent, explicit: &[GridTrack], implicit: &[GridTrack]) -> Vec<GridTrack> {
    (0..extent.count)
        .map(|i| {
            let n = i as isize - extent.first as isize;
            if n >= 0
                && let Some(track) = explicit.get(n as usize)
            {
                return track.clone();
            }
            if implicit.is_empty() {
                return GridTrack::Auto;
            }
            let rel = if n < 0 {
                n
            } else {
                n - explicit.len() as isize
            };
            implicit[rel.rem_euclid(implicit.len() as isize) as usize].clone()
        })
        .collect()
}

fn columns(
    ctx: &mut LayoutSession<'_, '_>,
    cw: f32,
    gap: f32,
    align: JustifyContent,
    tracks: &[GridTrack],
    items: &[NodeId],
    cells: Option<&[Cell]>,
) -> Vec<f32> {
    let count = tracks.len();
    let mut widths = vec![0.; count];
    let mut fr = vec![0.; count];
    let mut auto = Vec::new();
    let mut intrinsic = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let (min, max) = sizing::bounds(t);
        if let Some(n) = sizing::fixed(min, Some(cw)) {
            widths[i] = n;
        }
        match max {
            GridTrack::Fr(k) => fr[i] = *k,
            GridTrack::Auto => auto.push(i),
            GridTrack::MinContent => intrinsic.push(i),
            _ => {}
        }
    }
    let available = (cw - gap * count.saturating_sub(1) as f32).max(0.);
    let has_fr = fr.iter().any(|n| *n > 0.);
    let stretch = matches!(align, JustifyContent::Normal | JustifyContent::Stretch);
    if !intrinsic.is_empty() || (!auto.is_empty() && (count > 1 || has_fr || !stretch)) {
        let mut spanning = Vec::new();
        for (j, &id) in items.iter().enumerate() {
            if let Some(cells) = cells {
                if cells[j].c1 > cells[j].c0 + 1 {
                    spanning.push((cells[j].c0, cells[j].c1, id));
                    continue;
                }
                let i = cells[j].c0;
                if matches!(
                    sizing::bounds(&tracks[i]).1,
                    GridTrack::Auto | GridTrack::MinContent
                ) {
                    let contribution = measure_intrinsic_width(ctx, id).min(cw);
                    widths[i] = widths[i].max(contribution);
                }
            } else {
                let i = j % count;
                if matches!(
                    sizing::bounds(&tracks[i]).1,
                    GridTrack::Auto | GridTrack::MinContent
                ) {
                    let contribution = measure_intrinsic_width(ctx, id).min(cw);
                    widths[i] = widths[i].max(contribution);
                }
            }
        }
        // Spanning items (e.g. `grid-column: 1 / -1`) distribute any remaining intrinsic
        // width requirement across spanned `auto` / `min-content` columns.
        for (c0, c1, id) in spanning {
            // Spans crossing a flexible track contribute only to those
            // tracks. The fr pass below already allocates the remaining width.
            if fr[c0..c1].iter().any(|&f| f > 0.) {
                continue;
            }
            let span_tracks: Vec<usize> = (c0..c1.min(count))
                .filter(|&i| {
                    matches!(
                        sizing::bounds(&tracks[i]).1,
                        GridTrack::Auto | GridTrack::MinContent
                    )
                })
                .collect();
            if span_tracks.is_empty() {
                continue;
            }
            let contribution = measure_intrinsic_width(ctx, id).min(cw);
            let existing: f32 = widths[c0..c1.min(count)].iter().sum::<f32>()
                + gap * (c1.min(count).saturating_sub(c0).saturating_sub(1)) as f32;
            let needed = contribution - existing;
            if needed > 0.01 {
                let share = needed / span_tracks.len() as f32;
                for i in span_tracks {
                    widths[i] += share;
                }
            }
        }
        // Auto tracks may shrink when their preferred width overflows.
        let excess = widths.iter().sum::<f32>() - available;
        if excess > 0. {
            let sum = auto.iter().map(|&i| widths[i]).sum::<f32>();
            if sum > 0. {
                for &i in &auto {
                    widths[i] *= (1. - excess / sum).max(0.);
                }
            }
        }
    }
    sizing::maximize(&mut widths, tracks, cw, available);
    if has_fr {
        sizing::flex(&mut widths, &fr, Some(available), tracks);
    }
    if stretch && !auto.is_empty() {
        let extra = (available - widths.iter().sum::<f32>()).max(0.) / auto.len() as f32;
        for i in auto {
            widths[i] += extra
        }
    }
    widths
}

/// Cumulative starts allow all item spans, including an empty track
/// between two gutters, to be measured in constant time.
struct Axis {
    lines: Vec<f32>,
    gap: f32,
}
impl Axis {
    fn new(
        origin: f32,
        tracks: &[f32],
        gap: f32,
        size: Option<f32>,
        align: JustifyContent,
    ) -> Self {
        let used = tracks.iter().sum::<f32>() + gap * tracks.len().saturating_sub(1) as f32;
        let free = size.map_or(0., |n| n - used);
        let space = flex_align::distribute(align, free, tracks.len(), false, false);
        let mut lines = Vec::with_capacity(tracks.len() + 1);
        let mut n = origin + space.start;
        let gap = gap + space.between;
        lines.push(n);
        for &track in tracks {
            n += track + gap;
            lines.push(n);
        }
        Self { lines, gap }
    }
    fn span(&self, start: usize, end: usize) -> f32 {
        (self.lines[end] - self.lines[start] - self.gap).max(0.)
    }

    fn end_offset(&self, origin: f32) -> f32 {
        (self.lines.last().copied().unwrap_or(origin) - self.gap - origin).max(0.)
    }
}

pub(super) fn flow_items(ctx: &LayoutSession<'_, '_>, dom_id: NodeId) -> Vec<NodeId> {
    let mut items = Vec::new();
    collect_element_flow_children(ctx.doc, ctx.styles, dom_id, 0, &mut items);
    items.retain(|id| {
        ctx.styles
            .get(id)
            .is_some_and(|v| v.display != Display::None && !is_out_of_flow(v))
    });
    if items.iter().any(|id| ctx.styles[id].order != 0) {
        items.sort_by_key(|id| ctx.styles[id].order)
    }
    items
}

pub(super) fn layout_grid_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    height: Option<f32>,
) -> f32 {
    let Some(dom_id) = ln.dom_node else { return 0. };
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let s = &ln.style;
    let items = flow_items(ctx, dom_id);
    if items.is_empty()
        && s.grid_template_rows.is_empty()
        && s.grid_template_columns.is_empty()
        && s.grid_template_areas.is_empty()
    {
        return 0.;
    }
    let explicit = if let Some(min_px) = s.grid_auto_fit_min {
        let count =
            (((cw + s.column_gap) / (min_px + s.column_gap)).floor() as usize).clamp(1, LIMIT);
        std::borrow::Cow::Owned(vec![GridTrack::Fr(1.); count])
    } else {
        std::borrow::Cow::Borrowed(s.grid_template_columns.as_slice())
    };
    let simple = height.is_none()
        && !s.grid_auto_flow_column
        && s.grid_template_areas.is_empty()
        && s.grid_template_rows.is_empty()
        && s.grid_auto_rows.is_empty()
        && s.grid_auto_columns.is_empty()
        && items
            .iter()
            .all(|id| ctx.styles[id].grid_column.is_auto() && ctx.styles[id].grid_row.is_auto());
    // The common case of an unbounded list of equal columns need not
    // allocate a placement matrix and isn't limited to LIMIT rows.
    if simple {
        let defs = if explicit.is_empty() {
            &[GridTrack::Auto][..]
        } else {
            &explicit[..]
        };
        let widths = columns(ctx, cw, s.column_gap, s.justify_content, defs, &items, None);
        let axis = Axis::new(cx, &widths, s.column_gap, Some(cw), s.justify_content);
        let mut y = cy;
        for group in items.chunks(widths.len()) {
            let mut row = Vec::with_capacity(group.len());
            let mut h = 0f32;
            for (i, &cid) in group.iter().enumerate() {
                let mut child = LayoutNode::new(Some(cid), ctx.styles[&cid].clone());
                layout_grid_item(ctx, s, &mut child, axis.lines[i], y, widths[i], pos_cb);
                h = h.max(child.dims.margin_box().height);
                row.push(child);
            }
            for (i, mut child) in row.into_iter().enumerate() {
                align_child(
                    ctx,
                    &mut child,
                    s,
                    h,
                    0.,
                    pos_cb,
                    axis.lines[i],
                    y,
                    widths[i],
                    pos_cb.height <= 0.0,
                );
                ln.children.push(child);
            }
            y += h + s.row_gap;
        }
        let height = (y - cy - s.row_gap).max(0.);
        ln.grid_extent = [axis.end_offset(cx), height];
        return height;
    }
    let grid = placement::place(s, ctx.styles, &items, explicit.len());
    let defs = tracks(grid.columns, &explicit, &s.grid_auto_columns);
    let widths = columns(
        ctx,
        cw,
        s.column_gap,
        s.justify_content,
        &defs,
        &items,
        Some(&grid.cells),
    );
    let columns = Axis::new(cx, &widths, s.column_gap, Some(cw), s.justify_content);
    let defs = tracks(grid.rows, &s.grid_template_rows, &s.grid_auto_rows);
    sizing::rows(ctx, ln, pos_cb, height, columns, &defs, &grid.cells)
}

#[allow(clippy::too_many_arguments)]
fn align_child(
    ctx: &mut LayoutSession<'_, '_>,
    child: &mut LayoutNode,
    parent: &ComputedStyle,
    available: f32,
    dy: f32,
    pos_cb: Rect,
    x: f32,
    base_y: f32,
    width: f32,
    had_indefinite_cb: bool,
) {
    let pct_height = matches!(
        child.style.height,
        LengthVal::Percent(_) | LengthVal::Math(_)
    ) || matches!(
        child.style.height,
        LengthVal::Calc { percent, .. } if percent.abs() > 1e-6
    );
    if had_indefinite_cb
        && pct_height
        && available > 0.01
        && let Some(cid) = child.dom_node
    {
        let mut relaid = LayoutNode::new(Some(cid), ctx.styles[&cid].clone());
        let cb = Rect {
            height: available,
            ..pos_cb
        };
        layout_grid_item(ctx, parent, &mut relaid, x, base_y, width, cb);
        *child = relaid;
    }
    let before = child.style.margin_top.is_auto();
    let after = child.style.margin_bottom.is_auto();
    let align = child.style.align_self.unwrap_or(parent.align_items);
    let free = available - child.dims.margin_box().height;
    let mut offset = flex_align::cross_offset(align, free, before, after, false, 0.);
    let is_media_replaced = child.dom_node.is_some_and(|cid| {
        ctx.doc.as_element(cid).is_some_and(|el| {
            matches!(el.tag_name.as_str(), "img" | "svg" | "video" | "canvas")
                || (el.tag_name == "input"
                    && el
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("image")))
        })
    });
    if align == AlignItems::Stretch
        && !before
        && !after
        && child.style.height.is_auto()
        && !child.style.height_intrinsic.is_intrinsic()
        && child.style.aspect_ratio.is_none()
        && !is_media_replaced
        && free.abs() > 0.01
    {
        let new_content_h = apply_explicit_height_constraints(
            &child.style,
            available,
            &child.dims.padding,
            &child.dims.border,
            child.dims.content.height + free,
        );
        if (new_content_h - child.dims.content.height).abs() > 0.01
            && (!child.children.is_empty() || !child.text_runs.is_empty())
            && ctx.flex_pass < 3
            && let Some(cid) = child.dom_node
        {
            let mut style = ctx.styles[&cid].clone();
            let original = style.height.clone();
            let stretched = if style.box_sizing == BoxSizing::BorderBox {
                new_content_h + child.dims.padding.vertical() + child.dims.border.vertical()
            } else {
                new_content_h
            };
            style.height = LengthVal::Px(stretched.max(0.0));
            let mut relaid = LayoutNode::new(Some(cid), style);
            let cb = Rect {
                height: available,
                ..pos_cb
            };
            ctx.flex_pass += 1;
            layout_grid_item(ctx, parent, &mut relaid, x, base_y, width, cb);
            ctx.flex_pass -= 1;
            relaid.style.height = original;
            *child = relaid;
            offset = 0.;
        } else {
            child.dims.content.height = new_content_h;
        }
    }
    if (dy + offset).abs() > 0.01 {
        child.translate_subtree(0., dy + offset);
    }
}

#[cfg(test)]
mod tests;
