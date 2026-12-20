//! Row flex layout. Measure each line before distributing cross-axis
//! space. A wrapping container can have a single line and still use
//! align-content. Only nowrap has the single-line clamping rule.
use super::flex_align::{cross_offset, distribute, physical};
use super::*;

struct Line {
    boxes: Vec<LayoutNode>,
    height: f32,
    ascent: f32,
}

fn stretch(style: &ComputedStyle, parent: &ComputedStyle) -> bool {
    style.align_self.unwrap_or(parent.align_items) == AlignItems::Stretch
        && style.height.is_auto()
        && !style.height_intrinsic.is_intrinsic()
        && !style.margin_top.is_auto()
        && !style.margin_bottom.is_auto()
}

fn lay_item(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    outer_width: f32,
    outer_height: Option<f32>,
    cw: f32,
    cb: Rect,
) -> LayoutNode {
    let (pad, border, margin) = resolve_edges(style, cw);
    let mut forced = style.clone();
    // Keep box-sizing intact: forcing a border-box width must not also
    // change how authored height and min/max constraints are interpreted.
    let content_box = style.box_sizing != BoxSizing::BorderBox;
    let dx = if content_box {
        pad.horizontal() + border.horizontal()
    } else {
        0.
    };
    forced.width = LengthVal::Px((outer_width - margin.horizontal() - dx).max(0.));
    if let Some(height) = outer_height {
        let dy = if content_box {
            pad.vertical() + border.vertical()
        } else {
            0.
        };
        forced.height = LengthVal::Px((height - margin.vertical() - dy).max(0.));
    }
    if forced.margin_left.is_auto() {
        forced.margin_left = LengthVal::zero();
    }
    if forced.margin_right.is_auto() {
        forced.margin_right = LengthVal::zero();
    }
    let mut node = LayoutNode::new(Some(id), forced);
    node.bfc_item = true;
    layout_block(ctx, &mut node, 0., 0., cw, cb);
    node.style = style.clone();
    node
}

