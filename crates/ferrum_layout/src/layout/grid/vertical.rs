//! Vertical writing-mode CSS Grid layout (`vertical-rl | vertical-lr |
//! sideways-rl | sideways-lr`): `grid-template-columns` and `column-gap` run
//! along the physical Y (inline) axis, while `grid-template-rows` and
//! `row-gap` run along the physical X (block) axis (reversed right-to-left
//! for `vertical-rl` / `sideways-rl`).
use super::*;

fn resolve_axis_tracks(
    defs: &[GridTrack],
    avail: Option<f32>,
    gap: f32,
    spans: &[(usize, usize)],
    measured: &[f32],
    align: JustifyContent,
) -> Vec<f32> {
    let available = avail.map(|n| (n - gap * defs.len().saturating_sub(1) as f32).max(0.));
    let mut sizes = vec![0.; defs.len()];
    let mut locked = vec![false; defs.len()];
    let mut intrinsic = vec![true; defs.len()];
    let mut fr = vec![0.; defs.len()];
    for (i, t) in defs.iter().enumerate() {
        let (lo, hi) = sizing::bounds(t);
        if let Some(n) = sizing::fixed(lo, avail) {
            sizes[i] = n;
            intrinsic[i] = false;
            locked[i] = !matches!(t, GridTrack::MinMax(_));
        }
        if let GridTrack::Fr(k) = hi {
            fr[i] = *k;
        }
    }
    let mut multi: Vec<(usize, usize, f32)> = Vec::new();
    for (idx, &(s, e)) in spans.iter().enumerate() {
        let need = measured.get(idx).copied().unwrap_or(0.);
        if e == s + 1 && !locked[s] && intrinsic[s] {
            sizes[s] = sizes[s].max(need);
        } else if e > s + 1 {
            multi.push((s, e, need));
        }
    }
    multi.sort_unstable_by_key(|&(s, e, _)| e - s);
    for group in multi.chunk_by(|a, b| (a.1 - a.0) == (b.1 - b.0)) {
        let mut inc = vec![0.0f32; defs.len()];
        for &(s, e, need) in group {
            let gap_sum = gap * (e - s - 1) as f32;
            let cur_sum: f32 = sizes[s..e].iter().sum();
            let extra = need - gap_sum - cur_sum;
            if extra <= 0.0 {
                continue;
            }
            let eligible: Vec<usize> = (s..e)
                .filter(|&i| !locked[i] && intrinsic[i])
                .collect();
            if eligible.is_empty() {
                continue;
            }
            let share = extra / eligible.len() as f32;
            for i in eligible {
                inc[i] = inc[i].max(share);
            }
        }
        for i in 0..defs.len() {
            sizes[i] += inc[i];
        }
    }
    if let (Some(limit), Some(basis)) = (available, avail) {
        sizing::maximize(&mut sizes, defs, basis, limit);
    }
    sizing::flex(&mut sizes, &fr, available, defs);
    if let Some(limit) = available
        && matches!(align, JustifyContent::Normal | JustifyContent::Stretch)
    {
        let extra = limit - sizes.iter().sum::<f32>();
        let count = defs
            .iter()
            .filter(|t| matches!(sizing::bounds(t).1, GridTrack::Auto))
            .count();
        if count > 0 && extra > 0. {
            for (i, t) in defs.iter().enumerate() {
                if matches!(sizing::bounds(t).1, GridTrack::Auto) {
                    sizes[i] += extra / count as f32;
                }
            }
        }
    }
    sizes
}

