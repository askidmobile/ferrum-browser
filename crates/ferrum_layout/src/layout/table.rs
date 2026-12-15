//! Table formatting. Reserve slots before measuring columns, so both
//! rowspan and colspan have the same meaning in sizing and placement.

use super::*;
use ferrum_css::style::CellAlign;
use std::ops::Range;

const MAX_COLS: usize = 1024;

#[derive(Debug)]
struct Cell {
    id: NodeId,
    cols: Range<usize>,
    rows: Range<usize>,
}
struct Row {
    id: Option<NodeId>,
    group: Option<NodeId>,
    cells: Vec<Cell>,
}
#[derive(Default)]
struct Model {
    rows: Vec<Row>,
    columns: Vec<LengthVal>,
    captions: Vec<NodeId>,
    count: usize,
}

fn span(ctx: &LayoutSession, id: NodeId, attr: &str) -> usize {
    ctx.doc
        .get_attribute(id, attr)
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1)
}

fn visible(ctx: &LayoutSession, id: NodeId) -> bool {
    ctx.styles
        .get(&id)
        .is_some_and(|st| st.display != Display::None && !is_out_of_flow(st))
}

impl Model {
    fn collect(ctx: &LayoutSession, id: NodeId) -> Self {
        let mut model = Self::default();
        let mut direct = Vec::new();
        let mut anonymous = Vec::new();
        let flush = |model: &mut Self, direct: &mut Vec<NodeId>, anonymous: &mut Vec<NodeId>| {
            if !direct.is_empty() {
                model.group(ctx, None, &std::mem::take(direct));
            }
            if !anonymous.is_empty() {
                let r = model.rows.len();
                let cells = std::mem::take(anonymous)
                    .into_iter()
                    .take(MAX_COLS)
                    .enumerate()
                    .map(|(i, id)| Cell {
                        id,
                        cols: i..i + 1,
                        rows: r..r + 1,
                    })
                    .collect::<Vec<_>>();
                model.count = model.count.max(cells.len());
                model.rows.push(Row {
                    id: None,
                    group: None,
                    cells,
                });
            }
        };
        let mut footers = Vec::new();
        for child in ctx
            .doc
            .flat_elements(id)
            .into_iter()
            .filter(|&c| visible(ctx, c))
        {
            match ctx.styles[&child].display {
                Display::TableRow => {
                    if !anonymous.is_empty() {
                        flush(&mut model, &mut direct, &mut anonymous);
                    }
                    direct.push(child);
                }
                Display::TableRowGroup => {
                    flush(&mut model, &mut direct, &mut anonymous);
                    let group = ctx
                        .doc
                        .flat_elements(child)
                        .into_iter()
                        .filter(|&r| visible(ctx, r))
                        .collect::<Vec<_>>();
                    if ctx
                        .doc
                        .as_element(child)
                        .is_some_and(|el| el.tag_name == "tfoot")
                    {
                        footers.push((child, group));
                    } else {
                        model.group(ctx, Some(child), &group);
                    }
                }
                Display::TableCaption => model.captions.push(child),
                Display::TableColumn => model.column(ctx, child),
                Display::TableColumnGroup => {
                    let cols = ctx.doc.flat_elements(child);
                    if cols.is_empty() {
                        model.column(ctx, child);
                    }
                    for col in cols.into_iter().filter(|&c| visible(ctx, c)) {
                        model.column(ctx, col);
                    }
                }
                _ => {
                    if !direct.is_empty() {
                        flush(&mut model, &mut direct, &mut anonymous);
                    }
                    anonymous.push(child);
                }
            }
        }
        flush(&mut model, &mut direct, &mut anonymous);
        for (id, group) in footers {
            model.group(ctx, Some(id), &group);
        }
        model
    }

    fn column(&mut self, ctx: &LayoutSession, id: NodeId) {
        let n = span(ctx, id, "span")
            .clamp(1, MAX_COLS)
            .min(MAX_COLS - self.columns.len());
        self.columns
            .extend(std::iter::repeat_n(ctx.styles[&id].width.clone(), n));
        self.count = self.count.max(self.columns.len());
    }

