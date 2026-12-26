//! Table formatting. Reserve slots before measuring columns, so both
//! rowspan and colspan have the same meaning in sizing and placement.

use super::*;
use ferrum_css::style::CellAlign;
use std::ops::Range;

const MAX_COLS: usize = 1024;

#[derive(Debug)]
struct Cell {
    content: CellContent,
    cols: Range<usize>,
    rows: Range<usize>,
}

#[derive(Debug)]
enum CellContent {
    Element(NodeId),
    Inline { owner: NodeId, nodes: Box<[NodeId]> },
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
        .is_some_and(|st| used_display(ctx.doc, id, st) != Display::None && !is_out_of_flow(st))
}

// Table fixup acts on the box tree. A display:contents wrapper contributes
// its children, including non-whitespace text between actual cells and rows.
fn table_children(ctx: &LayoutSession, id: NodeId) -> Vec<NodeId> {
    let mut children = Vec::new();
    collect_flow_children(ctx.doc, ctx.styles, id, 0, &mut children);
    children.retain(|&child| match &ctx.doc.nodes[child.0].kind {
        NodeKind::Element(_) => visible(ctx, child),
        NodeKind::Text(t) => !t.chars().all(is_css_collapsible_ws),
        _ => false,
    });
    children
}

fn cell_contents<'a>(
    ctx: &'a LayoutSession,
    parent: NodeId,
    children: &'a [NodeId],
) -> impl Iterator<Item = CellContent> + 'a {
    let mut cursor = 0;
    std::iter::from_fn(move || {
        let first = *children.get(cursor)?;
        let start = cursor;
        cursor += 1;
        if !is_inline_level_child(ctx.doc, ctx.styles, first) {
            return Some(CellContent::Element(first));
        }
        let source = text_style_owner(ctx.doc, ctx.styles, first, parent);
        while let Some(&next) = children.get(cursor)
            && is_inline_level_child(ctx.doc, ctx.styles, next)
        {
            cursor += 1;
        }
        Some(CellContent::Inline {
            owner: source,
            nodes: children[start..cursor].into(),
        })
    })
}

fn inline_widths(ctx: &mut LayoutSession, owner: NodeId, nodes: &[NodeId]) -> (f32, f32) {
    let style = ctx.styles.get(&owner).cloned().unwrap_or_default();
    let mut minimum = 0f32;
    let mut widest = 0f32;
    let (mut line, mut leading, mut pending) = (0., 0., 0.);
    for &id in nodes {
        match &ctx.ctx.doc.nodes[id.0].kind {
            NodeKind::Text(text) => {
                let st_id = text_style_owner(ctx.ctx.doc, ctx.ctx.styles, id, owner);
                let run_style = ctx.ctx.styles.get(&st_id).unwrap_or(&style);
                generated::intrinsic_text(
                    ctx.ctx.fonts,
                    run_style,
                    text,
                    false,
                    &mut line,
                    &mut leading,
                    &mut pending,
                );
                minimum = minimum.max(min_content_text_width(
                    ctx.ctx.fonts,
                    &apply_text_transform(text, run_style.text_transform),
                    run_style,
                ));
            }
            NodeKind::Element(el) if el.tag_name == "br" => {
                widest = widest.max(line);
                (line, leading, pending) = (0., 0., 0.);
            }
            NodeKind::Element(_) => {
                let w = measure_intrinsic_width(ctx, id);
                minimum = minimum.max(min_content_width(ctx, id));
                let (before, after) = ctx.inline_spaces.get(&id).copied().unwrap_or_default();
                if line > 0. {
                    line += pending.max(before);
                }
                line += w;
                pending = after;
            }
            _ => {}
        }
    }
    widest = widest.max(line);
    if matches!(style.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre) {
        minimum = widest;
    }
    (minimum, widest)
}

/// Blink's `TableTypes::kTableMaxInlineSize`: when percentage columns consume
/// the whole table width, non-percentage content still forces the table to
/// grow up to the containing block instead of collapsing.
const K_TABLE_MAX_INLINE_SIZE: f32 = 1_000_000.0;

/// One auto-layout column constraint. `percent` is a fraction in `0..=1`;
/// `is_percent` stays set even when cumulative clamping turns the percentage
/// into zero, matching Blink's optional `Column::percent`.
#[derive(Clone, Copy)]
struct DistColumn {
    min: f32,
    max: f32,
    percent: f32,
    is_percent: bool,
    constrained: bool,
}

fn resolve_column_percent(column: &DistColumn, target_inline_size: f32) -> f32 {
    column.min.max(column.percent * target_inline_size)
}

