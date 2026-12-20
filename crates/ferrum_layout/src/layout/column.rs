//! Main-axis sizing for a column flex line. The initial layout measures
//! natural content. The resolved heights determine nested scrollports.
use super::*;
use crate::flex::{Size, resolve};
use ferrum_css::style::Overflow;

fn measure(item: &LayoutNode, main: f32) -> Size {
    let s = &item.style;
    let pb = item.dims.padding.vertical() + item.dims.border.vertical();
    let margin = item.dims.margin.vertical();
    let edges = pb + margin;
    let outer = |v: f32| {
        if s.box_sizing == BoxSizing::BorderBox {
            v.max(pb) + margin
        } else {
            v.max(0.) + edges
        }
    };
    let limit = |val: &LengthVal| resolve_height_len(val, main).map(outer);
    let measured = item.dims.margin_box().height;
    let natural_outer = item.natural_height.map_or(measured, |height| height + edges);
    let preferred = limit(&s.height);
    let max = limit(&s.max_height).unwrap_or(f32::INFINITY);
    let min = limit(&s.min_height).unwrap_or_else(|| {
        if !matches!(s.overflow_y, Overflow::Visible | Overflow::Clip) {
            return edges;
        }
        natural_outer.min(preferred.unwrap_or(f32::INFINITY)).min(max)
    });
    let intrinsic_basis = (s.flex_basis.is_auto() && s.flex_basis_intrinsic.is_intrinsic()).then(
        || match s.flex_basis_intrinsic {
            IntrinsicSize::FitContent => {
                if main > 0.0 {
                    natural_outer.min(main.max(natural_outer))
                } else {
                    natural_outer
                }
            }
            IntrinsicSize::FitContentFn => s
                .get_sizing_fn("flex-basis")
                .and_then(limit)
                .map_or(natural_outer, |arg| natural_outer.min(arg.max(edges))),
            IntrinsicSize::Stretch => {
                if main > 0.0 {
                    main.max(edges)
                } else {
                    natural_outer
                }
            }
            IntrinsicSize::StretchFn => s
                .get_sizing_fn("flex-basis")
                .and_then(limit)
                .unwrap_or(natural_outer),
            _ => natural_outer,
        },
    );
    Size {
        base: limit(&s.flex_basis)
            .or(intrinsic_basis)
            .or(preferred)
            .unwrap_or(measured),
        edges,
        min,
        max,
        grow: s.flex_grow,
        shrink: s.flex_shrink,
    }
}

use super::flex_align::{cross_offset, distribute, physical};

struct Line {
    boxes: Vec<LayoutNode>,
    sizes: Vec<Size>,
    width: f32,
    used: f32,
}

impl Line {
    fn new() -> Self {
        Self {
            boxes: Vec::new(),
            sizes: Vec::new(),
            width: 0.,
            used: 0.,
        }
    }
}

fn clamp_stretched_content_width(
    ctx: &mut LayoutSession<'_, '_>,
    id: Option<NodeId>,
    style: &ComputedStyle,
    cw: f32,
    pb: f32,
    avail_c: f32,
) -> f32 {
    let border_box = style.box_sizing == BoxSizing::BorderBox;
    let mut content_w = avail_c;
    if let Some(max) = style.max_width.resolve(cw) {
        let xw = if border_box {
            (max - pb).max(0.)
        } else {
            max.max(0.)
        };
        content_w = content_w.min(xw);
    } else if matches!(style.max_width, LengthVal::None)
        && style.max_width_intrinsic.is_intrinsic()
        && let Some(id) = id
    {
        let xw = resolve_intrinsic_content_width(
            ctx,
            id,
            style,
            "max-width",
            style.max_width_intrinsic,
            cw,
            pb,
            avail_c,
            true,
        );
        content_w = content_w.min(xw.max(0.));
    }
    if let Some(min) = style.min_width.resolve(cw) {
        let mw = if border_box {
            (min - pb).max(0.)
        } else {
            min.max(0.)
        };
        content_w = content_w.max(mw);
    } else if style.min_width.is_auto()
        && style.min_width_intrinsic.is_intrinsic()
        && let Some(id) = id
    {
        let mw = resolve_intrinsic_content_width(
            ctx,
            id,
            style,
            "min-width",
            style.min_width_intrinsic,
            cw,
            pb,
            avail_c,
            true,
        );
        content_w = content_w.max(mw.max(0.));
    }
    content_w
}

fn stretch(item: &ComputedStyle, parent: &ComputedStyle) -> bool {
    item.align_self.unwrap_or(parent.align_items) == AlignItems::Stretch
        && !item.margin_left.is_auto()
        && !item.margin_right.is_auto()
        && item.width.is_auto()
        && !item.width_intrinsic.is_intrinsic()
}