pub(super) fn layout(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    height: Option<f32>,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.;
    };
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
    let block_rtl = ln.style.writing_mode.block_rtl();
    let inline_gap = ln.style.column_gap;
    let block_gap = ln.style.row_gap;
    let items = collect_box_flow_children(ctx, dom_id, &ln.style);
    if items.is_empty()
        && ln.style.grid_template_rows.is_empty()
        && ln.style.grid_template_columns.is_empty()
        && ln.style.grid_template_areas.is_empty()
    {
        return 0.;
    }
    let explicit_cols = if let Some(min_px) = ln.style.grid_auto_fit_min {
        let basis = height.unwrap_or(0.);
        let count = (((basis + inline_gap) / (min_px + inline_gap)).floor() as usize)
            .clamp(1, LIMIT);
        std::borrow::Cow::Owned(vec![GridTrack::Fr(1.); count])
    } else {
        std::borrow::Cow::Borrowed(ln.style.grid_template_columns.as_slice())
    };
    let grid = placement::place(&ln.style, ctx.styles, &items, explicit_cols.len(), [false; 2]);
    let col_defs = tracks(grid.columns, &explicit_cols, &ln.style.grid_auto_columns);
    let row_defs = tracks(
        grid.rows,
        &ln.style.grid_template_rows,
        &ln.style.grid_auto_rows,
    );

    let mut col_measured = Vec::with_capacity(grid.cells.len());
    let mut row_measured = Vec::with_capacity(grid.cells.len());
    let col_spans: Vec<(usize, usize)> = grid.cells.iter().map(|c| (c.c0, c.c1)).collect();
    let row_spans: Vec<(usize, usize)> = grid.cells.iter().map(|c| (c.r0, c.r1)).collect();
    for cell in &grid.cells {
        let (bw, ih) = match &items[cell.item] {
            FlexChild::Node(id) => (
                measure_intrinsic_width(ctx, *id),
                ctx.styles
                    .get(id)
                    .and_then(|s| s.height.resolve(height.unwrap_or(0.)))
                    .unwrap_or(0.),
            ),
            _ => (0., 0.),
        };
        row_measured.push(bw);
        col_measured.push(ih);
    }

    let col_sizes = resolve_axis_tracks(
        &col_defs,
        height,
        inline_gap,
        &col_spans,
        &col_measured,
        ln.style.justify_content,
    );
    let row_sizes = resolve_axis_tracks(
        &row_defs,
        Some(cw),
        block_gap,
        &row_spans,
        &row_measured,
        ln.style.align_content,
    );

    let col_total =
        col_sizes.iter().sum::<f32>() + inline_gap * col_sizes.len().saturating_sub(1) as f32;
    let row_total =
        row_sizes.iter().sum::<f32>() + block_gap * row_sizes.len().saturating_sub(1) as f32;
    let col_axis = Axis::new(
        0.,
        &col_sizes,
        inline_gap,
        height.or(Some(col_total)),
        ln.style.justify_content,
    );
    let row_axis = Axis::new(
        0.,
        &row_sizes,
        block_gap,
        Some(cw),
        ln.style.align_content,
    );
    ln.grid_extent = [row_total, col_total];

    let parent_style = ln.style.clone();
    let inline_rtl = parent_style.direction_rtl
        ^ matches!(parent_style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
    let inline_extent = height.unwrap_or(col_total);
    for cell in &grid.cells {
        let cell_h = col_axis.span(cell.c0, cell.c1);
        let cell_w = row_axis.span(cell.r0, cell.r1);
        let col_start = col_axis.lines[cell.c0];
        let cell_y = if inline_rtl {
            cy + inline_extent - (col_start + cell_h)
        } else {
            cy + col_start
        };
        let row_start = row_axis.lines[cell.r0];
        let cell_x = if block_rtl {
            cx + cw - (row_start + cell_w)
        } else {
            cx + row_start
        };
        let mut child = match &items[cell.item] {
            FlexChild::Node(id) => {
                let mut cst = ctx.styles[id].clone();
                let orig_w = cst.width.clone();
                let orig_h = cst.height.clone();
                let orig_bs = cst.box_sizing;
                let align_block = cst.align_self.unwrap_or(parent_style.align_items);
                let align_inline = cst.justify_self.unwrap_or(parent_style.justify_items);
                let (_, _, mar) = resolve_edges(&cst, cw);
                if align_block == AlignItems::Stretch
                    && cst.width.is_auto()
                    && !cst.margin_left.is_auto()
                    && !cst.margin_right.is_auto()
                {
                    cst.width = LengthVal::Px((cell_w - mar.horizontal()).max(0.));
                    cst.box_sizing = BoxSizing::BorderBox;
                }
                if align_inline == AlignItems::Stretch
                    && cst.height.is_auto()
                    && !cst.margin_top.is_auto()
                    && !cst.margin_bottom.is_auto()
                {
                    cst.height = LengthVal::Px((cell_h - mar.vertical()).max(0.));
                    cst.box_sizing = BoxSizing::BorderBox;
                }
                let mut node = LayoutNode::new(Some(*id), cst);
                let cell_cb = Rect {
                    x: cell_x,
                    y: cell_y,
                    width: cell_w,
                    height: cell_h,
                };
                layout_box_internal(ctx, &mut node, cell_x, cell_y, cell_w, cell_cb, None);
                node.style.width = orig_w;
                node.style.height = orig_h;
                node.style.box_sizing = orig_bs;
                node
            }
            _ => layout_grid_child(
                ctx,
                ln,
                &items[cell.item],
                cell_x,
                cell_y,
                cell_w,
                Some(cell_h),
                pos_cb,
                None,
            ),
        };
        let mb = child.dims.margin_box();
        let align_block = child.style.align_self.unwrap_or(parent_style.align_items);
        let align_inline = child.style.justify_self.unwrap_or(parent_style.justify_items);
        let dx = flex_align::cross_offset(
            align_block,
            cell_w - mb.width,
            child.style.margin_left.is_auto(),
            child.style.margin_right.is_auto(),
            block_rtl,
            0.,
        );
        let dy = flex_align::cross_offset(
            align_inline,
            cell_h - mb.height,
            child.style.margin_top.is_auto(),
            child.style.margin_bottom.is_auto(),
            inline_rtl,
            0.,
        );
        child.translate_subtree(cell_x + dx - mb.x, cell_y + dy - mb.y);
        ln.children.push(child);
    }
    col_total
}