/// Auto-layout width distribution ported from Blink's TablesNG
/// (`DistributeInlineSizeToComputedInlineSizeAuto` in `table_layout_utils.cc`).
/// `target_inline_size` is the assignable table width: the used table width
/// minus border-spacing, i.e. the sum of all column widths.
fn distribute_auto(
    target_inline_size: f32,
    columns: &[DistColumn],
    treat_target_size_as_constrained: bool,
) -> Vec<f32> {
    const K_MIN_GUESS: usize = 0;
    const K_PERCENTAGE_GUESS: usize = 1;
    const K_SPECIFIED_GUESS: usize = 2;
    const K_MAX_GUESS: usize = 3;
    const K_ABOVE_MAX: usize = 4;
    let mut percent_columns_count = 0usize;
    let mut fixed_columns_count = 0usize;
    let mut auto_columns_count = 0usize;
    let mut guess_sizes = [0f32; K_ABOVE_MAX];
    let mut guess_increases = [0f32; K_ABOVE_MAX];
    let mut total_percent = 0.0f32;
    let mut total_auto_max = 0.0f32;
    let mut total_fixed_max = 0.0f32;
    for column in columns {
        if column.is_percent {
            percent_columns_count += 1;
            total_percent += column.percent;
            let percent_size = resolve_column_percent(column, target_inline_size);
            guess_sizes[K_MIN_GUESS] += column.min;
            guess_sizes[K_PERCENTAGE_GUESS] += percent_size;
            guess_sizes[K_SPECIFIED_GUESS] += percent_size;
            guess_sizes[K_MAX_GUESS] += percent_size;
            guess_increases[K_PERCENTAGE_GUESS] += percent_size - column.min;
        } else if column.constrained {
            fixed_columns_count += 1;
            total_fixed_max += column.max;
            guess_sizes[K_MIN_GUESS] += column.min;
            guess_sizes[K_PERCENTAGE_GUESS] += column.min;
            guess_sizes[K_SPECIFIED_GUESS] += column.max;
            guess_sizes[K_MAX_GUESS] += column.max;
            guess_increases[K_SPECIFIED_GUESS] += column.max - column.min;
        } else {
            auto_columns_count += 1;
            total_auto_max += column.max;
            guess_sizes[K_MIN_GUESS] += column.min;
            guess_sizes[K_PERCENTAGE_GUESS] += column.min;
            guess_sizes[K_SPECIFIED_GUESS] += column.min;
            guess_sizes[K_MAX_GUESS] += column.max;
            guess_increases[K_MAX_GUESS] += column.max - column.min;
        }
    }
    let target_inline_size = target_inline_size.max(guess_sizes[K_MIN_GUESS]);
    let mut starting_guess = K_ABOVE_MAX;
    for i in K_MIN_GUESS..K_ABOVE_MAX {
        if guess_sizes[i] >= target_inline_size {
            starting_guess = i;
            break;
        }
    }
    let mut computed = vec![0f32; columns.len()];
    match starting_guess {
        K_MIN_GUESS => {
            for (i, column) in columns.iter().enumerate() {
                computed[i] = column.min;
            }
        }
        K_PERCENTAGE_GUESS => {
            let increase_total = guess_increases[K_PERCENTAGE_GUESS];
            let distributable = target_inline_size - guess_sizes[K_MIN_GUESS];
            let mut remaining = distributable;
            let mut last_computed = None;
            for (i, column) in columns.iter().enumerate() {
                if column.is_percent {
                    last_computed = Some(i);
                    let percent_size = resolve_column_percent(column, target_inline_size);
                    let increase = percent_size - column.min;
                    let delta = if increase_total > 0.0 {
                        distributable * increase / increase_total
                    } else {
                        distributable / percent_columns_count as f32
                    };
                    remaining -= delta;
                    computed[i] = column.min + delta;
                } else {
                    computed[i] = column.min;
                }
            }
            if remaining != 0.0
                && let Some(i) = last_computed
            {
                computed[i] += remaining;
            }
        }
        K_SPECIFIED_GUESS => {
            let increase_total = guess_increases[K_SPECIFIED_GUESS];
            let distributable = target_inline_size - guess_sizes[K_PERCENTAGE_GUESS];
            let mut remaining = distributable;
            let mut last_computed = None;
            for (i, column) in columns.iter().enumerate() {
                if column.is_percent {
                    computed[i] = resolve_column_percent(column, target_inline_size);
                } else if column.constrained {
                    last_computed = Some(i);
                    let increase = column.max - column.min;
                    let delta = if increase_total > 0.0 {
                        distributable * increase / increase_total
                    } else {
                        distributable / fixed_columns_count as f32
                    };
                    remaining -= delta;
                    computed[i] = column.min + delta;
                } else {
                    computed[i] = column.min;
                }
            }
            if remaining != 0.0
                && let Some(i) = last_computed
            {
                computed[i] += remaining;
            }
        }
        K_MAX_GUESS => {
            let increase_total = guess_increases[K_MAX_GUESS];
            let distributable = target_inline_size - guess_sizes[K_SPECIFIED_GUESS];
            let is_exact_match = (target_inline_size - guess_sizes[K_MAX_GUESS]).abs() <= 1e-3;
            let mut remaining = if is_exact_match { 0.0 } else { distributable };
            let mut last_computed = None;
            for (i, column) in columns.iter().enumerate() {
                if column.is_percent {
                    computed[i] = resolve_column_percent(column, target_inline_size);
                } else if column.constrained || is_exact_match {
                    computed[i] = column.max;
                } else {
                    last_computed = Some(i);
                    let increase = column.max - column.min;
                    let delta = if increase_total > 0.0 {
                        distributable * increase / increase_total
                    } else {
                        distributable / auto_columns_count as f32
                    };
                    remaining -= delta;
                    computed[i] = column.min + delta;
                }
            }
            if remaining != 0.0
                && let Some(i) = last_computed
            {
                computed[i] += remaining;
            }
        }
        _ => {
            let distributable = target_inline_size - guess_sizes[K_MAX_GUESS];
            if auto_columns_count > 0 {
                let mut remaining = distributable;
                let mut last_computed = None;
                for (i, column) in columns.iter().enumerate() {
                    if column.is_percent {
                        computed[i] = resolve_column_percent(column, target_inline_size);
                    } else if column.constrained {
                        computed[i] = column.max;
                    } else {
                        last_computed = Some(i);
                        let delta = if total_auto_max > 0.0 {
                            distributable * column.max / total_auto_max
                        } else {
                            distributable / auto_columns_count as f32
                        };
                        remaining -= delta;
                        computed[i] = column.max + delta;
                    }
                }
                if remaining != 0.0
                    && let Some(i) = last_computed
                {
                    computed[i] += remaining;
                }
            } else if fixed_columns_count > 0 && treat_target_size_as_constrained {
                let mut remaining = distributable;
                let mut last_computed = None;
                for (i, column) in columns.iter().enumerate() {
                    if column.is_percent {
                        computed[i] = resolve_column_percent(column, target_inline_size);
                    } else if column.constrained {
                        last_computed = Some(i);
                        let delta = if total_fixed_max > 0.0 {
                            distributable * column.max / total_fixed_max
                        } else {
                            distributable / fixed_columns_count as f32
                        };
                        remaining -= delta;
                        computed[i] = column.max + delta;
                    }
                }
                if remaining != 0.0
                    && let Some(i) = last_computed
                {
                    computed[i] += remaining;
                }
            } else if percent_columns_count > 0 {
                let mut remaining = distributable;
                let mut last_computed = None;
                for (i, column) in columns.iter().enumerate() {
                    if !column.is_percent {
                        continue;
                    }
                    last_computed = Some(i);
                    let percent_size = resolve_column_percent(column, target_inline_size);
                    let delta = if total_percent != 0.0 {
                        distributable * column.percent / total_percent
                    } else {
                        distributable / percent_columns_count as f32
                    };
                    remaining -= delta;
                    computed[i] = percent_size + delta;
                }
                if remaining != 0.0
                    && let Some(i) = last_computed
                {
                    computed[i] += remaining;
                }
            }
        }
    }
    computed
}

impl Model {
    fn collect(ctx: &LayoutSession, id: NodeId) -> Self {
        let kids = table_children(ctx, id);
        Self::collect_from_children(ctx, id, &kids)
    }