    fn group(&mut self, ctx: &LayoutSession, group: Option<NodeId>, ids: &[NodeId]) {
        let end = self.rows.len() + ids.len();
        let mut busy = Vec::<usize>::new();
        for &id in ids {
            let mut col = 0;
            let r = self.rows.len();
            let mut cells = Vec::new();
            for cell in ctx
                .doc
                .flat_elements(id)
                .into_iter()
                .filter(|&c| visible(ctx, c))
            {
                let width = span(ctx, cell, "colspan").clamp(1, 1000);
                // Slots from earlier rows stay reserved until the end of the
                // span. rowspan=0 is bounded by this row group.
                while col < busy.len() && busy[col] > r {
                    col += 1;
                }
                if col >= MAX_COLS {
                    break;
                }
                let next = (col + width).min(MAX_COLS);
                let last = match span(ctx, cell, "rowspan") {
                    0 => end,
                    n => (r + n.min(65534)).min(end),
                };
                if next > busy.len() {
                    busy.resize(next, 0);
                }
                for slot in &mut busy[col..next] {
                    *slot = (*slot).max(last);
                }
                cells.push(Cell {
                    id: cell,
                    cols: col..next,
                    rows: r..last,
                });
                col = next;
            }
            self.count = self.count.max(col);
            self.rows.push(Row {
                id: Some(id),
                group,
                cells,
            });
        }
    }

    fn widths(
        &self,
        ctx: &mut LayoutSession,
        style: &ComputedStyle,
        available: f32,
        gap: f32,
    ) -> Vec<f32> {
        let n = self.count;
        if n == 0 {
            return Vec::new();
        }
        let fixed = style.table_fixed && !style.width.is_auto();
        let room = (available - gap * (n + 1) as f32).max(0.);
        let mut preferred = vec![0f32; n];
        let mut minimum = vec![0f32; n];
        let mut explicit = vec![false; n];
        for (i, col) in self.columns.iter().enumerate() {
            if let Some(w) = col.resolve(room) {
                preferred[i] = w.max(0.);
                explicit[i] = true;
                if matches!(col, LengthVal::Px(_)) {
                    minimum[i] = preferred[i];
                }
            }
        }
        let mut spans = Vec::new();
        for row in self
            .rows
            .iter()
            .take(if fixed { 1 } else { self.rows.len() })
        {
            for cell in &row.cells {
                let st = &ctx.ctx.styles[&cell.id];
                let specified = st.width.resolve(room);
                let small = if fixed {
                    0.
                } else {
                    min_content_width(ctx, cell.id)
                };
                let normal = if fixed {
                    0.
                } else {
                    measure_intrinsic_width(ctx, cell.id)
                };
                let pref = specified.unwrap_or(normal).max(small);
                if cell.cols.len() == 1 {
                    let i = cell.cols.start;
                    if !fixed || !explicit[i] {
                        preferred[i] = preferred[i].max(pref);
                        minimum[i] = minimum[i].max(small);
                        explicit[i] |= specified.is_some();
                    }
                } else {
                    spans.push((cell.cols.clone(), small, pref));
                }
            }
        }
        // A spanning cell constrains the sum of its columns. Distributing
        // its entire width uniformly would enlarge every narrow row label.
        spans.sort_unstable_by_key(|(cols, _, _)| cols.len());
        for (cols, small, pref) in spans {
            let gaps = gap * (cols.len() - 1) as f32;
            for (tracks, need) in [(&mut minimum, small), (&mut preferred, pref)] {
                let deficit = need - gaps - tracks[cols.clone()].iter().sum::<f32>();
                if deficit > 0. {
                    let auto = explicit[cols.clone()].iter().filter(|&&v| !v).count();
                    for i in cols.clone() {
                        if auto == 0 || !explicit[i] {
                            tracks[i] += deficit
                                / if auto == 0 {
                                    cols.len() as f32
                                } else {
                                    auto as f32
                                };
                        }
                    }
                }
            }
        }
        for i in 0..n {
            preferred[i] = preferred[i].max(minimum[i]);
        }
        let sum = preferred.iter().sum::<f32>();
        let min = minimum.iter().sum::<f32>();
        let mut target = if style.width.is_auto() {
            sum.min(room)
        } else {
            room
        };
        for &cap in &self.captions {
            target = target.max((min_content_width(ctx, cap) - gap * (n + 1) as f32).min(room));
        }
        target = target.max(min);
        if sum > target && sum > min {
            let ratio = (target - min) / (sum - min);
            for i in 0..n {
                preferred[i] = minimum[i] + (preferred[i] - minimum[i]) * ratio;
            }
        } else if target > sum {
            let free = target - sum;
            let auto = explicit.iter().filter(|&&v| !v).count();
            let weight = preferred
                .iter()
                .enumerate()
                .filter(|(i, _)| auto == 0 || !explicit[*i])
                .map(|(_, p)| *p)
                .sum::<f32>();
            for i in 0..n {
                if auto == 0 || !explicit[i] {
                    preferred[i] += if weight > 0. && (!fixed || auto == 0) {
                        free * preferred[i] / weight
                    } else {
                        free / if auto == 0 { n as f32 } else { auto as f32 }
                    };
                }
            }
        }
        preferred
    }
}