fn initial_text_run(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &LayoutNode,
    run: &[FlowItem],
    cb: Rect,
    single: bool,
) -> LayoutNode {
    let cw = parent.dims.content.width;
    let mut tbox = LayoutNode::new(None, ComputedStyle::inherit_from(&parent.style));
    let width = if single && parent.style.align_items == AlignItems::Stretch {
        cw
    } else {
        measure_flow_items_intrinsic_width(ctx, run, &parent.style).min(cw)
    };
    let h = layout_inline_flow_items(ctx, &mut tbox, run, 0.0, 0.0, width.max(1.0), cb, false, false);
    if let Some(pdom) = parent.dom_node {
        for tr in &mut tbox.text_runs {
            if tr.style_node == NodeId(0) {
                tr.style_node = pdom;
            }
        }
    }
    tbox.dims.content.width = width;
    tbox.dims.content.height = h;
    tbox
}

fn initial(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &LayoutNode,
    id: NodeId,
    cb: Rect,
    single: bool,
) -> LayoutNode {
    let cw = parent.dims.content.width;

    let style = ctx.styles[&id].clone();
    let mut item = LayoutNode::new(Some(id), style.clone());
    item.bfc_item = true;
    if style.margin_left.is_auto() {
        item.style.margin_left = LengthVal::zero();
    }
    if style.margin_right.is_auto() {
        item.style.margin_right = LengthVal::zero();
    }
    let mut fit = None;
    if style.width.is_auto() && !style.width_intrinsic.is_intrinsic() {
        if !single || !stretch(&style, &parent.style) {
            fit = Some(
                measure_intrinsic_width(ctx, id)
                    .min(cw)
                    .max(min_content_width(ctx, id)),
            );
        } else if ctx.doc.as_element(id).is_some_and(|el| {
            matches!(
                el.tag_name.as_str(),
                "img"
                    | "canvas"
                    | "svg"
                    | "video"
                    | "audio"
                    | "object"
                    | "iframe"
                    | "input"
                    | "select"
                    | "textarea"
            )
        }) {
            // Constrain a replaced element before computing its intrinsic ratio.
            let (pad, border, margin) = resolve_edges(&style, cw);
            let pb = pad.horizontal() + border.horizontal();
            let avail_c = (cw - margin.horizontal() - pb).max(0.);
            let content_w = clamp_stretched_content_width(ctx, Some(id), &style, cw, pb, avail_c);
            item.style.width = LengthVal::Px(
                content_w
                    + if style.box_sizing == BoxSizing::BorderBox {
                        pb
                    } else {
                        0.
                    },
            );
        }
    }
    layout_box_internal(ctx, &mut item, 0., 0., cw.max(fit.unwrap_or(0.)), cb, fit);
    item.style = style;
    item
}

fn resize(
    ctx: &mut LayoutSession<'_, '_>,
    item: &mut LayoutNode,
    cb: Rect,
    cw: f32,
    height: f32,
    outer_width: Option<f32>,
) {
    let mut forced = item.style.clone();
    let border_box = forced.box_sizing == BoxSizing::BorderBox;
    let pb = item.dims.padding.horizontal() + item.dims.border.horizontal();
    let content_width = if let Some(w) = outer_width {
        let avail_c = (w - item.dims.margin.horizontal() - pb).max(0.);
        clamp_stretched_content_width(ctx, item.dom_node, &forced, cw, pb, avail_c)
    } else {
        item.dims.content.width
    };
    if (height - item.dims.content.height).abs() < 0.01
        && (content_width - item.dims.content.width).abs() < 0.01
    {
        return;
    }
    if let Some(id) = item.dom_node
        && !item.children.is_empty()
        && ctx.flex_pass < 3
    {
        // Relayout once with the resolved main and cross size so descendants
        // see a definite containing block. Limit nested second passes.
        forced.height = LengthVal::Px(
            height
                + if border_box {
                    item.dims.padding.vertical() + item.dims.border.vertical()
                } else {
                    0.
                },
        );
        forced.width = LengthVal::Px(content_width + if border_box { pb } else { 0. });
        if forced.margin_left.is_auto() {
            forced.margin_left = LengthVal::zero();
        }
        if forced.margin_right.is_auto() {
            forced.margin_right = LengthVal::zero();
        }
        let mut next = LayoutNode::new(Some(id), forced);
        ctx.flex_pass += 1;
        layout_block(ctx, &mut next, 0., 0., cw, cb);
        ctx.flex_pass -= 1;
        next.style = item.style.clone();
        *item = next;
    }
    item.dims.content.width = content_width;
    item.dims.content.height = height;
}