    fn collect_from_children(ctx: &LayoutSession, id: NodeId, kids: &[NodeId]) -> Self {
        let mut model = Self::default();
        let mut direct = Vec::new();
        let mut anonymous = Vec::new();
        let flush_anon_row = |model: &mut Self, parent_id: NodeId, group: Option<NodeId>, anon: &mut Vec<NodeId>| {
            if !anon.is_empty() {
                let r = model.rows.len();
                let cells = cell_contents(ctx, parent_id, anon)
                    .take(MAX_COLS)
                    .enumerate()
                    .map(|(i, content)| Cell {
                        content,
                        cols: i..i + 1,
                        rows: r..r + 1,
                    })
                    .collect::<Vec<_>>();
                anon.clear();
                model.count = model.count.max(cells.len());
                model.rows.push(Row {
                    id: None,
                    group,
                    cells,
                });
            }
        };
        let add_row_group = |model: &mut Self, group_id: NodeId| {
            let group_kids = table_children(ctx, group_id);
            let mut rows_run = Vec::new();
            let mut anon_run = Vec::new();
            for gc in group_kids {
                let disp = ctx
                    .styles
                    .get(&gc)
                    .map_or(Display::Inline, |s| used_display(ctx.doc, gc, s));
                if disp == Display::TableRow {
                    flush_anon_row(model, group_id, Some(group_id), &mut anon_run);
                    rows_run.push(gc);
                } else {
                    if !rows_run.is_empty() {
                        model.group(ctx, Some(group_id), &std::mem::take(&mut rows_run));
                    }
                    anon_run.push(gc);
                }
            }
            if !rows_run.is_empty() {
                model.group(ctx, Some(group_id), &rows_run);
            }
            flush_anon_row(model, group_id, Some(group_id), &mut anon_run);
        };
        let flush = |model: &mut Self, direct: &mut Vec<NodeId>, anonymous: &mut Vec<NodeId>| {
            if !direct.is_empty() {
                model.group(ctx, None, &std::mem::take(direct));
            }
            flush_anon_row(model, id, None, anonymous);
        };
        let mut first_header: Option<NodeId> = None;
        let mut first_footer: Option<NodeId> = None;
        let mut body_items: Vec<NodeId> = Vec::new();
        for &child in kids {
            let disp = ctx
                .styles
                .get(&child)
                .map_or(Display::Inline, |s| used_display(ctx.doc, child, s));
            match disp {
                Display::TableHeaderGroup if first_header.is_none() => {
                    first_header = Some(child);
                }
                Display::TableFooterGroup if first_footer.is_none() => {
                    first_footer = Some(child);
                }
                _ => body_items.push(child),
            }
        }
        if let Some(hdr) = first_header {
            add_row_group(&mut model, hdr);
        }
        for child in body_items {
            let disp = ctx
                .styles
                .get(&child)
                .map_or(Display::Inline, |s| used_display(ctx.doc, child, s));
            match disp {
                Display::TableRow => {
                    if !anonymous.is_empty() {
                        flush(&mut model, &mut direct, &mut anonymous);
                    }
                    direct.push(child);
                }
                Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                    flush(&mut model, &mut direct, &mut anonymous);
                    add_row_group(&mut model, child);
                }
                Display::TableCaption => model.captions.push(child),
                Display::TableColumn => model.column(ctx, child),
                Display::TableColumnGroup => {
                    let mut cols = Vec::new();
                    collect_element_flow_children(ctx.doc, ctx.styles, child, 0, &mut cols);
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
        if let Some(ftr) = first_footer {
            add_row_group(&mut model, ftr);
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
            let children = table_children(ctx, id);
            for content in cell_contents(ctx, id, &children) {
                let (width, height) = match content {
                    CellContent::Element(cell) => (
                        span(ctx, cell, "colspan").clamp(1, 1000),
                        span(ctx, cell, "rowspan"),
                    ),
                    CellContent::Inline { .. } => (1, 1),
                };
                // Slots from earlier rows stay reserved until the end of the
                // span. rowspan=0 is bounded by this row group.
                while col < busy.len() && busy[col] > r {
                    col += 1;
                }
                if col >= MAX_COLS {
                    break;
                }
                let next = (col + width).min(MAX_COLS);
                let last = match height {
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
                    content,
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
        if style.table_fixed && !style.width.is_auto() {
            return self.widths_fixed(ctx, style, available, gap);
        }
        let auto_width = style.width.is_auto();
        let room = (available - gap * (n + 1) as f32).max(0.);
        let mut min = vec![0f32; n];
        let mut max = vec![0f32; n];
        let mut percent = vec![0f32; n];
        let mut has_percent = vec![false; n];
        let mut constrained = vec![false; n];
        for (i, col) in self.columns.iter().enumerate() {
            match col {
                LengthVal::Percent(p) => {
                    has_percent[i] = true;
                    percent[i] = percent[i].max((*p / 100.0).clamp(0.0, 1.0));
                }
                _ => {
                    if let Some(w) = col.resolve(room) {
                        max[i] = max[i].max(w.max(0.));
                        constrained[i] = true;
                    }
                }
            }
        }
        let mut spans = Vec::new();
        for row in &self.rows {
            for cell in &row.cells {
                let width_spec = match &cell.content {
                    CellContent::Element(id) => Some(ctx.styles[id].width.clone()),
                    CellContent::Inline { .. } => None,
                };
                let cell_percent = match &width_spec {
                    Some(LengthVal::Percent(p)) => Some((*p / 100.0).clamp(0.0, 1.0)),
                    _ => None,
                };
                let specified = if cell_percent.is_some() {
                    None
                } else {
                    width_spec.as_ref().and_then(|w| w.resolve(room))
                };
                let (small, normal) = match &cell.content {
                    CellContent::Element(id) => (
                        min_content_width(ctx, *id),
                        measure_intrinsic_width(ctx, *id),
                    ),
                    CellContent::Inline { owner, nodes } => inline_widths(ctx, *owner, nodes),
                };
                let pref = specified.unwrap_or(normal).max(small);
                if cell.cols.len() == 1 {
                    let i = cell.cols.start;
                    if let Some(p) = cell_percent {
                        has_percent[i] = true;
                        percent[i] = percent[i].max(p);
                    } else if specified.is_some() {
                        constrained[i] = true;
                    }
                    max[i] = max[i].max(pref);
                    min[i] = min[i].max(small);
                } else {
                    spans.push((cell.cols.clone(), small, pref, specified.is_some()));
                }
            }
        }
        // A spanning cell constrains the sum of its columns. Distribute its
        // min/max constraints with the same algorithm used for the table width
        // so percentage columns already covering part of the span keep their
        // share instead of being enlarged uniformly.
        spans.sort_unstable_by_key(|(cols, _, _, _)| cols.len());
        for (cols, small, pref, span_constrained) in spans {
            let gaps = gap * (cols.len() - 1) as f32;
            let span_cols: Vec<DistColumn> = cols
                .clone()
                .map(|i| DistColumn {
                    min: min[i],
                    max: max[i],
                    percent: percent[i],
                    is_percent: has_percent[i],
                    constrained: constrained[i],
                })
                .collect();
            let computed_min = distribute_auto((small - gaps).max(0.0), &span_cols, true);
            for (idx, i) in cols.clone().enumerate() {
                min[i] = min[i].max(computed_min[idx]);
            }
            let span_cols_max: Vec<DistColumn> = cols
                .clone()
                .map(|i| DistColumn {
                    min: min[i],
                    max: max[i],
                    percent: percent[i],
                    is_percent: has_percent[i],
                    constrained: constrained[i],
                })
                .collect();
            let computed_max =
                distribute_auto((pref - gaps).max(0.0), &span_cols_max, span_constrained);
            for (idx, i) in cols.enumerate() {
                max[i] = max[i].max(min[i]).max(computed_max[idx]);
            }
        }
        for i in 0..n {
            max[i] = max[i].max(min[i]);
        }
        // Blink/WebKit clamp the cumulative percentage width to 100% in source
        // order for auto tables; columns past the limit keep their percentage
        // identity with zero percent.
        let mut total_percent = 0.0f32;
        for i in 0..n {
            if has_percent[i] {
                if percent[i] + total_percent > 1.0 {
                    percent[i] = (1.0 - total_percent).max(0.0);
                }
                total_percent += percent[i];
            }
        }
        let sum_max: f32 = max.iter().sum();
        let sum_min: f32 = min.iter().sum();
        let mut target = if auto_width {
            // CSS Tables 3 / TablesNG table width: shrink-to-fit clamped to the
            // containing block, with percentage columns deriving the max-content
            // estimate from their content and percent share.
            let mut grid_max = sum_max;
            if total_percent > 0.0
                && total_percent.is_finite()
                && style.width_intrinsic != IntrinsicSize::MaxContent
            {
                let mut percent_max_estimate = 0.0f32;
                let mut non_percent_max = 0.0f32;
                for i in 0..n {
                    if has_percent[i] && percent[i] > 0.0 {
                        if max[i] > 0.0 {
                            percent_max_estimate =
                                percent_max_estimate.max(max[i] / percent[i]);
                        }
                    } else {
                        non_percent_max += max[i];
                    }
                }
                if non_percent_max > 0.0 {
                    let from_percent = if total_percent >= 1.0 - 1e-6 {
                        K_TABLE_MAX_INLINE_SIZE
                    } else {
                        non_percent_max / (1.0 - total_percent)
                    };
                    grid_max = grid_max.max(from_percent);
                }
                grid_max = grid_max.max(percent_max_estimate);
            }
            grid_max.min(room).max(sum_min)
        } else {
            room
        };
        for &cap in &self.captions {
            target = target.max((min_content_width(ctx, cap) - gap * (n + 1) as f32).min(room));
        }
        target = target.max(sum_min);
        let columns: Vec<DistColumn> = (0..n)
            .map(|i| DistColumn {
                min: min[i],
                max: max[i],
                percent: percent[i],
                is_percent: has_percent[i],
                constrained: constrained[i],
            })
            .collect();
        distribute_auto(target, &columns, true)
    }

    /// `table-layout: fixed` with a definite table width keeps the fixed-column
    /// model: widths come from the first row and column declarations, while
    /// auto columns share the remaining space.
    fn widths_fixed(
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
        let auto_width = style.width.is_auto();
        let fixed = style.table_fixed && !auto_width;
        let room = (available - gap * (n + 1) as f32).max(0.);
        let mut preferred = vec![0f32; n];
        let mut minimum = vec![0f32; n];
        let mut explicit = vec![false; n];
        let mut percent = vec![0f32; n];
        for (i, col) in self.columns.iter().enumerate() {
            if auto_width && !fixed {
                if let LengthVal::Percent(p) = col {
                    percent[i] = percent[i].max((*p / 100.0).clamp(0.0, 1.0));
                    continue;
                }
            }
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
                let width_spec = match &cell.content {
                    CellContent::Element(id) => Some(ctx.styles[id].width.clone()),
                    CellContent::Inline { .. } => None,
                };
                let cell_percent = if auto_width && !fixed {
                    match &width_spec {
                        Some(LengthVal::Percent(p)) => Some((*p / 100.0).clamp(0.0, 1.0)),
                        _ => None,
                    }
                } else {
                    None
                };
                let specified = if cell_percent.is_some() {
                    None
                } else {
                    width_spec.as_ref().and_then(|w| w.resolve(room))
                };
                let (small, normal) = match &cell.content {
                    CellContent::Element(id) => (
                        if fixed {
                            0.
                        } else {
                            min_content_width(ctx, *id)
                        },
                        if fixed {
                            0.
                        } else {
                            measure_intrinsic_width(ctx, *id)
                        },
                    ),
                    CellContent::Inline { owner, nodes } => {
                        if fixed {
                            (0., 0.)
                        } else {
                            inline_widths(ctx, *owner, nodes)
                        }
                    }
                };
                let pref = specified.unwrap_or(normal).max(small);
                if cell.cols.len() == 1 {
                    let i = cell.cols.start;
                    if let Some(p) = cell_percent {
                        percent[i] = percent[i].max(p);
                        explicit[i] = true;
                    }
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
            // A span's minimum is a lower bound on the whole interval.
            // First use the space between each track's minimum and preferred
            // widths. Assigning this part to auto tracks alone can squeeze a
            // 90% column even when the table already has room for the span.
            let needed = small - gaps - minimum[cols.clone()].iter().sum::<f32>();
            if needed > 0. {
                let flexible = cols
                    .clone()
                    .map(|i| (preferred[i] - minimum[i]).max(0.))
                    .sum::<f32>();
                if flexible > 0. {
                    let ratio = (needed / flexible).min(1.);
                    for i in cols.clone() {
                        minimum[i] += (preferred[i] - minimum[i]).max(0.) * ratio;
                    }
                }
            }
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
        let mut sum = preferred.iter().sum::<f32>();
        let mut min = minimum.iter().sum::<f32>();
        let total_percent: f32 = percent.iter().sum();
        let has_percent = auto_width && total_percent > 0.0 && total_percent.is_finite();
        let mut target = if auto_width {
            if has_percent {
                // Percentage columns are fractions of the table's own used
                // width. Solve the shrink-to-fit width from the non-percentage
                // content, then clamp it to the containing block.
                let non_pct_pref = (0..n)
                    .filter(|&i| percent[i] <= 0.0)
                    .map(|i| preferred[i])
                    .sum::<f32>();
                let solved = if total_percent < 1.0 {
                    non_pct_pref / (1.0 - total_percent)
                } else {
                    room
                };
                solved.min(room).max(min)
            } else {
                sum.min(room)
            }
        } else {
            room
        };
        for &cap in &self.captions {
            target = target.max((min_content_width(ctx, cap) - gap * (n + 1) as f32).min(room));
        }
        target = target.max(min);
        if has_percent {
            if total_percent < 1.0 {
                for i in 0..n {
                    if percent[i] > 0.0 {
                        let w = (percent[i] * target).max(minimum[i]);
                        preferred[i] = w;
                        minimum[i] = w;
                        explicit[i] = true;
                    }
                }
            } else {
                // Blink keeps non-percentage minimums and gives the remaining
                // room to the percentage columns in source order.
                let non_pct_min = (0..n)
                    .filter(|&i| percent[i] <= 0.0)
                    .map(|i| minimum[i])
                    .sum::<f32>();
                let available_pct = (target - non_pct_min).max(0.0);
                let mut remaining = available_pct;
                for i in 0..n {
                    if percent[i] > 0.0 {
                        let want = (percent[i] * available_pct).max(minimum[i]);
                        let w = want.min(remaining).max(minimum[i]);
                        preferred[i] = w;
                        minimum[i] = w;
                        explicit[i] = true;
                        remaining = (remaining - w).max(0.0);
                    }
                }
            }
            sum = preferred.iter().sum::<f32>();
            min = minimum.iter().sum::<f32>();
            target = target.max(min);
        }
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

/// Mirrors Blink's `TableNode::AllowColumnPercentages(is_layout_pass=false)`:
/// column percentages do not contribute to intrinsic max-content sizes when the
/// table is `width: max-content`, or when it is measured inside a table cell,
/// flex container or grid container.
fn allow_column_percentages(ctx: &LayoutSession, id: NodeId, style: &ComputedStyle) -> bool {
    if style.width_intrinsic == IntrinsicSize::MaxContent {
        return false;
    }
    let mut current = ctx.doc.nodes.get(id.0).and_then(|node| node.parent);
    while let Some(ancestor) = current {
        if let Some(ancestor_style) = ctx.styles.get(&ancestor) {
            let display = used_display(ctx.doc, ancestor, ancestor_style);
            if matches!(
                display,
                Display::TableCell
                    | Display::Flex
                    | Display::InlineFlex
                    | Display::Grid
                    | Display::InlineGrid
            ) {
                return false;
            }
        }
        current = ctx.doc.nodes.get(ancestor.0).and_then(|node| node.parent);
    }
    true
}

/// Computes the intrinsic content-box width (min-content or max-content) of a table
/// or `inline-table` by summing column track intrinsic widths plus `border-spacing`.
pub(super) fn intrinsic_width(
    ctx: &mut LayoutSession,
    id: NodeId,
    style: &ComputedStyle,
    min_only: bool,
) -> f32 {
    let model = Model::collect(ctx, id);
    let xgap = if style.border_collapse {
        0.
    } else {
        style.border_spacing.max(0.)
    };
    let n = model.count;
    let mut table_w = 0f32;
    if n > 0 {
        let mut preferred = vec![0f32; n];
        let mut minimum = vec![0f32; n];
        let mut explicit = vec![false; n];
        let mut percent = vec![0f32; n];
        let mut has_percent = vec![false; n];
        for (i, col) in model.columns.iter().enumerate() {
            match col {
                LengthVal::Px(w) => {
                    let w = w.max(0.);
                    preferred[i] = w;
                    minimum[i] = w;
                    explicit[i] = true;
                }
                LengthVal::Percent(p) => {
                    has_percent[i] = true;
                    percent[i] = percent[i].max((*p / 100.0).clamp(0.0, 1.0));
                }
                _ => {}
            }
        }
        let mut spans = Vec::new();
        for row in &model.rows {
            for cell in &row.cells {
                let (has_explicit, cell_percent, small, normal) = match &cell.content {
                    CellContent::Element(cid) => {
                        let has_px = ctx
                            .styles
                            .get(cid)
                            .is_some_and(|s| matches!(s.width, LengthVal::Px(_)));
                        let cell_percent = ctx.styles.get(cid).and_then(|s| match &s.width {
                            LengthVal::Percent(p) => Some((*p / 100.0).clamp(0.0, 1.0)),
                            _ => None,
                        });
                        let small = min_content_width(ctx, *cid);
                        let normal = if min_only {
                            small
                        } else {
                            measure_intrinsic_width(ctx, *cid)
                        };
                        (has_px, cell_percent, small, normal)
                    }
                    CellContent::Inline { owner, nodes } => {
                        let (small, normal) = inline_widths(ctx, *owner, nodes);
                        (false, None, small, normal)
                    }
                };
                let pref = normal.max(small);
                if cell.cols.len() == 1 {
                    let i = cell.cols.start;
                    if let Some(p) = cell_percent {
                        has_percent[i] = true;
                        percent[i] = percent[i].max(p);
                    }
                    preferred[i] = preferred[i].max(pref);
                    minimum[i] = minimum[i].max(small);
                    explicit[i] |= has_explicit;
                } else {
                    spans.push((cell.cols.clone(), small, pref));
                }
            }
        }
        spans.sort_unstable_by_key(|(cols, _, _)| cols.len());
        for (cols, small, pref) in spans {
            let gaps = xgap * (cols.len() - 1) as f32;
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
        let tracks_sum: f32 = if min_only {
            minimum.iter().sum()
        } else {
            let mut total_percent = 0.0f32;
            for i in 0..n {
                if has_percent[i] {
                    if percent[i] + total_percent > 1.0 {
                        percent[i] = (1.0 - total_percent).max(0.0);
                    }
                    total_percent += percent[i];
                }
            }
            let mut sum = preferred.iter().sum::<f32>();
            if total_percent > 0.0
                && total_percent.is_finite()
                && allow_column_percentages(ctx, id, style)
            {
                let mut percent_max_estimate = 0.0f32;
                let mut non_percent_max = 0.0f32;
                for i in 0..n {
                    if has_percent[i] && percent[i] > 0.0 {
                        if preferred[i] > 0.0 {
                            percent_max_estimate =
                                percent_max_estimate.max(preferred[i] / percent[i]);
                        }
                    } else {
                        non_percent_max += preferred[i];
                    }
                }
                if non_percent_max > 0.0 {
                    let from_percent = if total_percent >= 1.0 - 1e-6 {
                        K_TABLE_MAX_INLINE_SIZE
                    } else {
                        non_percent_max / (1.0 - total_percent)
                    };
                    sum = sum.max(from_percent);
                }
                sum = sum.max(percent_max_estimate);
            }
            sum
        };
        table_w = tracks_sum + xgap * (n + 1) as f32;
    }
    for &cap in &model.captions {
        let cw = if min_only {
            min_content_width(ctx, cap)
        } else {
            measure_intrinsic_width(ctx, cap)
        };
        table_w = table_w.max(cw);
    }
    table_w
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

fn row_style(mut style: ComputedStyle, collapsed: bool) -> ComputedStyle {
    // In the separated border model only the table and its cells paint
    // borders. Leave the computed row style intact for descendants that
    // explicitly inherit the declarations.
    if !collapsed
        && (style.border_top_width != 0.
            || style.border_right_width != 0.
            || style.border_bottom_width != 0.
            || style.border_left_width != 0.)
    {
        let s = &mut *style;
        s.border_top_width = 0.;
        s.border_right_width = 0.;
        s.border_bottom_width = 0.;
        s.border_left_width = 0.;
    }
    style
}

/// Returns true if `id` is an in-flow table-internal element (after used-display
/// coercion for replaced elements and `<fieldset>`).
pub(super) fn is_table_internal_child(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    id: NodeId,
) -> bool {
    if !matches!(doc.nodes[id.0].kind, NodeKind::Element(_)) {
        return false;
    }
    let Some(s) = styles.get(&id) else {
        return false;
    };
    if s.display == Display::None || is_out_of_flow(s) || s.float != FloatMode::None {
        return false;
    }
    used_display(doc, id, s).is_table_internal()
}

/// Wraps a contiguous run of table-internal children into an anonymous `Display::Table` box
/// per CSS 2.1 §17.2.1 (works across `display: contents` boundaries and mixed siblings).
pub(super) fn layout_anonymous_table_run(
    ctx: &mut LayoutSession,
    parent: &LayoutNode,
    run: &[NodeId],
    origin_x: f32,
    origin_y: f32,
    avail_w: f32,
    pos_cb: Rect,
) -> LayoutNode {
    let mut style = ComputedStyle::inherit_from(&parent.style);
    style.display = Display::Table;
    style.border_collapse = parent.style.border_collapse;
    style.border_spacing = parent.style.border_spacing;
    style.border_spacing_y = parent.style.border_spacing_y;
    let mut table = LayoutNode::new(parent.dom_node, style);
    table.dims.content = Rect {
        x: origin_x,
        y: origin_y,
        width: avail_w,
        height: 0.,
    };
    let parent_id = parent.dom_node.unwrap_or(NodeId(0));
    let model = Model::collect_from_children(ctx, parent_id, run);
    let centered = parent.style.text_align == ferrum_css::TextAlign::WebkitCenter;
    let height = layout_table_model(
        ctx,
        &mut table,
        model,
        Rect { height: 0., ..pos_cb },
        avail_w,
        centered,
    );
    table.dims.content.height = height;
    // Rows/sections carry their own flags; the anonymous wrapper must not
    // hide them from incremental reuse checks.
    table.has_oof = table
        .children
        .iter()
        .any(|c| c.has_oof || is_out_of_flow(&c.style));
    table.has_list_item = table.children.iter().any(|c| c.has_list_item);
    table.dom_node = None;
    table
}

pub(super) fn layout_table_children(
    ctx: &mut LayoutSession,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    slot_width: f32,
    centered: bool,
) -> f32 {
    let Some(id) = ln.dom_node else { return 0. };
    let model = Model::collect(ctx, id);
    layout_table_model(ctx, ln, model, pos_cb, slot_width, centered)
}

fn layout_table_model(
    ctx: &mut LayoutSession,
    ln: &mut LayoutNode,
    model: Model,
    pos_cb: Rect,
    slot_width: f32,
    centered: bool,
) -> f32 {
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
    let widths = model.widths(ctx, &ln.style, ln.dims.content.width, xgap);
    let mut xs = vec![xgap];
    for w in &widths {
        xs.push(xs.last().unwrap() + w + xgap);
    }
    if !widths.is_empty() {
        let width = *xs.last().unwrap();
        let content_slot = (slot_width
            - ln.dims.padding.horizontal()
            - ln.dims.border.horizontal()
            - ln.dims.margin.horizontal())
        .max(0.);
        let unused = (content_slot - width).max(0.);
        if ln.style.margin_left.is_auto() {
            let dx = if ln.style.margin_right.is_auto() {
                unused / 2.
            } else {
                unused
            };
            ln.dims.content.x += dx;
            ln.dims.margin.left += dx;
            ln.dims.margin.right += unused - dx;
        } else if centered {
            // Blink's legacy `-webkit-center` centers block-level tables
            // without touching their computed margins.
            ln.dims.content.x += unused / 2.;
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
    let n = model.rows.len();
    let mut rows = Vec::with_capacity(n);
    let mut heights = vec![0f32; n];
    let mut constraints = vec![Vec::new(); n];
    for (r, row) in model.rows.iter().enumerate() {
        let st = row
            .id
            .and_then(|id| ctx.styles.get(&id).cloned())
            .unwrap_or_else(|| {
                let mut anon = ComputedStyle::default();
                anon.display = Display::TableRow;
                anon
            });
        heights[r] = st.height.resolve(pos_cb.height).unwrap_or(0.).max(0.);
        let mut tr = LayoutNode::new(row.id, row_style(st, ln.style.border_collapse));
        for cell in &row.cells {
            let x = xs[cell.cols.start];
            let width = (xs[cell.cols.end] - x - xgap).max(0.);
            let mut st = match &cell.content {
                CellContent::Element(id) => ctx.styles[id].clone(),
                CellContent::Inline { owner, .. } => {
                    let base = ctx.styles.get(owner).cloned().unwrap_or_default();
                    let mut style = ComputedStyle::inherit_from(&base);
                    style.display = Display::TableCell;
                    style
                }
            };
            if st.display == Display::TableCell {
                st.margin_top = LengthVal::Px(0.);
                st.margin_left = LengthVal::Px(0.);
                st.margin_right = LengthVal::Px(0.);
                st.margin_bottom = LengthVal::Px(0.);
            }
            st.width = LengthVal::Px(width);
            st.box_sizing = BoxSizing::BorderBox;
            let node = match &cell.content {
                CellContent::Element(id) => {
                    let mut node = LayoutNode::new(Some(*id), st);
                    layout_block(ctx, &mut node, origin.x + x, y, width, pos);
                    node
                }
                CellContent::Inline { owner, nodes } => {
                    // Text runs use the real style source, but this temporary
                    // anonymous box must not give display:contents a rectangle.
                    let mut node = LayoutNode::new(Some(*owner), st);
                    node.dims.content = Rect {
                        x: origin.x + x,
                        y,
                        width,
                        height: 0.,
                    };
                    node.dims.content.height =
                        layout_inline_run_group(ctx, &mut node, nodes, origin.x + x, y, width, pos);
                    // The anonymous inline cell lays its content directly;
                    // propagate reuse guards or the row would mark the table
                    // reuse-safe while a descendant resolves against an
                    // external containing block.
                    node.has_oof = node
                        .children
                        .iter()
                        .any(|c| c.has_oof || is_out_of_flow(&c.style));
                    node.has_list_item = node.children.iter().any(|c| c.has_list_item);
                    node.dom_node = None;
                    node
                }
            };
            let needed = node.dims.border_box().height;
            if cell.rows.len() == 1 {
                heights[r] = heights[r].max(needed);
            } else {
                constraints[cell.rows.end - 1].push((r, needed));
            }
            tr.children.push(node);
        }
        // Incremental reuse: rows are fresh boxes, so the out-of-flow flags
        // of their cells must propagate or the table (and its ancestors)
        // would be treated as reuse-safe while a cell holds an absolutely
        // positioned descendant against an external containing block.
        tr.has_oof = tr.children.iter().any(|c| c.has_oof || is_out_of_flow(&c.style));
        tr.has_list_item = tr.children.iter().any(|c| c.has_list_item);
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
                let style = row_style(ctx.styles[&group].clone(), ln.style.border_collapse);
                let mut section = LayoutNode::new(Some(group), style);
                section.dims.content = tr.dims.content;
                ln.children.push(section);
            }
            let section = ln.children.last_mut().unwrap();
            section.dims.content.height = tr.dims.content.bottom() - section.dims.content.y;
            section.has_oof |= tr.has_oof;
            section.has_list_item |= tr.has_list_item;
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

    fn layout(html: &str) -> (Document, LayoutTree) {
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
        (doc, tree)
    }

    fn check(html: &str, f: impl Fn(&dyn Fn(&str) -> Rect)) {
        let (doc, tree) = layout(html);
        f(&|id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()]);
    }

    fn find(node: &LayoutNode, id: NodeId) -> Option<&LayoutNode> {
        if node.dom_node == Some(id) {
            return Some(node);
        }
        node.children.iter().find_map(|n| find(n, id))
    }

    #[test]
    fn a_span_uses_existing_column_space_before_enlarging_auto_tracks() {
        check(
            r#"<table style="width:300px;border-spacing:0">
                <tr><td id="pct" style="width:75%;padding:0"></td><td id="auto" style="padding:0"></td></tr>
                <tr><td colspan="2" id="both" style="padding:0"><div style="width:280px"></div></td></tr>
            </table>"#,
            |b| {
                assert!((b("pct").width - 225.).abs() < 0.1);
                assert!((b("auto").width - 75.).abs() < 0.1);
                assert_eq!(b("both").right(), b("auto").right());
            },
        );
    }

    #[test]
    fn separated_rows_do_not_paint_the_borders_inherited_by_their_cells() {
        let (doc, tree) = layout(
            r#"<table style="border-collapse:separate">
            <tbody id="group" style="border:10px solid">
            <tr id="row" style="border:4px solid;padding:2px;margin:7px">
            <td id="cell" style="border:inherit;padding:inherit;margin:inherit"></td></tr>
            </tbody></table>
            <table style="border-collapse:collapse">
            <tr id="collapsed" style="border:6px solid"><td>row</td></tr></table>"#,
        );
        let node = |name| find(&tree.root, doc.get_element_by_id(name).unwrap()).unwrap();
        assert_eq!(node("group").style.border_top_width, 0.);
        assert_eq!(node("row").style.border_left_width, 0.);
        assert_eq!(node("cell").style.border_top_width, 4.);
        assert_eq!(node("cell").dims.padding.left, 2.);
        assert_eq!(node("cell").dims.margin.left, 0.);
        assert_eq!(node("collapsed").style.border_top_width, 6.);
    }

    #[test]
    fn contents_text_and_cells_form_anonymous_rows_with_their_inherited_style() {
        let (doc, tree) = layout(
            r#"<div style="display:table;border-spacing:0;color:red;line-height:24px">
               <div id="wrapper" style="display:contents;color:green">
                 A <div style="display:table-cell">B</div> C
                 <div style="display:table-row">D</div> E
               </div>
               </div>"#,
        );
        assert!(find(&tree.root, doc.get_element_by_id("wrapper").unwrap()).is_none());
        fn text<'a>(node: &'a LayoutNode, name: &str) -> Option<&'a TextRun> {
            node.text_runs
                .iter()
                .find(|run| run.text == name)
                .or_else(|| node.children.iter().find_map(|child| text(child, name)))
        }
        let [a, b, c, d, e] = ["A", "B", "C", "D", "E"].map(|name| {
            let run = text(&tree.root, name).unwrap();
            assert_eq!(run.style.color, CssColor::rgb(0, 128, 0));
            run.rect
        });
        assert!(a.x < b.x && b.x < c.x);
        assert_eq!(a.y, b.y);
        assert_eq!(b.y, c.y);
        assert!(a.y < d.y && d.y < e.y);
        assert_eq!(a.x, d.x);
        assert_eq!(d.x, e.x);
    }

    #[test]
    fn table_in_a_grid_preserves_rows_after_outer_display_is_blockified() {
        check(
            r#"<div style="display:grid;width:600px;grid-template-columns:200px 1fr">
            <div>Chart</div><table style="display:inline;border-collapse:collapse;padding-left:10px">
            <tr><td id="label">Label</td><td id="number">80</td><td id="unit">ms</td></tr>
            <tr><td id="second">Next</td><td id="value">100</td><td>ms</td></tr></table></div>"#,
            |bounds| {
                let label = bounds("label");
                let number = bounds("number");
                assert_eq!(label.y, number.y);
                assert!(number.x >= label.right() - 0.1);
                assert!(bounds("unit").x >= number.right() - 0.1);
                assert!(bounds("second").y >= label.bottom() - 0.1);
                assert_eq!(bounds("value").x, number.x);
            },
        );
    }

    #[test]
    fn ch_dimensions_are_resolved_before_intrinsic_and_flex_measurements() {
        check(
            r#"<body style="margin:0;font:32px monospace">
               <div id=fit style="display:inline-block"><div id=child style="width:10ch;height:10px"></div></div>
               <div style="display:flex"><div id=flex style="width:10ch;height:10px"></div>
               <div id=basis style="flex-basis:10ch;height:10px"></div></div>"#,
            |b| {
                let expected = 10. * FontSystem::new().measure_text("0","monospace",32.,400,false,0.);
                for id in ["fit","child","flex","basis"] {
                    assert!((b(id).width-expected).abs()<0.01, "{id} {:?} expected {expected}", b(id));
                }
            },
        );
    }

    #[test]
    fn ch_max_width_uses_the_zero_advance_without_letter_spacing() {
        check(
            r#"<body style="margin:0"><div id=title style="font:32px monospace;letter-spacing:-2px;max-width:12ch">Title</div>"#,
            |b| {
                let mut fonts = FontSystem::new();
                let advance = fonts.measure_text("0", "monospace", 32., 400, false, 0.);
                assert!((b("title").width - 12. * advance).abs() < 0.01);
            },
        );
    }

    #[test]
    fn html_center_alignment_reaches_a_table_inside_a_form() {
        check(
            r#"<body style="margin:0">
            <center><form><table id=search style="border-spacing:0"><tr><td width="25%"></td>
            <td style="padding:0"><div id=query style="width:240px;height:25px"></div></td>
            <td width="25%">Help</td></tr></table></form>
            <div><table style="margin:0;width:120px" id=override><tr><td>x</td></tr></table></div>
            <div style="text-align:left"><table id=left><tr><td>left</td></tr></table></div></center>
            <div style="text-align:center"><table id=css><tr><td>css</td></tr></table></div>"#,
            |b| {
                let q = b("query");
                assert_eq!(q.x, 280.);
                assert_eq!(q.x + q.width * 0.5, 400.);
                // Percentage columns are fractions of the table's own used
                // width: 2 * 25% + 240px content = 480px (Chrome 159).
                assert_eq!(b("search").width, 480.);
                // Chrome 159 probe: `-webkit-center` centers a block table
                // regardless of explicit margins, while plain CSS
                // `text-align:center` and `text-align:left` do not.
                assert_eq!(b("override").x, 340.);
                for id in ["left", "css"] {
                    assert_eq!(b(id).x, 0., "{id}");
                }
            },
        );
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

    #[test]
    fn inline_table_intrinsic_width_sums_columns_and_exports_first_baseline() {
        check(
            r#"<!doctype html><body style="margin:0;font-size:16px">
            <div style="width:600px">
                <span id="before">A</span><div id="it" style="display:inline-table;border-spacing:4px">
                    <div style="display:table-row">
                        <div id="c1" style="display:table-cell;width:60px;height:20px">X</div>
                        <div id="c2" style="display:table-cell;width:90px;height:20px">Y</div>
                    </div>
                    <div style="display:table-row">
                        <div style="display:table-cell;height:40px">Z</div>
                        <div style="display:table-cell;height:40px">W</div>
                    </div>
                </div><span id="after">B</span>
            </div></body>"#,
            |b| {
                // Content width = 60 + 90 + 3 * 4px spacing = 162px (not max(60, 90) = 90px!).
                assert!(
                    (b("it").width - 162.).abs() < 1.5,
                    "expected multi-column inline-table width ~162px, got {}",
                    b("it").width
                );
                assert!((b("c2").x - b("c1").right() - 4.).abs() < 1.0);
                // Inline-table exports first-row baseline so `before` aligns near row 1, not row 2.
                assert!(
                    (b("before").y - b("c1").y).abs() < 12.0,
                    "expected first-row baseline alignment: before.y={} c1.y={}",
                    b("before").y,
                    b("c1").y
                );
            },
        );
    }

    #[test]
    fn colgroup_with_display_contents_and_root_anonymous_table_do_not_panic() {
        check(
            r#"<!doctype html><body style="margin:0">
            <table style="table-layout:fixed;width:200px;border-spacing:0">
                <colgroup><span style="display:contents"><col style="width:50px"></span><col></colgroup>
                <tr><td id="a" style="padding:0">1</td><td id="b" style="padding:0">2</td></tr>
            </table>
            <div style="display:contents">raw text<div id="cell" style="display:table-cell;width:40px">cell</div></div>
            </body>"#,
            |b| {
                assert!((b("a").width - 50.).abs() < 0.5);
                assert!((b("b").width - 150.).abs() < 0.5);
                assert!((b("cell").width - 40.).abs() < 0.5);
            },
        );
    }

    #[test]
    fn inline_table_with_top_caption_exports_first_row_baseline() {
        let (doc, tree) = layout(
            r#"<!doctype html><body style="margin:0;font-size:16px;line-height:20px">
            <div id="line1" style="width:600px">
                <span id="adj">A</span><div id="it" style="display:inline-table;border-spacing:0">
                    <div id="cap" style="display:table-caption;height:30px">Caption</div>
                    <div style="display:table-row">
                        <div id="cell" style="display:table-cell">Cell</div>
                    </div>
                </div>
            </div>
            <div id="line2" style="width:600px">
                <span id="adj2">B</span><div id="cap_only" style="display:inline-table;margin-bottom:10px">
                    <div style="display:table-caption;height:40px">OnlyCap</div>
                </div>
            </div>
            <div id="line3" style="width:600px">
                <span id="adj3">C</span><table style="display:inline-table;border-spacing:0">
                    <caption style="height:25px">TblCap</caption>
                    <tfoot><tr><td>Foot</td></tr></tfoot>
                    <tbody><tr><td id="body_cell">Body</td></tr></tbody>
                </table>
            </div>
            </body>"#,
        );
        fn find_text<'a>(node: &'a LayoutNode, text: &str) -> Option<&'a TextRun> {
            node.text_runs
                .iter()
                .find(|r| r.text == text)
                .or_else(|| node.children.iter().find_map(|c| find_text(c, text)))
        }
        let a_run = find_text(&tree.root, "A").expect("A run");
        let cap_run = find_text(&tree.root, "Caption").expect("Caption run");
        let cell_run = find_text(&tree.root, "Cell").expect("Cell run");
        assert!(
            (a_run.baseline_y - cell_run.baseline_y).abs() < 1.0,
            "inline-table must align adjacent text to first row cell baseline, not caption: A={} cell={} cap={}",
            a_run.baseline_y,
            cell_run.baseline_y,
            cap_run.baseline_y
        );
        assert!(
            (cell_run.baseline_y - cap_run.baseline_y) > 20.0,
            "expected caption above cell: cap={} cell={}",
            cap_run.baseline_y,
            cell_run.baseline_y
        );

        // Caption-only inline-table with no rows uses bottom margin edge, not caption baseline.
        let b_run = find_text(&tree.root, "B").expect("B run");
        let cap_only_box = tree.node_bounds[&doc.get_element_by_id("cap_only").unwrap()];
        let cap_only_margin_bottom = cap_only_box.bottom() + 10.0;
        assert!(
            (b_run.baseline_y - cap_only_margin_bottom).abs() < 1.5,
            "rowless inline-table must export bottom margin edge: B={} margin_bottom={}",
            b_run.baseline_y,
            cap_only_margin_bottom
        );

        // Table with caption + tfoot + tbody exports tbody's first row baseline.
        let c_run = find_text(&tree.root, "C").expect("C run");
        let body_run = find_text(&tree.root, "Body").expect("Body run");
        assert!(
            (c_run.baseline_y - body_run.baseline_y).abs() < 1.0,
            "inline-table with caption and tfoot must export tbody first-row baseline: C={} body={}",
            c_run.baseline_y,
            body_run.baseline_y
        );
    }

    #[test]
    fn percentage_columns_use_chrome_track_distribution() {
        // Reference widths measured in Headless Chrome 159 with
        // `body{margin:0;width:800px}`, `table{border-spacing:0}` and
        // `td{padding:0}`; cell content is a fixed-width div so font metrics
        // cannot influence the columns.
        check(
            r#"<!doctype html><body style="margin:0;font:16px monospace">
            <table id="t1" style="border-spacing:0"><tr><td id="a1" style="width:50%;padding:0"><div style="width:200px;height:10px"></div></td></tr></table>
            <table id="t2" style="border-spacing:0"><tr><td id="a2" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b2" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td><td id="c2" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="t3" style="border-spacing:0"><tr><td id="a3" style="width:60%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b3" style="width:60%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="t4" style="border-spacing:0"><tr><td id="a4" style="width:100%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b4" style="width:100%;padding:0"><div style="width:50px;height:10px"></div></td></tr></table>
            <table id="t5" style="border-spacing:0"><tr><td id="a5" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b5" style="padding:0"><div style="width:300px;height:10px"></div></td></tr></table>
            <table id="t6" style="border-spacing:0"><col style="width:50%"><tr><td id="a6" style="padding:0"><div style="width:200px;height:10px"></div></td></tr></table>
            <table id="t7" style="width:100%;border-spacing:0"><tr><td id="a7" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b7" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td><td id="c7" style="width:33%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="t8" style="width:500px;border-spacing:0"><tr><td id="a8" style="width:60%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b8" style="width:60%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="t9" style="width:400px;border-spacing:0"><tr><td id="a9" style="width:50%;padding:0"><div style="width:300px;height:10px"></div></td><td id="b9" style="padding:0"><div style="width:50px;height:10px"></div></td></tr></table>
            <table id="t10" style="border-spacing:0"><tr><td id="a10" style="width:50%;padding:0"></td><td id="b10" style="width:50%;padding:0"></td><td id="c10" style="width:50%;padding:0"></td></tr></table>
            <table id="t11" width="400" style="border-spacing:0"><tr><td id="a11" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="b11" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("t1").width, 400., "single 50% table");
                close(b("a1").width, 400., "single 50% cell");
                close(b("t2").width, 303.02, "3x33% table");
                close(b("a2").width, 101., "3x33% a");
                close(b("b2").width, 101., "3x33% b");
                close(b("c2").width, 101.02, "3x33% c");
                close(b("t3").width, 250., "over-100 table");
                close(b("a3").width, 150., "over-100 first");
                close(b("b3").width, 100., "over-100 second");
                close(b("t4").width, 800., "2x100% table");
                close(b("a4").width, 750., "2x100% first");
                close(b("b4").width, 50., "2x100% second");
                close(b("t5").width, 400., "25%+auto table");
                close(b("a5").width, 100., "25%+auto percent");
                close(b("b5").width, 300., "25%+auto auto");
                close(b("t6").width, 400., "col 50% table");
                close(b("a6").width, 400., "col 50% cell");
                close(b("t7").width, 800., "width 100% 3x33%");
                close(b("a7").width, 266.66, "width 100% a");
                close(b("b7").width, 266.66, "width 100% b");
                close(b("c7").width, 266.69, "width 100% c");
                close(b("t8").width, 500., "width 500 60/60");
                close(b("a8").width, 300., "width 500 a");
                close(b("b8").width, 200., "width 500 b");
                close(b("t9").width, 400., "width 400 50%+auto");
                close(b("a9").width, 300., "width 400 a");
                close(b("b9").width, 100., "width 400 b");
                assert_eq!(b("t10").width, 0., "empty percentage table");
                assert_eq!(b("a10").width, 0., "empty percentage cell");
                close(b("t11").width, 400., "width attribute table");
                close(b("a11").width, 200., "width attribute first");
                close(b("b11").width, 200., "width attribute second");
            },
        );
    }

    #[test]
    fn percentage_tables_resolve_nested_and_inline_intrinsic_widths() {
        // Chrome 159 reference widths for deterministic fixed-width divs.
        check(
            r#"<!doctype html><body style="margin:0;font:16px monospace">
            <table id="outer" style="border-spacing:0"><tr><td id="outer_cell" style="width:50%;padding:0"><table id="inner" style="border-spacing:0"><tr><td id="inner_cell" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></td></tr></table>
            <table id="n2" style="border-spacing:0"><tr><td style="padding:0"><table id="n2i" style="border-spacing:0"><tr><td id="n2c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></td></tr></table>
            <table id="n3" style="border-spacing:0"><tr><td id="n3a" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td style="padding:0"><table id="n3i" style="border-spacing:0"><tr><td id="n3b" style="width:33%;padding:0"><div style="width:50px;height:10px"></div></td><td id="n3c" style="width:33%;padding:0"><div style="width:50px;height:10px"></div></td><td id="n3d" style="width:33%;padding:0"><div style="width:50px;height:10px"></div></td></tr></table></td></tr></table>
            <div style="width:600px"><table id="it" style="display:inline-table;border-spacing:0"><tr><td id="it1" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="it2" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="it3" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            <div style="display:inline-block"><table id="ib" style="border-spacing:0"><tr><td id="ib1" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("outer").width, 200., "nested outer table");
                close(b("outer_cell").width, 200., "nested outer cell");
                close(b("inner").width, 200., "nested inner table");
                close(b("inner_cell").width, 200., "nested inner cell");
                close(b("n2").width, 100., "nested auto outer table");
                close(b("n2i").width, 100., "nested auto inner table");
                close(b("n2c").width, 100., "nested auto cell");
                close(b("n3").width, 400., "nested mixed table");
                close(b("n3a").width, 100., "nested mixed 25% cell");
                close(b("n3i").width, 151.5, "nested mixed inner table");
                close(b("n3b").width, 50.5, "nested mixed inner a");
                close(b("n3c").width, 50.5, "nested mixed inner b");
                close(b("n3d").width, 50.5, "nested mixed inner c");
                close(b("it").width, 600., "inline-table width");
                close(b("it1").width, 250., "inline-table first");
                close(b("it2").width, 250., "inline-table second");
                close(b("it3").width, 100., "inline-table clamped");
                close(b("ib").width, 200., "inline-block table");
                close(b("ib1").width, 200., "inline-block cell");
            },
        );
    }

    #[test]
    fn a_percentage_cell_does_not_collapse_text_to_min_content() {
        check(
            r#"<!doctype html><body style="margin:0;padding:0">
            <table style="border-spacing:0"><tr><td id="auto" style="padding:0;font:16px monospace">Hello world</td></tr></table>
            <table style="border-spacing:0"><tr><td id="pct" style="width:50%;padding:0;font:16px monospace">Hello world</td></tr></table>
            </body>"#,
            |b| {
                let auto = b("auto").width;
                assert!(auto > 0., "auto table cell must have width");
                assert!(
                    (b("pct").width - auto * 2.0).abs() < 0.5,
                    "50% cell should use 2x its max-content width: pct={} auto={auto}",
                    b("pct").width
                );
            },
        );
    }
}
