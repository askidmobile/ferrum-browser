//! CSS Grid placement, track sizing and alignment. Item layout stays in
//! painting order. Intrinsic contributions are applied separately in span
//! order, so the first item in the DOM cannot consume a whole row twice.
use super::*;
mod intrinsic;
mod lines;
mod placement;
mod sizing;
mod vertical;
use placement::{Cell, Extent};
pub(super) use intrinsic::intrinsic_columns;
const LIMIT: usize = 1024;

pub(super) fn measure_grid_child(
    ctx: &mut LayoutSession<'_, '_>,
    parent_style: &ComputedStyle,
    child: &FlexChild,
    min_only: bool,
) -> f32 {
    match child {
        FlexChild::Node(id) => measure_grid_item(ctx, *id, min_only),
        FlexChild::TextRun(run) => {
            if min_only {
                let mut w = 0.0f32;
                for it in run {
                    match *it {
                        FlowItem::Node(nid) => {
                            if let NodeKind::Text(t) = &ctx.doc.nodes[nid.0].kind {
                                let vis = apply_text_transform(t, parent_style.text_transform);
                                w = w.max(min_content_text_width(ctx.fonts, &vis, parent_style));
                            }
                        }
                        FlowItem::Pseudo { owner, before } => {
                            let host = ctx.styles.get(&owner).unwrap_or(parent_style);
                            if let Some((pst, txt)) = generated::part(host, before) {
                                let vis = apply_text_transform(txt, pst.text_transform);
                                w = w.max(min_content_text_width(ctx.fonts, &vis, pst));
                            }
                        }
                    }
                }
                w
            } else {
                measure_flow_items_intrinsic_width(ctx, run, parent_style)
            }
        }
        FlexChild::Pseudo { .. } => {
            if let Some((pst, txt)) = child.generated(ctx.styles, parent_style) {
                let (pad, bdr, mar) = resolve_edges(pst, 0.);
                let horizontal_pb = pad.horizontal() + bdr.horizontal();
                let edges = horizontal_pb + mar.horizontal();
                let vis = apply_text_transform(txt, pst.text_transform);
                let raw_min = min_content_text_width(ctx.fonts, &vis, pst);
                let raw_max = ctx.fonts.measure_style(&vis, pst);
                let definite = |l: &LengthVal| match l {
                    LengthVal::Percent(_) | LengthVal::Math(_) | LengthVal::Calc { .. } => None,
                    _ => l.resolve(ctx.viewport_w),
                };
                let to_content = |px: f32| {
                    if pst.box_sizing == BoxSizing::BorderBox {
                        (px - horizontal_pb).max(0.0)
                    } else {
                        px.max(0.0)
                    }
                };
                let mut content = if let Some(ew) = definite(&pst.width) {
                    to_content(ew)
                } else if pst.width.is_auto() {
                    match pst.width_intrinsic {
                        IntrinsicSize::MaxContent | IntrinsicSize::Content => raw_max,
                        IntrinsicSize::MinContent => raw_min,
                        IntrinsicSize::FitContentFn => pst
                            .get_sizing_fn("width")
                            .and_then(&definite)
                            .map_or(if min_only { raw_min } else { raw_max }, |arg| {
                                raw_max.min(to_content(arg).max(raw_min))
                            }),
                        _ => {
                            if min_only {
                                raw_min
                            } else {
                                raw_max
                            }
                        }
                    }
                } else if min_only {
                    raw_min
                } else {
                    raw_max
                };
                if let Some(xw) = definite(&pst.max_width) {
                    content = content.min(to_content(xw));
                } else {
                    match pst.max_width_intrinsic {
                        IntrinsicSize::MinContent => content = content.min(raw_min),
                        IntrinsicSize::MaxContent
                        | IntrinsicSize::Content
                        | IntrinsicSize::FitContent => content = content.min(raw_max),
                        IntrinsicSize::FitContentFn => {
                            let cap = pst
                                .get_sizing_fn("max-width")
                                .and_then(&definite)
                                .map_or(raw_max, |arg| raw_max.min(to_content(arg).max(raw_min)));
                            content = content.min(cap);
                        }
                        _ => {}
                    }
                }
                if let Some(mw) = definite(&pst.min_width) {
                    content = content.max(to_content(mw));
                } else {
                    match pst.min_width_intrinsic {
                        IntrinsicSize::MinContent => content = content.max(raw_min),
                        IntrinsicSize::MaxContent
                        | IntrinsicSize::Content
                        | IntrinsicSize::FitContent => content = content.max(raw_max),
                        IntrinsicSize::FitContentFn => {
                            let floor = pst
                                .get_sizing_fn("min-width")
                                .and_then(&definite)
                                .map_or(raw_min, |arg| raw_max.min(to_content(arg).max(raw_min)));
                            content = content.max(floor);
                        }
                        _ => {}
                    }
                }
                content + edges
            } else {
                0.0
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_grid_child(
    ctx: &mut LayoutSession<'_, '_>,
    parent_ln: &LayoutNode,
    child: &FlexChild,
    x: f32,
    y: f32,
    width: f32,
    height: Option<f32>,
    pos_cb: Rect,
    area: Option<(&Axis, Option<&Axis>, &Cell)>,
) -> LayoutNode {
    let s = &parent_ln.style;
    match child {
        FlexChild::Node(cid) => {
            let cid = *cid;
            let is_media_replaced = ctx.doc.as_element(cid).is_some_and(|el| {
                matches!(el.tag_name.as_str(), "img" | "svg" | "video" | "canvas")
                    || (el.tag_name == "input"
                        && el
                            .get_attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("image")))
            });
            let mut style = ctx.styles[&cid].clone();
            if let Some((columns, rows, cell)) = area {
                resolve_subgrid(&mut style, width, columns, rows, cell, s.row_gap);
            }
            let original = style.height.clone();
            if let Some(h) = height
                && !is_media_replaced
            {
                sizing::stretch_item(&mut style, s, width, h);
            }
            let cb = Rect {
                height: height.unwrap_or(0.),
                ..pos_cb
            };
            let mut node = LayoutNode::new(Some(cid), style);
            layout_grid_item(ctx, s, &mut node, x, y, width, cb);
            node.style.height = original;
            node
        }
        FlexChild::TextRun(run) => {
            let mut tbox = LayoutNode::new(None, ComputedStyle::inherit_from(s));
            tbox.style.display = Display::Block;
            let justify = s.justify_items;
            let item_w = if justify == AlignItems::Stretch {
                width
            } else {
                measure_flow_items_intrinsic_width(ctx, run, s).min(width)
            };
            let cb = Rect {
                height: height.unwrap_or(0.),
                ..pos_cb
            };
            let h = layout_inline_flow_items(
                ctx,
                &mut tbox,
                run,
                x,
                y,
                item_w.max(1.0),
                cb,
                false,
                false,
            );
            if let Some(pdom) = parent_ln.dom_node {
                for tr in &mut tbox.text_runs {
                    if tr.style_node == NodeId(0) {
                        tr.style_node = pdom;
                    }
                }
            }
            tbox.dims.content = Rect {
                x,
                y,
                width: item_w,
                height: h,
            };
            let gap = (width - item_w).max(0.0);
            let dx = match justify {
                AlignItems::Center => gap * 0.5,
                AlignItems::FlexEnd => gap,
                _ => 0.0,
            };
            if dx > 0.01 {
                tbox.translate_subtree(dx, 0.0);
            }
            tbox
        }
        FlexChild::Pseudo { .. } => {
            let (pst, txt) = child.generated(ctx.styles, s).unwrap();
            let justify = pst.justify_self.unwrap_or(s.justify_items);
            let outer = (justify == AlignItems::Stretch
                && pst.width.is_auto()
                && !pst.width_intrinsic.is_intrinsic()
                && !pst.margin_left.is_auto()
                && !pst.margin_right.is_auto())
            .then(|| {
                let (pad, bdr, mar) = resolve_edges(pst, width);
                let h_pb = pad.horizontal() + bdr.horizontal();
                let edges = h_pb + mar.horizontal();
                let mut content_w = (width - edges).max(0.0);
                let to_content = |px: f32| {
                    if pst.box_sizing == BoxSizing::BorderBox {
                        (px - h_pb).max(0.0)
                    } else {
                        px.max(0.0)
                    }
                };
                let vis = apply_text_transform(txt, pst.text_transform);
                let raw_min = min_content_text_width(ctx.fonts, &vis, pst);
                let raw_max = ctx.fonts.measure_style(&vis, pst);
                if let Some(xw) = pst.max_width.resolve(width) {
                    content_w = content_w.min(to_content(xw));
                } else {
                    match pst.max_width_intrinsic {
                        IntrinsicSize::MinContent => content_w = content_w.min(raw_min),
                        IntrinsicSize::MaxContent | IntrinsicSize::Content => {
                            content_w = content_w.min(raw_max);
                        }
                        IntrinsicSize::FitContent => {
                            content_w = content_w.min(raw_max.min(content_w.max(raw_min)));
                        }
                        IntrinsicSize::FitContentFn => {
                            let cap = pst
                                .get_sizing_fn("max-width")
                                .and_then(|l| l.resolve(width))
                                .map_or(raw_max, |arg| raw_max.min(to_content(arg).max(raw_min)));
                            content_w = content_w.min(cap);
                        }
                        _ => {}
                    }
                }
                if let Some(mw) = pst.min_width.resolve(width) {
                    content_w = content_w.max(to_content(mw));
                } else {
                    match pst.min_width_intrinsic {
                        IntrinsicSize::MinContent => content_w = content_w.max(raw_min),
                        IntrinsicSize::MaxContent | IntrinsicSize::Content => {
                            content_w = content_w.max(raw_max);
                        }
                        IntrinsicSize::FitContent => {
                            content_w = content_w.max(raw_max.min(content_w.max(raw_min)));
                        }
                        IntrinsicSize::FitContentFn => {
                            let floor = pst
                                .get_sizing_fn("min-width")
                                .and_then(|l| l.resolve(width))
                                .map_or(raw_min, |arg| raw_max.min(to_content(arg).max(raw_min)));
                            content_w = content_w.max(floor);
                        }
                        _ => {}
                    }
                }
                content_w + edges
            });
            let mut pbox =
                generated::flex_box_in_area(ctx, parent_ln, child, width, outer, height.unwrap_or(0.));
            let mb = pbox.dims.margin_box();
            let gap = (width - mb.width).max(0.0);
            let ml_auto = pst.margin_left.is_auto();
            let mr_auto = pst.margin_right.is_auto();
            let dx = match (ml_auto, mr_auto) {
                (true, true) => gap * 0.5,
                (true, false) => gap,
                (false, true) => 0.0,
                (false, false) => match justify {
                    AlignItems::Center => gap * 0.5,
                    AlignItems::FlexEnd => gap,
                    _ => 0.0,
                },
            };
            pbox.translate_subtree(x + dx - mb.x, y - mb.y);
            if ml_auto && mr_auto {
                pbox.dims.margin.left += gap * 0.5;
                pbox.dims.margin.right += gap * 0.5;
            } else if ml_auto {
                pbox.dims.margin.left += gap;
            } else if mr_auto {
                pbox.dims.margin.right += gap;
            }
            pbox
        }
    }
}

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
    parent_style: &ComputedStyle,
    cw: f32,
    gap: f32,
    align: JustifyContent,
    tracks: &[GridTrack],
    items: &[FlexChild],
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
            GridTrack::MinContent | GridTrack::MaxContent | GridTrack::FitContent(_) => {
                intrinsic.push(i)
            }
            _ => {}
        }
    }
    let available = (cw - gap * count.saturating_sub(1) as f32).max(0.);
    let has_fr = fr.iter().any(|n| *n > 0.);
    let stretch = matches!(align, JustifyContent::Normal | JustifyContent::Stretch);
    if !intrinsic.is_empty() || (!auto.is_empty() && (count > 1 || has_fr || !stretch)) {
        let apply_single = |ctx: &mut LayoutSession<'_, '_>,
                            widths: &mut [f32],
                            track: &GridTrack,
                            i: usize,
                            child: &FlexChild| {
            match sizing::bounds(track).1 {
                GridTrack::Auto | GridTrack::MaxContent => {
                    let contribution = measure_grid_child(ctx, parent_style, child, false).min(cw);
                    widths[i] = widths[i].max(contribution);
                }
                GridTrack::MinContent => {
                    let contribution = measure_grid_child(ctx, parent_style, child, true).min(cw);
                    widths[i] = widths[i].max(contribution);
                }
                GridTrack::FitContent(len) => {
                    let arg = len.resolve(cw).unwrap_or(cw).max(0.);
                    let min_c = measure_grid_child(ctx, parent_style, child, true);
                    let max_c = measure_grid_child(ctx, parent_style, child, false);
                    widths[i] = widths[i].max(max_c.min(arg.max(min_c)));
                }
                _ => {}
            }
        };
        let mut spanning = Vec::new();
        if let Some(cells) = cells {
            for cell in cells {
                if cell.c1 > cell.c0 + 1 {
                    spanning.push((cell.c0, cell.c1, cell.item));
                    continue;
                }
                apply_single(
                    ctx,
                    &mut widths,
                    &tracks[cell.c0],
                    cell.c0,
                    &items[cell.item],
                );
            }
        } else {
            for (j, child) in items.iter().enumerate() {
                let i = j % count;
                apply_single(ctx, &mut widths, &tracks[i], i, child);
            }
        }
        // Spanning items (e.g. `grid-column: 1 / -1`) distribute any remaining intrinsic
        // width requirement across spanned `auto` / `min-content` / `max-content` columns.
        for (c0, c1, item_idx) in spanning {
            if fr[c0..c1].iter().any(|&f| f > 0.) {
                continue;
            }
            let span_tracks: Vec<usize> = (c0..c1.min(count))
                .filter(|&i| {
                    matches!(
                        sizing::bounds(&tracks[i]).1,
                        GridTrack::Auto | GridTrack::MinContent | GridTrack::MaxContent
                    )
                })
                .collect();
            if span_tracks.is_empty() {
                continue;
            }
            let contribution = measure_grid_child(ctx, parent_style, &items[item_idx], false).min(cw);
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

    fn subgrid_tracks(&self, start: usize, end: usize, before: f32, after: f32) -> Vec<GridTrack> {
        (start..end).map(|i| {
            let mut length = self.span(i, i + 1);
            if i == start { length -= before; }
            if i + 1 == end { length -= after; }
            GridTrack::Px(length.max(0.))
        }).collect()
    }
}

// Use only the parent tracks covered by this grid item. The parent's
// alignment may distribute extra space between tracks, so take the resolved
// gutters from Axis rather than the specified gap. Keep the original
// computed style in the document for future layouts at different widths.
fn resolve_subgrid(
    style: &mut ComputedStyle, width: f32, columns: &Axis,
    rows: Option<&Axis>, cell: &Cell, row_gap: f32,
) {
    let share_x = matches!(style.grid_template_columns.as_slice(), [GridTrack::Subgrid]);
    let share_y = matches!(style.grid_template_rows.as_slice(), [GridTrack::Subgrid]);
    if !share_x && !share_y { return; }
    let (pad, border, margin) = resolve_edges(style, width);
    if share_x {
        style.grid_template_columns = columns.subgrid_tracks(
            cell.c0, cell.c1, pad.left + border.left + margin.left,
            pad.right + border.right + margin.right,
        );
        style.column_gap = columns.gap;
    }
    if share_y {
        style.grid_template_rows = if let Some(rows) = rows {
            rows.subgrid_tracks(
                cell.r0, cell.r1, pad.top + border.top + margin.top,
                pad.bottom + border.bottom + margin.bottom,
            )
        } else {
            // Measure the nested content before the parent's auto rows settle.
            vec![GridTrack::Auto; cell.r1 - cell.r0]
        };
        style.row_gap = rows.map_or(row_gap, |axis| axis.gap);
    }
}

pub(super) fn layout_grid_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    height: Option<f32>,
) -> f32 {
    if ln.style.writing_mode.is_vertical() {
        return vertical::layout(ctx, ln, pos_cb, height);
    }
    let Some(dom_id) = ln.dom_node else { return 0. };
    // A standalone grid without a corresponding parent grid axis falls back
    // to an implicit grid, as if its template were none.
    if matches!(ln.style.grid_template_columns.as_slice(), [GridTrack::Subgrid]) {
        ln.style.grid_template_columns.clear();
        ln.style.grid_col_line_names.clear();
    }
    if matches!(ln.style.grid_template_rows.as_slice(), [GridTrack::Subgrid]) {
        ln.style.grid_template_rows.clear();
        ln.style.grid_row_line_names.clear();
    }
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let items = collect_box_flow_children(ctx, dom_id, &ln.style);
    if items.is_empty()
        && ln.style.grid_template_rows.is_empty()
        && ln.style.grid_template_columns.is_empty()
        && ln.style.grid_template_areas.is_empty()
    {
        return 0.;
    }
    let explicit = if let Some(min_px) = ln.style.grid_auto_fit_min {
        let count = (((cw + ln.style.column_gap) / (min_px + ln.style.column_gap)).floor()
            as usize)
            .clamp(1, LIMIT);
        std::borrow::Cow::Owned(vec![GridTrack::Fr(1.); count])
    } else {
        std::borrow::Cow::Borrowed(ln.style.grid_template_columns.as_slice())
    };
    let simple = height.is_none()
        && !ln.style.grid_auto_flow_column
        && ln.style.grid_template_areas.is_empty()
        && ln.style.grid_template_rows.is_empty()
        && ln.style.grid_auto_rows.is_empty()
        && ln.style.grid_auto_columns.is_empty()
        && items.iter().all(|child| match child {
            FlexChild::Node(id) => {
                let child = &ctx.styles[id];
                child.grid_column.is_auto() && child.grid_row.is_auto()
                    && !matches!(child.grid_template_columns.as_slice(), [GridTrack::Subgrid])
                    && !matches!(child.grid_template_rows.as_slice(), [GridTrack::Subgrid])
            }
            FlexChild::Pseudo { .. } => child
                .generated(ctx.styles, &ln.style)
                .is_none_or(|(st, _)| st.grid_column.is_auto() && st.grid_row.is_auto()),
            FlexChild::TextRun(_) => true,
        });
    // The common case of an unbounded list of equal columns need not
    // allocate a placement matrix and isn't limited to LIMIT rows.
    if simple {
        let defs = if explicit.is_empty() {
            &[GridTrack::Auto][..]
        } else {
            &explicit[..]
        };
        let widths = columns(
            ctx,
            &ln.style,
            cw,
            ln.style.column_gap,
            ln.style.justify_content,
            defs,
            &items,
            None,
        );
        let axis = Axis::new(cx, &widths, ln.style.column_gap, Some(cw), ln.style.justify_content);
        let mut y = cy;
        for group in items.chunks(widths.len()) {
            let mut row = Vec::with_capacity(group.len());
            let mut h = 0f32;
            for (i, child_item) in group.iter().enumerate() {
                let child = layout_grid_child(
                    ctx,
                    ln,
                    child_item,
                    axis.lines[i],
                    y,
                    widths[i],
                    None,
                    pos_cb,
                    None,
                );
                h = h.max(child.dims.margin_box().height);
                row.push(child);
            }
            for (i, mut child) in row.into_iter().enumerate() {
                align_child(
                    ctx,
                    ln,
                    &group[i],
                    &mut child,
                    h,
                    0.,
                    pos_cb,
                    axis.lines[i],
                    y,
                    widths[i],
                    true,
                );
                ln.children.push(child);
            }
            y += h + ln.style.row_gap;
        }
        let height = (y - cy - ln.style.row_gap).max(0.);
        ln.grid_extent = [axis.end_offset(cx), height];
        return height;
    }
    // resolve_subgrid replaced the marker with the parent's actual tracks
    // in this layout node. Keep the original shared axes for placement.
    let shared = ctx.styles.get(&dom_id).map_or([false; 2], |specified| [
        !explicit.is_empty()
            && matches!(specified.grid_template_columns.as_slice(), [GridTrack::Subgrid]),
        !ln.style.grid_template_rows.is_empty()
            && matches!(specified.grid_template_rows.as_slice(), [GridTrack::Subgrid]),
    ]);
    let grid = placement::place(&ln.style, ctx.styles, &items, explicit.len(), shared);
    let defs = tracks(grid.columns, &explicit, &ln.style.grid_auto_columns);
    let widths = columns(
        ctx,
        &ln.style,
        cw,
        ln.style.column_gap,
        ln.style.justify_content,
        &defs,
        &items,
        Some(&grid.cells),
    );
    let columns = Axis::new(cx, &widths, ln.style.column_gap, Some(cw), ln.style.justify_content);
    let defs = tracks(grid.rows, &ln.style.grid_template_rows, &ln.style.grid_auto_rows);
    sizing::rows(ctx, ln, pos_cb, height, columns, &defs, &items, &grid.cells)
}

#[allow(clippy::too_many_arguments)]
fn align_child(
    ctx: &mut LayoutSession<'_, '_>,
    parent_ln: &LayoutNode,
    item: &FlexChild,
    child: &mut LayoutNode,
    available: f32,
    dy: f32,
    pos_cb: Rect,
    x: f32,
    base_y: f32,
    width: f32,
    had_indefinite_cb: bool,
) {
    let parent = &parent_ln.style;
    let is_pct = |l: &LengthVal| {
        matches!(l, LengthVal::Percent(_) | LengthVal::Math(_))
            || matches!(l, LengthVal::Calc { percent, .. } if percent.abs() > 1e-6)
    };
    let pct_height = is_pct(&child.style.height)
        || is_pct(&child.style.min_height)
        || is_pct(&child.style.max_height);
    if had_indefinite_cb && pct_height && available > 0.01 {
        if let Some(cid) = child.dom_node {
            let mut relaid = LayoutNode::new(Some(cid), child.style.clone());
            let cb = Rect {
                height: available,
                ..pos_cb
            };
            layout_grid_item(ctx, parent, &mut relaid, x, base_y, width, cb);
            *child = relaid;
        } else if matches!(item, FlexChild::Pseudo { .. }) {
            *child = layout_grid_child(
                ctx,
                parent_ln,
                item,
                x,
                base_y,
                width,
                Some(available),
                pos_cb,
                None,
            );
        }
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
            let mut style = child.style.clone();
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