pub(super) fn arrange(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    ids: Vec<FlexChild>,
    cb: Rect,
    definite: Option<f32>,
    containing_height: f32,
) -> f32 {
    let gap = parent.style.row_gap;
    let cross_gap = parent.style.column_gap;
    let width = parent.dims.content.width;
    let reverse = parent.style.flex_direction == FlexDirection::ColumnReverse;
    let single = parent.style.flex_wrap == FlexWrap::Nowrap;
    let cross_reverse = (parent.style.flex_wrap == FlexWrap::WrapReverse) ^ parent.style.direction_rtl;
    let limit = definite.unwrap_or_else(|| {
        apply_explicit_height_constraints(
            &parent.style,
            containing_height,
            &parent.dims.padding,
            &parent.dims.border,
            f32::INFINITY,
        )
    });
    let mut lines = Vec::new();
    let mut line = Line::new();
    for child in ids {
        let item = match &child {
            FlexChild::Node(id) => initial(ctx, parent, *id, cb, single),
            FlexChild::TextRun(run) => initial_text_run(ctx, parent, run, cb, single),
            FlexChild::Pseudo { .. } => {
                let (style, _) = child.generated(ctx.styles, &parent.style).unwrap();
                let outer = (single && stretch(style, &parent.style)).then_some(width);
                generated::flex_box(ctx, parent, &child, outer, definite.unwrap_or(0.))
            }
        };
        let size = measure(&item, definite.unwrap_or(0.));
        let mb = item.dims.margin_box();
        if !single && !line.boxes.is_empty() && line.used + gap + size.hypothetical() > limit + 0.01
        {
            lines.push(line);
            line = Line::new();
        }
        if !line.boxes.is_empty() {
            line.used += gap;
        }
        line.width = line.width.max(mb.width);
        line.used += size.hypothetical();
        line.boxes.push(item);
        line.sizes.push(size);
    }
    lines.push(line);
    let main = definite.unwrap_or_else(|| {
        let natural = lines
            .iter()
            .map(|l| {
                l.boxes
                    .iter()
                    .zip(&l.sizes)
                    .map(|(b, s)| b.dims.margin_box().height.max(s.hypothetical()))
                    .sum::<f32>()
                    + gap * l.boxes.len().saturating_sub(1) as f32
            })
            .fold(0., f32::max);
        apply_explicit_height_constraints(
            &parent.style,
            containing_height,
            &parent.dims.padding,
            &parent.dims.border,
            natural,
        )
    });
    let total_width = lines.iter().map(|l| l.width).sum::<f32>()
        + cross_gap * lines.len().saturating_sub(1) as f32;
    let cross = distribute(
        parent.style.align_content,
        width - total_width,
        lines.len(),
        cross_reverse,
        true,
    );
    let mut start = if single { 0. } else { cross.start };

    for Line {
        mut boxes,
        sizes,
        width: natural_width,
        ..
    } in lines
    {
        let count = boxes.len();
        let gaps = gap * count.saturating_sub(1) as f32;
        let line_width = if single {
            width
        } else {
            natural_width + cross.stretch
        };
        let x = parent.dims.content.x + physical(cross_reverse, width, start, line_width);
        let targets = resolve(&sizes, main - gaps);
        for ((item, target), size) in boxes.iter_mut().zip(targets).zip(&sizes) {
            let h = (target - size.edges).max(0.);
            let w = stretch(&item.style, &parent.style).then_some(line_width);
            resize(ctx, item, cb, width, h, w);
        }
        let free = main
            - gaps
            - boxes
                .iter()
                .map(|b| b.dims.margin_box().height)
                .sum::<f32>();
        let autos: usize = boxes
            .iter()
            .map(|b| {
                usize::from(b.style.margin_top.is_auto())
                    + usize::from(b.style.margin_bottom.is_auto())
            })
            .sum();
        let unit = if autos == 0 {
            0.
        } else {
            free.max(0.) / autos as f32
        };
        let space = if unit > 0. {
            Default::default()
        } else {
            distribute(parent.style.justify_content, free, count, reverse, false)
        };
        let baseline_group_width = boxes
            .iter()
            .filter(|b| {
                b.style.align_self.unwrap_or(parent.style.align_items) == AlignItems::Baseline
                    && !b.style.margin_left.is_auto()
                    && !b.style.margin_right.is_auto()
            })
            .map(|b| b.dims.margin_box().width)
            .fold(0.0f32, f32::max);
        let baseline_group_dx = if cross_reverse && baseline_group_width > 0.0 {
            (line_width - baseline_group_width).max(0.0)
        } else {
            0.0
        };
        let mut cursor = space.start;
        for mut item in boxes {
            let mb = item.dims.margin_box();
            let top = item.style.margin_top.is_auto();
            let bottom = item.style.margin_bottom.is_auto();
            if if reverse { bottom } else { top } {
                cursor += unit;
            }
            let align = item.style.align_self.unwrap_or(parent.style.align_items);
            let dx = cross_offset(
                align,
                line_width - mb.width,
                item.style.margin_left.is_auto(),
                item.style.margin_right.is_auto(),
                cross_reverse,
                baseline_group_dx,
            );
            let y = parent.dims.content.y + physical(reverse, main, cursor, mb.height);
            item.translate_subtree(x + dx - mb.x, y - mb.y);
            if top { item.dims.margin.top = unit; }
            if bottom { item.dims.margin.bottom = unit; }
            if item.style.margin_left.is_auto() { item.dims.margin.left = dx; }
            if item.style.margin_right.is_auto() {
                item.dims.margin.right = (line_width - mb.width - dx).max(0.);
            }
            cursor += mb.height + gap + space.between;
            if if reverse { top } else { bottom } {
                cursor += unit;
            }
            parent.children.push(item);
        }
        start += line_width + cross_gap + cross.between;
    }
    main
}