fn captions(
    ctx: &mut LayoutSession,
    ln: &mut LayoutNode,
    pos: Rect,
    ids: &[NodeId],
    bottom: bool,
    y: &mut f32,
) {
    let origin = ln.dims.content;
    for &id in ids {
        let st = &ctx.styles[&id];
        if st.caption_bottom != bottom {
            continue;
        }
        let mut caption = LayoutNode::new(Some(id), st.clone());
        layout_block(ctx, &mut caption, origin.x, *y, origin.width, pos);
        *y += caption.dims.margin_box().height;
        ln.children.push(caption);
    }
}

pub(super) fn layout_table_children(
    ctx: &mut LayoutSession,
    ln: &mut LayoutNode,
    pos_cb: Rect,
) -> f32 {
    let Some(id) = ln.dom_node else { return 0. };
    let xgap = if ln.style.border_collapse {
        0.
    } else {
        ln.style.border_spacing
    };
    let ygap = if ln.style.border_collapse {
        0.
    } else {
        ln.style.border_spacing_y
    };
    let model = Model::collect(ctx, id);
    let widths = model.widths(ctx, &ln.style, ln.dims.content.width, xgap);
    let mut xs = vec![xgap];
    for w in &widths {
        xs.push(xs.last().unwrap() + w + xgap);
    }
    if !widths.is_empty() {
        let width = *xs.last().unwrap();
        let unused = (ln.dims.content.width - width).max(0.);
        if ln.style.margin_left.is_auto() {
            let dx = if ln.style.margin_right.is_auto() {
                unused / 2.
            } else {
                unused
            };
            ln.dims.content.x += dx;
            ln.dims.margin.left += dx;
            ln.dims.margin.right += unused - dx;
        }
        ln.dims.content.width = width;
    }
    let origin = ln.dims.content;
    let mut y = origin.y;
    let pos = Rect {
        height: 0.,
        ..pos_cb
    };
    captions(ctx, ln, pos, &model.captions, false, &mut y);
    let pad = ctx
        .doc
        .get_attribute(id, "cellpadding")
        .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.);
    let n = model.rows.len();
    let mut rows = Vec::with_capacity(n);
    let mut heights = vec![0f32; n];
    let mut constraints = vec![Vec::new(); n];
    for (r, row) in model.rows.iter().enumerate() {
        let st = row
            .id
            .and_then(|id| ctx.styles.get(&id).cloned())
            .unwrap_or_default();
        heights[r] = st.height.resolve(pos_cb.height).unwrap_or(0.).max(0.);
        let mut tr = LayoutNode::new(row.id, st);
        for cell in &row.cells {
            let x = xs[cell.cols.start];
            let width = (xs[cell.cols.end] - x - xgap).max(0.);
            let mut st = ctx.styles[&cell.id].clone();
            if st.display == Display::TableCell {
                if let Some(p) = pad {
                    let st = &mut *st;
                    for v in [
                        &mut st.padding_top,
                        &mut st.padding_right,
                        &mut st.padding_bottom,
                        &mut st.padding_left,
                    ] {
                        if *v == LengthVal::Px(1.) {
                            *v = LengthVal::Px(p);
                        }
                    }
                }
                st.margin_top = LengthVal::Px(0.);
                st.margin_left = LengthVal::Px(0.);
                st.margin_right = LengthVal::Px(0.);
                st.margin_bottom = LengthVal::Px(0.);
            }
            st.width = LengthVal::Px(width);
            st.box_sizing = BoxSizing::BorderBox;
            let mut node = LayoutNode::new(Some(cell.id), st);
            layout_block(ctx, &mut node, origin.x + x, y, width, pos);
            let needed = node.dims.border_box().height;
            if cell.rows.len() == 1 {
                heights[r] = heights[r].max(needed);
            } else {
                constraints[cell.rows.end - 1].push((r, needed));
            }
            tr.children.push(node);
        }
        rows.push(tr);
    }
    // Solve each lower bound at its last row. Prefix sums avoid traversing
    // all spanned rows again for every cell in a tall table.
    let mut ys = vec![if n > 0 { ygap } else { 0. }];
    for (r, min) in heights.iter().enumerate() {
        let mut end = ys[r] + min;
        for &(first, h) in &constraints[r] {
            end = end.max(ys[first] + h);
        }
        ys.push(end + ygap);
    }
    if n > 0 {
        let add = (pos_cb.height - ys[n]).max(0.) / n as f32;
        for (r, v) in ys.iter_mut().enumerate() {
            *v += r as f32 * add;
        }
    }
    for (r, mut tr) in rows.into_iter().enumerate() {
        let row = &model.rows[r];
        tr.dims.content = Rect {
            x: origin.x + xgap,
            y: y + ys[r],
            width: (origin.width - 2. * xgap).max(0.),
            height: (ys[r + 1] - ys[r] - ygap).max(0.),
        };
        for (node, cell) in tr.children.iter_mut().zip(&row.cells) {
            let height = ys[cell.rows.end] - ys[r] - ygap;
            let extra = (height - node.dims.border_box().height).max(0.);
            let offset = match node.style.cell_align {
                CellAlign::Middle => extra / 2.,
                CellAlign::Bottom => extra,
                _ => 0.,
            };
            node.translate_subtree(0., ys[r] + offset);
            if node.style.display == Display::TableCell {
                node.dims.translate(0., -offset);
                node.dims.content.height += extra;
            }
        }
        if let Some(group) = row.group {
            if r == 0 || model.rows[r - 1].group != Some(group) {
                let mut section = LayoutNode::new(Some(group), ctx.styles[&group].clone());
                section.dims.content = tr.dims.content;
                ln.children.push(section);
            }
            let section = ln.children.last_mut().unwrap();
            section.dims.content.height = tr.dims.content.bottom() - section.dims.content.y;
            section.children.push(tr);
        } else {
            ln.children.push(tr);
        }
    }
    y += ys[n];
    captions(ctx, ln, pos, &model.captions, true, &mut y);
    (y - origin.y).max(0.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_render::FontSystem;

    fn check(html: &str, f: impl Fn(&dyn Fn(&str) -> Rect)) {
        let doc = parse_html(html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 800.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut FontSystem::new(),
            images: &HashMap::new(),
            viewport_w: 800.,
            viewport_h: 600.,
        });
        f(&|id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()]);
    }

    #[test]
    fn captions_are_separate_from_anonymous_cells_and_margins_center_the_table() {
        check(
            r#"<body style="margin:0"><div id="table" style="display:table;margin:0 auto;border-spacing:0">
           <div id="image" style="width:250px;height:163px"></div>
           <div id="caption" style="display:table-caption;caption-side:bottom;height:30px">Some text</div>
           </div><div id="after" style="height:20px"></div></body>"#,
            |b| {
                assert_eq!(b("table").width, 250.);
                assert_eq!(b("table").x, 275.);
                assert_eq!(b("caption").width, 250.);
                assert_eq!(b("caption").y, b("image").bottom());
                assert_eq!(b("after").y, b("caption").bottom());
            },
        );
    }

    #[test]
    fn row_group_limits_zero_spans_and_spacing_is_two_dimensional() {
        check(
            r#"<table style="table-layout:fixed;width:312px;border-spacing:3px 6px">
            <colgroup><col style="width:80px"><col><col></colgroup>
            <tbody id="g"><tr style="height:40px"><td rowspan="0" id="a" style="padding:0;vertical-align:bottom">
            <div id="inner" style="height:10px"></div></td><td id="b" colspan="2"></td></tr>
            <tr style="height:60px"><td id="c"></td><td id="d"></td></tr></tbody>
            <tbody><tr><td id="e" style="height:20px"></td></tr></tbody></table>"#,
            |b| {
                assert_eq!(b("a").width, 80.);
                assert_eq!(b("a").height, 106.);
                assert_eq!(b("g").height, 106.);
                assert_eq!(b("inner").bottom(), b("a").bottom());
                assert_eq!(b("c").x, b("b").x);
                assert_eq!(b("c").x, b("a").right() + 3.);
                assert_eq!(b("d").right(), b("b").right());
                assert_eq!(b("e").x, b("a").x);
                assert_eq!(b("e").y, b("a").bottom() + 6.);
            },
        );
    }
}