pub(super) fn arrange(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    item_ids: Vec<FlexChild>,
    pos_cb: Rect,
    definite_height: Option<f32>,
    containing_height: f32,
) -> f32 {
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let main_gap = ln.style.column_gap;
    let cross_gap = ln.style.row_gap;
    let single = ln.style.flex_wrap == FlexWrap::Nowrap;
    let reverse = (ln.style.flex_direction == FlexDirection::RowReverse) ^ ln.style.direction_rtl;
    let cross_reverse = ln.style.flex_wrap == FlexWrap::WrapReverse;
    // Measure base widths of flex items
    struct RowItem {
        child: FlexChild,
        style: ComputedStyle,
        size: crate::flex::Size,
    }
    let mut items = Vec::with_capacity(item_ids.len());
    for child in item_ids {
        match &child {
            FlexChild::Pseudo { .. } => {
                let (style, text) = child.generated(ctx.styles, &ln.style).unwrap();
                let style_owned = style.clone();
                let text = apply_text_transform(text, style_owned.text_transform).into_owned();
                let (pad, border, margin) = resolve_edges(&style_owned, cw);
                let edges = pad.horizontal() + border.horizontal() + margin.horizontal();
                let outer = |w: f32| {
                    if style_owned.box_sizing == BoxSizing::BorderBox {
                        (w + margin.horizontal()).max(edges)
                    } else {
                        w.max(0.) + edges
                    }
                };
                let natural = ctx.fonts.measure_style(&text, &style_owned) + edges;
                let min_c = min_content_text_width(ctx.fonts, &text, &style_owned) + edges;
                let specified = style_owned.width.resolve(cw).map(outer);
                let intrinsic_basis = (style_owned.flex_basis.is_auto()
                    && style_owned.flex_basis_intrinsic.is_intrinsic())
                .then(|| match style_owned.flex_basis_intrinsic {
                    IntrinsicSize::MinContent => min_c,
                    IntrinsicSize::FitContent => natural.min(cw.max(min_c)),
                    IntrinsicSize::FitContentFn => style_owned
                        .get_sizing_fn("flex-basis")
                        .and_then(|l| l.resolve(cw))
                        .map(outer)
                        .map_or(natural, |arg| natural.min(arg.max(min_c))),
                    IntrinsicSize::Stretch => cw.max(edges),
                    IntrinsicSize::StretchFn => style_owned
                        .get_sizing_fn("flex-basis")
                        .and_then(|l| l.resolve(cw))
                        .map(outer)
                        .unwrap_or(cw.max(edges)),
                    _ => natural,
                });
                let base = style_owned
                    .flex_basis
                    .resolve(cw)
                    .map(outer)
                    .or(intrinsic_basis)
                    .or(specified)
                    .unwrap_or(natural);
                let max = style_owned.max_width.resolve(cw).map(outer).unwrap_or(f32::INFINITY);
                let min = style_owned.min_width.resolve(cw).map(outer).unwrap_or_else(|| {
                    if style_owned.overflow_hidden || style_owned.overflow_y_scrollable {
                        edges
                    } else {
                        let word = min_content_text_width(ctx.fonts, &text, &style_owned);
                        (word + edges).min(specified.unwrap_or(f32::INFINITY)).min(max)
                    }
                });
                items.push(RowItem {
                    child,
                    size: crate::flex::Size {
                        base,
                        edges,
                        min,
                        max,
                        grow: style_owned.flex_grow,
                        shrink: style_owned.flex_shrink,
                    },
                    style: style_owned,
                });
            }
            FlexChild::TextRun(run) => {
                let tw = measure_flow_items_intrinsic_width(ctx, run, &ln.style);
                items.push(RowItem {
                    child,
                    style: ComputedStyle::inherit_from(&ln.style),
                    size: crate::flex::Size {
                        base: tw,
                        edges: 0.,
                        min: 0.,
                        max: f32::INFINITY,
                        grow: 0.,
                        shrink: 1.,
                    },
                });
            }
            FlexChild::Node(id) => {
                let id = *id;
                let cst = ctx.styles[&id].clone();
                let (pad, bdr, mar) = resolve_edges(&cst, cw);
                let h_pb = pad.horizontal() + bdr.horizontal();
                let pb_m = h_pb + mar.horizontal();
                let outer = |width: f32| {
                    if cst.box_sizing == BoxSizing::BorderBox {
                        (width + mar.horizontal()).max(pb_m)
                    } else {
                        width.max(0.) + pb_m
                    }
                };
                let avail_c = (cw - pb_m).max(0.);
                let specified = cst.width.resolve(cw).map(outer).or_else(|| {
                    (cst.width.is_auto() && cst.width_intrinsic.is_intrinsic()).then(|| {
                        resolve_intrinsic_content_width(
                            ctx,
                            id,
                            &cst,
                            "width",
                            cst.width_intrinsic,
                            cw,
                            h_pb,
                            avail_c,
                            false,
                        )
                            + pb_m
                    })
                });
                // Flex base size uses a definite cross size before falling back
                // to max-content. Replaced elements may supply a natural ratio
                // even if the author did not specify an aspect-ratio.
                let is_auto_basis =
                    cst.flex_basis.is_auto() && !cst.flex_basis_intrinsic.is_intrinsic();
                let transferred = if ((is_auto_basis && specified.is_none())
                    || cst.flex_basis_intrinsic == IntrinsicSize::Content)
                    && resolve_height_len(&cst.height, definite_height.unwrap_or(0.)).is_some()
                {
                    let h = definite_height.unwrap_or(0.);
                    transferred_width(&cst, h, &pad, &bdr)
                        .map(outer)
                        .or_else(|| {
                            let name = ctx.doc.as_element(id)?.tag_name.as_str();
                            if !matches!(name, "img" | "svg" | "video" | "canvas" | "object") {
                                return None;
                            }
                            intrinsic_replaced_size(ctx, id, &cst, cw, h).map(|(w, _)| w + pb_m)
                        })
                } else {
                    None
                };
                let intrinsic_basis =
                    (cst.flex_basis.is_auto() && cst.flex_basis_intrinsic.is_intrinsic()).then(
                        || {
                            if cst.flex_basis_intrinsic == IntrinsicSize::Content
                                && let Some(tw) = transferred
                            {
                                return tw;
                            }
                            resolve_intrinsic_content_width(
                                ctx,
                                id,
                                &cst,
                                "flex-basis",
                                cst.flex_basis_intrinsic,
                                cw,
                                h_pb,
                                avail_c,
                                true,
                            ) + pb_m
                        },
                    );
                let base = cst
                    .flex_basis
                    .resolve(cw)
                    .map(outer)
                    .or(intrinsic_basis)
                    .or(specified)
                    .or(transferred)
                    .unwrap_or_else(|| measure_intrinsic_width(ctx, id));
                let max = cst
                    .max_width
                    .resolve(cw)
                    .map(outer)
                    .or_else(|| {
                        cst.max_width_intrinsic.is_intrinsic().then(|| {
                            resolve_intrinsic_content_width(
                                ctx,
                                id,
                                &cst,
                                "max-width",
                                cst.max_width_intrinsic,
                                cw,
                                h_pb,
                                avail_c,
                                true,
                            ) + pb_m
                        })
                    })
                    .unwrap_or(f32::INFINITY);
                let min = if let Some(w) = cst.min_width.resolve(cw) {
                    outer(w)
                } else if cst.min_width_intrinsic.is_intrinsic() {
                    resolve_intrinsic_content_width(
                        ctx,
                        id,
                        &cst,
                        "min-width",
                        cst.min_width_intrinsic,
                        cw,
                        h_pb,
                        avail_c,
                        true,
                    ) + pb_m
                } else if cst.overflow_hidden || cst.overflow_y_scrollable {
                    pb_m
                } else {
                    flex_min_content_width(ctx, id)
                        .min(specified.or(transferred).unwrap_or(f32::INFINITY))
                        .min(max)
                        .max(pb_m)
                };
                items.push(RowItem {
                    child,
                    size: crate::flex::Size {
                        base,
                        edges: pb_m,
                        min,
                        max,
                        grow: cst.flex_grow,
                        shrink: cst.flex_shrink,
                    },
                    style: cst,
                });
            }
        }
    }

    // Partition into flex lines (`nowrap` vs `wrap`)
    let mut flex_lines: Vec<Vec<RowItem>> = Vec::new();
    let mut cur_line: Vec<RowItem> = Vec::new();
    let mut cur_w = 0.0f32;

    for item in items {
        let add_gap = if cur_line.is_empty() { 0.0 } else { main_gap };
        if !single && !cur_line.is_empty() && cur_w + add_gap + item.size.hypothetical() > cw + 0.5
        {
            flex_lines.push(std::mem::take(&mut cur_line));
            cur_w = item.size.hypothetical();
            cur_line.push(item);
        } else {
            cur_w += add_gap + item.size.hypothetical();
            cur_line.push(item);
        }
    }
    if !cur_line.is_empty() {
        flex_lines.push(cur_line);
    }

    let mut lines = Vec::with_capacity(flex_lines.len());
    for fline in flex_lines {
        let gaps_total = main_gap * (fline.len().saturating_sub(1) as f32);
        let sizes: Vec<_> = fline.iter().map(|item| item.size).collect();
        let widths = crate::flex::resolve(&sizes, cw - gaps_total);

        let mut line_boxes: Vec<LayoutNode> = Vec::with_capacity(fline.len());
        let mut line_cross_h = 0.0f32;

        for (item, target_outer_w) in fline.iter().zip(widths) {
            match &item.child {
                FlexChild::Pseudo { .. } => {
                    let node = generated::flex_box(ctx, ln, &item.child, Some(target_outer_w), definite_height.unwrap_or(0.));
                    line_cross_h = line_cross_h.max(node.dims.margin_box().height);
                    line_boxes.push(node);
                }
                FlexChild::TextRun(run) => {
                    let mut tbox = LayoutNode::new(None, item.style.clone());
                    let used_h = layout_inline_flow_items(
                        ctx,
                        &mut tbox,
                        run,
                        0.0,
                        0.0,
                        target_outer_w.max(1.0),
                        pos_cb,
                        false,
                        false,
                    );
                    if let Some(pdom) = ln.dom_node {
                        for tr in &mut tbox.text_runs {
                            if tr.style_node == NodeId(0) {
                                tr.style_node = pdom;
                            }
                        }
                    }
                    tbox.dims.content.width = target_outer_w;
                    tbox.dims.content.height = used_h;
                    line_cross_h = line_cross_h.max(used_h);
                    line_boxes.push(tbox);
                }
                FlexChild::Node(id) => {
                    let id = *id;
                    let height = if single && stretch(&item.style, &ln.style) {
                        definite_height
                    } else {
                        None
                    };
                    let node = lay_item(
                        ctx,
                        id,
                        &item.style,
                        target_outer_w,
                        height,
                        cw,
                        pos_cb,
                    );
                    line_cross_h = line_cross_h.max(node.dims.margin_box().height);
                    line_boxes.push(node);
                }
            }
        }
        let mut ascent = 0_f32;
        let mut descent = 0_f32;
        for item in &line_boxes {
            if item.style.align_self.unwrap_or(ln.style.align_items) == AlignItems::Baseline
                && !item.style.margin_top.is_auto()
                && !item.style.margin_bottom.is_auto()
            {
                let baseline = first_baseline_offset(item);
                ascent = ascent.max(baseline);
                descent = descent.max(item.dims.margin_box().height - baseline);
            }
        }
        line_cross_h = line_cross_h.max(ascent + descent);
        lines.push(Line {
            boxes: line_boxes,
            height: line_cross_h,
            ascent,
        });
    }

    let natural = lines.iter().map(|l| l.height).sum::<f32>()
        + cross_gap * lines.len().saturating_sub(1) as f32;
    let height = definite_height.unwrap_or_else(|| {
        apply_explicit_height_constraints(
            &ln.style,
            containing_height,
            &ln.dims.padding,
            &ln.dims.border,
            natural,
        )
    });
    let cross = distribute(
        ln.style.align_content,
        height - natural,
        lines.len(),
        cross_reverse,
        true,
    );
    let mut start = if single { 0. } else { cross.start };
    for Line {
        boxes: line_boxes,
        height: line_height,
        ascent,
    } in lines
    {
        let line_cross_h = if single {
            height
        } else {
            line_height + cross.stretch
        };
        let line_y = cy + physical(cross_reverse, height, start, line_cross_h);
        let gaps_total = main_gap * line_boxes.len().saturating_sub(1) as f32;
        let actual_used: f32 = line_boxes
            .iter()
            .map(|b| b.dims.margin_box().width)
            .sum::<f32>()
            + gaps_total;
        let free = cw - actual_used;
        let rem = free.max(0.0);
        let auto_margin_count: usize = line_boxes
            .iter()
            .map(|b| {
                usize::from(b.style.margin_left.is_auto())
                    + usize::from(b.style.margin_right.is_auto())
            })
            .sum();
        let auto_margin_unit = if auto_margin_count > 0 && rem > 0.0 {
            rem / auto_margin_count as f32
        } else {
            0.0
        };
        let mut main = distribute(
            ln.style.justify_content,
            free,
            line_boxes.len(),
            reverse,
            false,
        );
        if auto_margin_unit > 0. {
            main = Default::default();
        }
        let mut cursor = main.start;
        for mut ibox in line_boxes {
            let left = ibox.style.margin_left.is_auto();
            let right = ibox.style.margin_right.is_auto();
            if if reverse { right } else { left } {
                cursor += auto_margin_unit;
            }
            let align = ibox.style.align_self.unwrap_or(ln.style.align_items);
            if stretch(&ibox.style, &ln.style) {
                let extra_v = ibox.dims.padding.vertical()
                    + ibox.dims.border.vertical()
                    + ibox.dims.margin.vertical();
                let target = apply_explicit_height_constraints(
                    &ibox.style,
                    definite_height.unwrap_or(0.),
                    &ibox.dims.padding,
                    &ibox.dims.border,
                    (line_cross_h - extra_v).max(0.),
                );
                // Descendant percentages and nested flex alignment use the
                // stretched height. Even when the hypothetical height already
                // matches the line, auto-height items whose direct child uses a
                // percentage height need one pass with a definite height (e.g.
                // the DuckDuckGo captcha tile image over a floated ::before
                // spacer). Avoid an unconditional extra pass for every nested
                // flex box: that would multiply work at each nesting level.
                let percentage_child = ibox.children.iter().any(|c| {
                    matches!(
                        c.style.height,
                        LengthVal::Percent(_) | LengthVal::Math(_)
                    ) || (matches!(ibox.style.display, Display::Flex | Display::InlineFlex)
                        && matches!(ibox.style.flex_direction, FlexDirection::Column | FlexDirection::ColumnReverse)
                        && matches!(c.style.flex_basis, LengthVal::Percent(p) if p != 0.))
                });
                if ((target - ibox.dims.content.height).abs() > 0.01
                    || ibox.style.height.is_auto() && percentage_child)
                    && let Some(id) = ibox.dom_node
                    && !ibox.children.is_empty()
                    && ctx.flex_pass < 3
                {
                    ctx.flex_pass += 1;
                    ibox = lay_item(
                        ctx,
                        id,
                        &ibox.style,
                        ibox.dims.margin_box().width,
                        Some(line_cross_h),
                        cw,
                        pos_cb,
                    );
                    ctx.flex_pass -= 1;
                }
                ibox.dims.content.height = target;
            }
            let mb = ibox.dims.margin_box();
            let baseline = if align == AlignItems::Baseline {
                ascent - first_baseline_offset(&ibox)
            } else {
                0.
            };
            let dy = cross_offset(
                align,
                line_cross_h - mb.height,
                ibox.style.margin_top.is_auto(),
                ibox.style.margin_bottom.is_auto(),
                cross_reverse,
                baseline,
            );
            let x = cx + physical(reverse, cw, cursor, mb.width);
            ibox.translate_subtree(x - mb.x, line_y + dy - mb.y);
            // Auto margins have already moved the item. Record their used
            // values for CSSOM without counting them again in the cursor.
            if left { ibox.dims.margin.left = auto_margin_unit; }
            if right { ibox.dims.margin.right = auto_margin_unit; }
            if ibox.style.margin_top.is_auto() { ibox.dims.margin.top = dy; }
            if ibox.style.margin_bottom.is_auto() {
                ibox.dims.margin.bottom = (line_cross_h - mb.height - dy).max(0.);
            }
            cursor += mb.width + main_gap + main.between;
            if if reverse { left } else { right } {
                cursor += auto_margin_unit;
            }
            ln.children.push(ibox);
        }
        start += line_cross_h + cross_gap + cross.between;
    }
    height
}
