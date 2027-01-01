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

/// One auto/fixed-layout column constraint. `percent` is a fraction in
/// `0..=1`; `is_percent` stays set even when cumulative clamping turns the
/// percentage into zero, matching Blink's optional `Column::percent`.
///
/// `mergeable` mirrors Blink's empty auto-layout tracks: they are ignored by
/// auto/span width distribution until a single-column cell or a spanning cell
/// makes them distributable. `visibility: collapse` columns/rows are not
/// modeled as collapsed tracks yet and keep normal sizing.
#[derive(Clone, Copy)]
struct DistColumn {
    min: f32,
    max: f32,
    percent: f32,
    is_percent: bool,
    constrained: bool,
    mergeable: bool,
    percent_border_padding: f32,
    min_set: bool,
    max_set: bool,
}

impl DistColumn {
    /// Blink's `TableTypes::Column::IsFixed()`: constrained non-percentage
    /// column with a non-zero specified width.
    fn is_fixed(&self) -> bool {
        self.constrained && !self.is_percent && self.max > 0.0
    }
}

/// Constraint of a cell spanning multiple columns. `percent_border_padding`
/// is intentionally absent: Blink's `DistributeColspanCellToColumnsFixed`
/// divides only the spanning cell's percentage among the spanned columns and
/// never propagates its content-box border/padding, so a spanning cell's
/// border/padding must not be applied once per spanned column.
#[derive(Clone)]
struct SpanCell {
    cols: Range<usize>,
    min: f32,
    max: f32,
    percent: f32,
    has_percent: bool,
    constrained: bool,
}

fn resolve_column_percent(column: &DistColumn, target_inline_size: f32) -> f32 {
    column.min.max(
        column.percent * target_inline_size + column.percent_border_padding,
    )
}

/// Blink's `ComputeUndistributableTableSpace`: horizontal border-spacing is
/// counted only around non-mergeable columns (an empty table still reserves
/// both outer gaps).
fn undistributable_spacing(columns: &[DistColumn], gap: f32) -> f32 {
    let mut inline_space_count = 2usize;
    let mut first = true;
    for column in columns {
        if !column.mergeable {
            if first {
                first = false;
            } else {
                inline_space_count += 1;
            }
        }
    }
    gap * inline_space_count as f32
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
        if column.mergeable {
            continue;
        }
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
                if !column.mergeable {
                    computed[i] = column.min;
                }
            }
        }
        K_PERCENTAGE_GUESS => {
            let increase_total = guess_increases[K_PERCENTAGE_GUESS];
            let distributable = target_inline_size - guess_sizes[K_MIN_GUESS];
            let mut remaining = distributable;
            let mut last_computed = None;
            for (i, column) in columns.iter().enumerate() {
                if column.mergeable {
                    continue;
                }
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
                if column.mergeable {
                    continue;
                }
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
                if column.mergeable {
                    continue;
                }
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
                    if column.mergeable {
                        continue;
                    }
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
                    if column.mergeable {
                        continue;
                    }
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
                    if column.mergeable || !column.is_percent {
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

/// Applies one single-column cell constraint to a column, matching Blink's
/// `CellInlineConstraint::Encompass` / `Column::Encompass`.
fn encompass_cell(
    column: &mut DistColumn,
    cell_min: f32,
    cell_max: f32,
    cell_percent: Option<f32>,
    cell_percent_border_padding: f32,
    cell_constrained: bool,
) {
    if column.min_set {
        column.min = column.min.max(cell_min);
    } else {
        column.min = cell_min;
        column.min_set = true;
    }
    let max_from_cell = if column.constrained {
        if cell_constrained { cell_max } else { cell_min }
    } else {
        cell_max
    };
    if column.max_set {
        column.max = column.max.max(max_from_cell);
    } else {
        column.max = max_from_cell;
        column.max_set = true;
    }
    column.max = column.max.max(column.min);
    if let Some(p) = cell_percent {
        // Strict `>` matches Blink's `Column::Encompass` (`cell->percent > percent`):
        // equal percentages keep the earlier cell's border padding. Fixed layout
        // only collects first-row cells, so each column receives at most one
        // single-column percentage constraint there.
        if !column.is_percent || p > column.percent {
            column.percent = p;
            column.is_percent = true;
            column.percent_border_padding = cell_percent_border_padding;
        }
    }
    column.constrained |= cell_constrained;
}

fn outer_width_for_specified(
    box_sizing: BoxSizing,
    horizontal_pb: f32,
    width: f32,
) -> f32 {
    if box_sizing == BoxSizing::BorderBox {
        width.max(horizontal_pb)
    } else {
        width.max(0.0) + horizontal_pb
    }
}

fn distribute_span_auto(
    columns: &mut [DistColumn],
    cols: Range<usize>,
    span: &SpanCell,
    gap: f32,
) {
    let effective_span = cols
        .clone()
        .filter(|&i| !columns[i].mergeable)
        .count();
    let inner_gap = gap * effective_span.saturating_sub(1) as f32;
    if span.has_percent {
        let mut all_count = 0usize;
        let mut percent_count = 0usize;
        let mut nonpercent_count = 0usize;
        let mut columns_percent = 0.0f32;
        let mut nonpercent_max = 0.0f32;
        for i in cols.clone() {
            let column = &columns[i];
            if column.mergeable {
                continue;
            }
            all_count += 1;
            if column.is_percent {
                percent_count += 1;
                columns_percent += column.percent;
            } else {
                nonpercent_count += 1;
                nonpercent_max += column.max;
            }
        }
        let surplus_percent = span.percent - columns_percent;
        if surplus_percent > 0.0 && all_count > percent_count {
            for i in cols.clone() {
                let column = &mut columns[i];
                if column.is_percent || column.mergeable {
                    continue;
                }
                column.percent = if nonpercent_max > 0.0 {
                    surplus_percent * column.max / nonpercent_max
                } else {
                    surplus_percent / nonpercent_count.max(1) as f32
                };
                column.is_percent = true;
            }
        }
    }
    let computed_min = distribute_auto(
        (span.min - inner_gap).max(0.0),
        &columns[cols.clone()],
        true,
    );
    for (idx, i) in cols.clone().enumerate() {
        columns[i].min = columns[i].min.max(computed_min[idx]);
    }
    let computed_max = distribute_auto(
        (span.max - inner_gap).max(0.0),
        &columns[cols.clone()],
        span.constrained,
    );
    for (idx, i) in cols.enumerate() {
        columns[i].max = columns[i]
            .max
            .max(columns[i].min)
            .max(computed_max[idx]);
    }
}

fn distribute_span_fixed(
    columns: &mut [DistColumn],
    cols: Range<usize>,
    span: &SpanCell,
    gap: f32,
) {
    let effective_span = cols
        .clone()
        .filter(|&i| !columns[i].mergeable)
        .count()
        .max(1);
    let inner_gap = gap * effective_span.saturating_sub(1) as f32;
    let cell_min = if span.constrained {
        (span.min - inner_gap).max(0.0)
    } else {
        0.0
    };
    let cell_max = (span.max - inner_gap).max(0.0);
    let new_min = cell_min / effective_span as f32;
    let new_max = cell_max / effective_span as f32;
    let new_percent = span
        .has_percent
        .then(|| span.percent / effective_span as f32);
    // Only the percentage is distributed by `effective_span`. Blink does not
    // copy the spanning cell's `percent_border_padding` to the spanned columns;
    // propagating it here would apply content-box border/padding once per
    // spanned column instead of ignoring it for spanning cells.
    let mut rounding_min = cell_min;
    let mut rounding_max = cell_max;
    let mut last_column = None;
    for i in cols {
        if columns[i].mergeable {
            continue;
        }
        last_column = Some(i);
        let column = &mut columns[i];
        if !column.min_set {
            column.constrained |= span.constrained;
            column.min = new_min;
            column.min_set = true;
        }
        if !column.max_set {
            column.constrained |= span.constrained;
            column.max = new_max;
            column.max_set = true;
        }
        if !column.is_percent && !column.constrained
            && let Some(percent) = new_percent
        {
            column.percent = percent;
            column.is_percent = true;
        }
        rounding_min -= new_min;
        rounding_max -= new_max;
    }
    if let Some(i) = last_column {
        columns[i].min += rounding_min;
        columns[i].max += rounding_max;
    }
}

fn distribute_spans(
    columns: &mut [DistColumn],
    mut spans: Vec<SpanCell>,
    gap: f32,
    fixed_layout: bool,
) {
    // Stable order: narrower spans first, then source order. This matches
    // Blink's colspan distribution order and keeps overlapping spans stable.
    spans.sort_by_key(|span| (span.cols.len(), span.cols.start));
    for span in spans {
        let start = span.cols.start.min(columns.len());
        let end = span.cols.end.min(columns.len());
        if start >= end {
            continue;
        }
        let cols = start..end;
        if fixed_layout {
            distribute_span_fixed(columns, cols, &span, gap);
        } else {
            distribute_span_auto(columns, cols, &span, gap);
        }
    }
}

/// Blink's `ComputeGridInlineMinMax` plus the `ComputeMinMaxSizes` fixed
/// percentage-width override. Fixed columns contribute their max size to the
/// min-content size, matching TablesNG fixed layout.
#[derive(Clone, Copy)]
struct GridInlineSizes {
    min: f32,
    max: f32,
}

fn grid_inline_sizes(
    columns: &[DistColumn],
    fixed_layout: bool,
    allow_percentages: bool,
    fixed_width_percent: bool,
) -> GridInlineSizes {
    let mut min_size = 0.0f32;
    let mut max_size = 0.0f32;
    let mut percent_max_estimate = 0.0f32;
    let mut non_percent_max_sum = 0.0f32;
    let mut percent_sum = 0.0f32;
    for column in columns {
        // Mergeable columns contribute nothing, like Blink's `is_mergeable`.
        if column.mergeable && !column.is_percent && !column.constrained {
            continue;
        }
        // Blink materializes unset min/max inline sizes as zero after
        // constraint collection, so the max participates even when a column
        // only received a specified size from `<col>`.
        let has_size = column.min_set || column.max_set;
        if has_size {
            if fixed_layout && column.is_fixed() {
                min_size += column.max;
            } else if column.min_set {
                min_size += column.min;
            }
            if column.is_percent && column.percent > 0.0 {
                if column.max > 0.0 {
                    let base = (column.max - column.percent_border_padding).max(0.0);
                    if base > 0.0 {
                        percent_max_estimate =
                            percent_max_estimate.max(base / column.percent);
                    }
                }
            } else {
                non_percent_max_sum += column.max;
            }
        }
        if column.max_set {
            max_size += column.max;
        }
        if column.is_percent {
            percent_sum += column.percent;
        }
    }
    let percent_sum = percent_sum.min(1.0);
    if percent_sum > 0.0 && allow_percentages {
        let mut size_from_percent = 0.0f32;
        if non_percent_max_sum > 0.0 {
            size_from_percent = if percent_sum >= 1.0 - 1e-6 {
                K_TABLE_MAX_INLINE_SIZE
            } else {
                non_percent_max_sum / (1.0 - percent_sum)
            };
        }
        max_size = max_size
            .max(size_from_percent)
            .max(percent_max_estimate);
    }
    min_size = min_size.max(0.0);
    max_size = max_size.max(min_size);
    if fixed_layout && fixed_width_percent {
        max_size = K_TABLE_MAX_INLINE_SIZE;
    }
    GridInlineSizes {
        min: min_size,
        max: max_size,
    }
}

/// Port of Blink's `SynchronizeAssignableTableInlineSizeAndColumnsFixed`.
fn synchronize_fixed(target_inline_size: f32, columns: &[DistColumn]) -> Vec<f32> {
    let count = columns.len();
    let mut sizes = vec![0.0f32; count];
    if count == 0 {
        return sizes;
    }
    let mut percent_count = 0usize;
    let mut fixed_count = 0usize;
    let mut auto_count = 0usize;
    let mut zero_constrained_count = 0usize;
    let mut total_percent_size = 0.0f32;
    let mut total_fixed_size = 0.0f32;
    for column in columns {
        if column.is_percent {
            percent_count += 1;
            total_percent_size += resolve_column_percent(column, target_inline_size);
        } else if column.is_fixed() {
            fixed_count += 1;
            total_fixed_size += column.max;
        } else if column.constrained && column.max <= 0.0 {
            zero_constrained_count += 1;
        } else {
            auto_count += 1;
        }
    }
    let mut assigned = 0.0f32;
    let mut last_size = None;
    if fixed_count > 0 {
        let mut scale = 1.0f32;
        let mut scale_available = true;
        let target_fixed_size = (target_inline_size - total_percent_size).max(0.0);
        let scale_up = total_fixed_size < target_fixed_size && auto_count == 0;
        let scale_down = total_fixed_size > target_inline_size;
        if scale_up || scale_down {
            if total_fixed_size != 0.0 {
                scale = target_fixed_size / total_fixed_size;
            } else {
                scale_available = false;
            }
        }
        for (i, column) in columns.iter().enumerate() {
            if !column.is_fixed() {
                continue;
            }
            last_size = Some(i);
            let size = if scale_available {
                scale * column.max
            } else {
                target_inline_size / fixed_count as f32
            };
            sizes[i] = size;
            assigned += size;
        }
    }
    if assigned >= target_inline_size {
        return sizes;
    }
    if percent_count > 0 {
        let mut scale = 1.0f32;
        let mut scale_available = true;
        let scale_up = total_percent_size < target_inline_size - assigned
            && auto_count == 0;
        let scale_down = total_percent_size > target_inline_size - assigned;
        if scale_up || scale_down {
            if total_percent_size != 0.0 {
                scale = (target_inline_size - assigned) / total_percent_size;
            } else {
                scale_available = false;
            }
        }
        // Capture the space before the loop: a shrinking remainder divided by
        // the full column count would give the last column the whole gap.
        let percent_space = target_inline_size - assigned;
        for (i, column) in columns.iter().enumerate() {
            if !column.is_percent {
                continue;
            }
            last_size = Some(i);
            let size = if scale_available {
                scale * resolve_column_percent(column, target_inline_size)
            } else {
                percent_space / percent_count as f32
            };
            sizes[i] = size;
            assigned += size;
        }
    }
    let distributing = target_inline_size - assigned;
    let distribute_zero = zero_constrained_count == count;
    for (i, column) in columns.iter().enumerate() {
        if column.is_percent || column.is_fixed() {
            continue;
        }
        if column.constrained && column.max <= 0.0 && !distribute_zero {
            continue;
        }
        last_size = Some(i);
        let divisor = (if distribute_zero {
            zero_constrained_count
        } else {
            auto_count
        })
        .max(1) as f32;
        sizes[i] = distributing / divisor;
        assigned += sizes[i];
    }
    let delta = target_inline_size - assigned;
    if let Some(i) = last_size {
        sizes[i] += delta;
    }
    sizes
}

/// Builds the column constraints and colspan constraints shared by layout and
/// intrinsic measurement. Mirrors Blink's `ComputeColumnConstraints`:
/// column elements first, then first-row (fixed layout) or all cells,
/// colspan distribution, and cumulative 100% percentage clamping.
fn build_columns(
    ctx: &mut LayoutSession,
    model: &Model,
    room: f32,
    gap: f32,
    fixed_layout: bool,
) -> Vec<DistColumn> {
    let n = model.count;
    let mut columns: Vec<DistColumn> = (0..n)
        .map(|_| DistColumn {
            min: 0.0,
            max: 0.0,
            percent: 0.0,
            is_percent: false,
            constrained: false,
            mergeable: !fixed_layout,
            percent_border_padding: 0.0,
            min_set: false,
            max_set: false,
        })
        .collect();
    for (i, col) in model.columns.iter().enumerate().take(n) {
        let column = &mut columns[i];
        match col {
            LengthVal::Percent(p) => {
                if *p != 0.0 {
                    column.percent = (*p / 100.0).clamp(0.0, 1.0);
                    column.is_percent = true;
                    column.mergeable = false;
                }
            }
            _ => {
                if let Some(w) = col.resolve(room) {
                    let w = w.max(0.0);
                    column.max = w;
                    column.max_set = true;
                    column.constrained = true;
                    if !fixed_layout {
                        column.mergeable = w <= 0.0;
                    }
                }
            }
        }
    }
    let mut spans: Vec<SpanCell> = Vec::new();
    let row_limit = if fixed_layout {
        1
    } else {
        model.rows.len()
    };
    for row in model.rows.iter().take(row_limit) {
        for cell in &row.cells {
            let width_spec = match &cell.content {
                CellContent::Element(id) => Some(ctx.styles[id].width.clone()),
                CellContent::Inline { .. } => None,
            };
            let (box_sizing, horizontal_pb) = match &cell.content {
                CellContent::Element(id) => {
                    let style = &ctx.styles[id];
                    let (pad, border, _) = resolve_edges(style, 0.0);
                    (
                        style.box_sizing,
                        pad.horizontal() + border.horizontal(),
                    )
                }
                CellContent::Inline { .. } => (BoxSizing::ContentBox, 0.0),
            };
            let cell_percent = match &width_spec {
                Some(LengthVal::Percent(p)) => {
                    Some((*p / 100.0).clamp(0.0, 1.0))
                }
                _ => None,
            };
            let specified = if cell_percent.is_some() {
                None
            } else {
                width_spec.as_ref().and_then(|w| w.resolve(room))
            };
            let (small, normal) = match &cell.content {
                CellContent::Element(id) => {
                    // `ignored_cell_widths`: a non-percentage specified width
                    // comes from CSS `width`, not from the subtree, so the
                    // cell's own min-content is measured without it.
                    let small = if fixed_layout {
                        0.0
                    } else if matches!(&width_spec, Some(LengthVal::Px(_))) {
                        min_content_width_root(ctx, *id, true)
                    } else {
                        min_content_width(ctx, *id)
                    };
                    let normal = match (&width_spec, specified) {
                        (
                            Some(LengthVal::Percent(_))
                            | Some(LengthVal::Auto)
                            | Some(LengthVal::None)
                            | None,
                            _,
                        ) => measure_intrinsic_width(ctx, *id),
                        (_, Some(w)) if cell_percent.is_none() => {
                            outer_width_for_specified(box_sizing, horizontal_pb, w)
                        }
                        _ => measure_intrinsic_width(ctx, *id),
                    };
                    (small, normal)
                }
                CellContent::Inline { owner, nodes } => {
                    let (small, normal) = inline_widths(ctx, *owner, nodes);
                    (if fixed_layout { 0.0 } else { small }, normal)
                }
            };
            let cell_min = if fixed_layout { 0.0 } else { small };
            let cell_max = normal.max(cell_min);
            let cell_constrained = specified.is_some() && cell_percent.is_none();
            let cell_percent_border_padding =
                if fixed_layout && cell_percent.is_some()
                    && box_sizing == BoxSizing::ContentBox
                {
                    horizontal_pb
                } else {
                    0.0
                };
            if cell.cols.len() == 1 {
                let i = cell.cols.start;
                if i >= n {
                    continue;
                }
                if fixed_layout && columns[i].constrained {
                    // Specified <col> width takes precedence in fixed layout.
                    continue;
                }
                if !fixed_layout {
                    columns[i].mergeable = false;
                }
                encompass_cell(
                    &mut columns[i],
                    cell_min,
                    cell_max,
                    cell_percent,
                    cell_percent_border_padding,
                    cell_constrained,
                );
            } else {
                // Blink EnsureDistributableColumnExists: the first spanned
                // non-collapsed column becomes distributable.
                if let Some(i) = cell.cols.clone().next().filter(|&i| i < n) {
                    columns[i].mergeable = false;
                }
                spans.push(SpanCell {
                    cols: cell.cols.clone(),
                    min: cell_min,
                    max: cell_max,
                    percent: cell_percent.unwrap_or(0.0),
                    has_percent: cell_percent.is_some(),
                    constrained: cell_constrained,
                });
            }
        }
    }
    distribute_spans(&mut columns, spans, gap, fixed_layout);
    if fixed_layout {
        let total: f32 = columns
            .iter()
            .filter(|column| column.is_percent)
            .map(|column| column.percent)
            .sum();
        if total > 1.0 {
            for column in &mut columns {
                if column.is_percent {
                    column.percent /= total;
                }
            }
        }
    } else {
        // Blink/WebKit clamp the cumulative percentage width to 100% in
        // source order for auto tables; columns past the limit keep their
        // percentage identity with zero percent.
        let mut total = 0.0f32;
        for column in &mut columns {
            if column.is_percent {
                if column.percent + total > 1.0 {
                    column.percent = (1.0 - total).max(0.0);
                }
                total += column.percent;
            }
        }
    }
    for column in &mut columns {
        if !column.mergeable {
            // Blink materializes unset min/max as zero after constraint
            // collection (ApplyCellConstraintsToColumnConstraints).
            column.min_set = true;
            column.max_set = true;
        }
        column.max = column.max.max(column.min);
    }
    columns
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
    ) -> (Vec<f32>, Vec<bool>) {
        let n = self.count;
        if n == 0 {
            return (Vec::new(), Vec::new());
        }
        let fixed_layout = style.table_fixed && !style.width.is_auto();
        let room = (available - gap * (n + 1) as f32).max(0.);
        let columns = build_columns(ctx, self, room, gap, fixed_layout);
        let collapsed: Vec<bool> = columns
            .iter()
            .map(|column| column.mergeable)
            .collect();
        let assignable_room =
            (available - undistributable_spacing(&columns, gap)).max(0.);
        let allow_percentages = style.width_intrinsic != IntrinsicSize::MaxContent;
        let grid = grid_inline_sizes(&columns, fixed_layout, allow_percentages, false);
        let mut target = if style.width.is_auto() {
            grid.max.min(assignable_room).max(grid.min)
        } else {
            assignable_room.max(grid.min)
        };
        for &cap in &self.captions {
            target = target.max(
                (min_content_width(ctx, cap) - undistributable_spacing(&columns, gap))
                    .min(assignable_room),
            );
        }
        let widths = if fixed_layout {
            synchronize_fixed(target, &columns)
        } else {
            distribute_auto(target, &columns, true)
        };
        (widths, collapsed)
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
    let fixed_layout = style.table_fixed && !style.width.is_auto();
    if n > 0 {
        let columns = build_columns(ctx, &model, 0.0, xgap, fixed_layout);
        let width_is_percent = match &style.width {
            LengthVal::Percent(_) => true,
            LengthVal::Calc { percent, .. } => percent.abs() > 1e-6,
            _ => false,
        };
        let allow_percentages = if min_only {
            false
        } else {
            allow_column_percentages(ctx, id, style)
        };
        let grid = grid_inline_sizes(
            &columns,
            fixed_layout,
            allow_percentages,
            fixed_layout && width_is_percent && !min_only,
        );
        let spacing = undistributable_spacing(&columns, xgap);
        table_w = (if min_only { grid.min } else { grid.max }) + spacing;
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
    let (widths, collapsed_columns) =
        model.widths(ctx, &ln.style, ln.dims.content.width, xgap);
    // Blink's ComputeLocationsFromColumns collapses empty mergeable tracks:
    // they consume no inline space and no adjacent border-spacing.
    let mut xs = Vec::with_capacity(widths.len() + 1);
    let mut offset = xgap;
    let mut first_non_collapsed = true;
    for (i, &w) in widths.iter().enumerate() {
        if collapsed_columns.get(i).copied().unwrap_or(false) && w <= 0.0 {
            xs.push(offset);
            continue;
        }
        if first_non_collapsed {
            first_non_collapsed = false;
        } else {
            offset += xgap;
        }
        xs.push(offset);
        offset += w;
    }
    let table_width = offset + if widths.is_empty() { 0.0 } else { xgap };
    xs.push(table_width);
    // Empty mergeable tracks collapse to zero width; when they are the only
    // tracks they must not erase the table width already resolved from CSS
    // (Chrome 159 keeps `width: 400px` on an empty table with a `<col>`).
    let has_active_tracks = widths.iter().enumerate().any(|(i, &w)| {
        !(collapsed_columns.get(i).copied().unwrap_or(false) && w <= 0.0)
    });
    if !widths.is_empty() && has_active_tracks {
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
    // Tables in RTL direction lay out their first column on the right edge
    // (Chrome 159: `dir=rtl` swaps column x positions while keeping content
    // text direction). The column widths and percentages stay logical.
    let rtl = ln.style.direction_rtl;
    let table_width = xs.last().copied().unwrap_or(0.0);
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
            let logical_x = xs[cell.cols.start];
            // A spanning cell covers the column widths plus the inner
            // border-spacing between its non-collapsed tracks only.
            let mut width = 0.0f32;
            let mut covered = 0usize;
            for i in cell.cols.clone() {
                let collapsed = collapsed_columns
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                    && widths.get(i).copied().unwrap_or(0.0) <= 0.0;
                if collapsed {
                    continue;
                }
                if covered > 0 {
                    width += xgap;
                }
                width += widths.get(i).copied().unwrap_or(0.0);
                covered += 1;
            }
            let width = width.max(0.0);
            let x = if rtl {
                (table_width - logical_x - width).max(0.0)
            } else {
                logical_x
            };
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
            let offset = if node.style.writing_mode.is_vertical() {
                let inline_rtl = node.style.direction_rtl
                    ^ matches!(node.style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
                match node.style.text_align.physical(inline_rtl) {
                    ferrum_css::TextAlign::Center => extra / 2.,
                    ferrum_css::TextAlign::Right => extra,
                    _ => 0.,
                }
            } else {
                match node.style.cell_align {
                    CellAlign::Middle => extra / 2.,
                    CellAlign::Bottom => extra,
                    _ => 0.,
                }
            };
            node.translate_subtree(0., ys[r] + offset);
            if node.style.display == Display::TableCell {
                node.dims.translate(0., -offset);
                node.dims.content.height += extra;
                if node.style.writing_mode.is_vertical() {
                    let mut min_x = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    for child in &node.children {
                        let mb = child.dims.margin_box();
                        min_x = min_x.min(mb.x);
                        max_x = max_x.max(mb.right());
                    }
                    for run in &node.text_runs {
                        min_x = min_x.min(run.rect.x);
                        max_x = max_x.max(run.rect.right());
                    }
                    if min_x.is_finite() && max_x >= min_x {
                        let extra_x = (node.dims.content.width - (max_x - min_x)).max(0.);
                        let block_shift = match node.style.cell_align {
                            CellAlign::Middle => extra_x / 2.,
                            CellAlign::Bottom => extra_x,
                            _ => 0.,
                        };
                        let dx = if node.style.writing_mode.block_rtl() {
                            -block_shift
                        } else {
                            block_shift
                        };
                        if dx.abs() > 0.01 {
                            for child in &mut node.children {
                                child.translate_subtree(dx, 0.);
                            }
                            for run in &mut node.text_runs {
                                run.rect.x += dx;
                            }
                        }
                    }
                }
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
        // Chrome 159 (colgroup_span_159.py): the stray `span` leaves the
        // column group, so the empty group counts as one auto column and the
        // fixed 200px table splits into [75, 50, 75]; the `col` inside the
        // span sets the second column. Chrome fosters the `span` before the
        // table, Ferrum keeps it inside as an empty `display:contents` box.
        check(
            r#"<!doctype html><body style="margin:0">
            <table id="t" style="table-layout:fixed;width:200px;border-spacing:0">
                <colgroup><span style="display:contents"><col style="width:50px"></span><col></colgroup>
                <tr><td id="a" style="padding:0">1</td><td id="b" style="padding:0">2</td></tr>
            </table>
            <div style="display:contents">raw text<div id="cell" style="display:table-cell;width:40px">cell</div></div>
            </body>"#,
            |b| {
                assert!(b("a").x.abs() < 0.5);
                assert!((b("a").width - 75.).abs() < 0.5);
                assert!((b("b").x - 75.).abs() < 0.5);
                assert!((b("b").width - 50.).abs() < 0.5);
                // One row only: the empty `span` adds no anonymous row.
                assert!((b("t").height - b("a").height).abs() < 0.5);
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

    #[test]
    fn colspan_percentages_match_chrome_auto_layout() {
        // Chrome 159 reference widths (border-spacing:0, body width 800px).
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <table id="c1" style="border-spacing:0"><tr><td colspan="2" id="c1c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="c2" style="border-spacing:0"><tr><td colspan="2" id="c2c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr><tr><td id="c2a" style="padding:0"><div style="width:30px;height:10px"></div></td><td id="c2b" style="padding:0"><div style="width:70px;height:10px"></div></td></tr></table>
            <table id="c3" style="border-spacing:0"><tr><td id="c3a" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td colspan="2" id="c3bc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="c3d" style="padding:0"><div style="width:300px;height:10px"></div></td></tr></table>
            <table id="c4" style="border-spacing:0"><tr><td id="c4a" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td id="c4b" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td></tr><tr><td colspan="2" id="c4c" style="width:75%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("c1").width, 200., "c1 table");
                close(b("c1c").width, 200., "c1 spanning cell");
                close(b("c2").width, 200., "c2 table");
                close(b("c2a").width, 60., "c2 first cell");
                close(b("c2b").width, 140., "c2 second cell");
                close(b("c2c").width, 200., "c2 spanning cell");
                close(b("c3").width, 800., "c3 table");
                close(b("c3a").width, 175., "c3 25% cell");
                close(b("c3bc").width, 325., "c3 colspan cell");
                close(b("c3d").width, 300., "c3 auto cell");
                close(b("c4").width, 400., "c4 table");
                close(b("c4a").width, 200., "c4 first cell");
                close(b("c4b").width, 200., "c4 second cell");
                close(b("c4c").width, 400., "c4 spanning cell");
            },
        );
    }

    #[test]
    fn fixed_table_percentages_padding_and_colspan_match_chrome() {
        // Chrome 159 reference widths for table-layout:fixed tables.
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <table id="f1" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td colspan="2" id="f1c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="f2" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td colspan="2" id="f2c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="f2d" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="f3" style="table-layout:fixed;width:500px;border-spacing:0"><col style="width:30%"><col><col><tr><td colspan="2" id="f3c" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="f3d" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fp1" style="table-layout:fixed;width:500px;border-spacing:0"><tr><td id="fp1a" style="width:50%;padding:10px;box-sizing:content-box"><div style="width:100px;height:10px"></div></td><td id="fp1b" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fp2" style="table-layout:fixed;width:500px;border-spacing:0"><tr><td id="fp2a" style="width:50%;padding:10px;box-sizing:border-box"><div style="width:100px;height:10px"></div></td><td id="fp2b" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fp3" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="fp3a" style="padding:10px"><div style="width:100px;height:10px"></div></td><td id="fp3b" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fp4" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="fp4a" style="width:50%;padding:10px;box-sizing:content-box"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fp5" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="fp5a" style="width:100px;padding:10px;box-sizing:content-box"><div style="width:50px;height:10px"></div></td><td id="fp5b" style="width:25%;padding:10px;box-sizing:content-box"><div style="width:50px;height:10px"></div></td><td id="fp5c" style="padding:0"><div style="width:50px;height:10px"></div></td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("f1").width, 400., "f1 table");
                close(b("f1c").width, 400., "f1 spanning cell");
                close(b("f2").width, 400., "f2 table");
                close(b("f2c").width, 200., "f2 span cell");
                close(b("f2d").width, 200., "f2 auto cell");
                close(b("f3").width, 500., "f3 table");
                close(b("f3c").width, 275., "f3 colspan cell");
                close(b("f3d").width, 225., "f3 auto cell");
                close(b("fp1").width, 500., "fp1 table");
                close(b("fp1a").width, 270., "fp1 content-box padded percent");
                close(b("fp1b").width, 230., "fp1 auto");
                close(b("fp2").width, 500., "fp2 table");
                close(b("fp2a").width, 250., "fp2 border-box padded percent");
                close(b("fp2b").width, 250., "fp2 auto");
                close(b("fp3").width, 400., "fp3 table");
                close(b("fp3a").width, 200., "fp3 padded auto");
                close(b("fp3b").width, 200., "fp3 auto");
                close(b("fp4").width, 400., "fp4 table");
                close(b("fp4a").width, 400., "fp4 single padded percent");
                close(b("fp5").width, 400., "fp5 table");
                close(b("fp5a").width, 120., "fp5 fixed px padded");
                close(b("fp5b").width, 120., "fp5 percent padded");
                close(b("fp5c").width, 160., "fp5 auto");
            },
        );
    }

    #[test]
    fn fixed_layout_col_and_first_row_width_conflicts_match_chrome() {
        // Chrome 159 reference widths (probe `table_fixed_probe.py`,
        // `out-table-fixed.txt`): 400px `table-layout:fixed`, `border-spacing:0`,
        // default 1px cell padding. A first-row percentage cell overrides a
        // percentage `<col>` (t1), a length `<col>` wins over a cell (t2/t6), a
        // percentage `<col>` wins over a length cell (t3), and all-zero
        // percentage columns split the remainder in equal shares (t4).
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <table id="t1" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:25%"><col><tr><td id="t1a" style="width:75%">a</td><td id="t1b">b</td></tr></table>
            <table id="t2" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:100px"><col><tr><td id="t2a" style="width:75%">a</td><td id="t2b">b</td></tr></table>
            <table id="t3" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:25%"><col><tr><td id="t3a" style="width:300px">a</td><td id="t3b">b</td></tr></table>
            <table id="t4" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="t4a" style="width:0%">a</td><td id="t4b" style="width:0%">b</td><td id="t4c" style="width:0%">c</td></tr></table>
            <table id="t4b" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="t4ba" style="width:0%">a</td><td id="t4bb" style="width:50%">b</td><td id="t4bc" style="width:0%">c</td></tr></table>
            <table id="t5" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:25%"><col style="width:25%"><col><tr><td id="t5a">a</td><td id="t5b">b</td><td id="t5c">c</td></tr></table>
            <table id="t6" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:50%"><col><tr><td id="t6a" style="width:100px">a</td><td id="t6b" style="width:200px">b</td></tr></table>
            <table id="t7" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="t7a" style="width:25%">a</td><td id="t7b" style="width:75%">b</td><td id="t7c">c</td></tr></table>
            <table id="t8" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:0%"><col><tr><td id="t8a" style="width:100px">a</td><td id="t8b">b</td></tr></table>
            <table id="t9" style="table-layout:fixed;width:400px;border-spacing:0"><col style="width:25%"><col><tr><td id="t9a" colspan="2" style="width:100%">a</td></tr><tr><td id="t9b">b</td><td id="t9c">c</td></tr></table>
            <table id="t10" style="table-layout:fixed;width:100px;border-spacing:0"><colgroup><col style="width:300px"><col style="width:300px"></colgroup><tr><td id="t10a" style="padding:0">a</td><td id="t10b" style="padding:0">b</td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("t1a").width, 302., "t1 percent cell over percent col");
                close(b("t1b").width, 98., "t1 auto cell");
                close(b("t2a").width, 100., "t2 length col over percent cell");
                close(b("t2b").width, 300., "t2 auto cell");
                close(b("t3a").width, 100., "t3 percent col over length cell");
                close(b("t3b").width, 300., "t3 auto cell");
                close(b("t4a").width, 133.33, "t4 first zero percent");
                close(b("t4b").width, 133.33, "t4 second zero percent");
                close(b("t4c").width, 133.33, "t4 third zero percent");
                close(b("t4ba").width, 3.88, "t4b zero percent");
                close(b("t4bb").width, 392.22, "t4b scaled half");
                close(b("t4bc").width, 3.88, "t4b trailing zero percent");
                close(b("t5a").width, 100., "t5 first quarter col");
                close(b("t5b").width, 100., "t5 second quarter col");
                close(b("t5c").width, 200., "t5 auto column");
                close(b("t6a").width, 198., "t6 half col");
                close(b("t6b").width, 202., "t6 length cell");
                // t7's auto column gets no leftover in Chrome (1/64px cell,
                // narrower than its padding); only the two percentage cells
                // are compared here.
                close(b("t7a").width, 100.98, "t7 quarter cell");
                close(b("t7b").width, 299., "t7 three-quarter cell");
                close(b("t8a").width, 102., "t8 length cell under zero col");
                close(b("t8b").width, 298., "t8 auto cell");
                close(b("t9a").width, 400., "t9 spanning full-width cell");
                close(b("t9b").width, 133.33, "t9 first spanned column");
                close(b("t9c").width, 266.67, "t9 second spanned column");
                close(b("t10").width, 600., "t10 fixed table expands to column minimum");
                close(b("t10a").width, 300., "t10 first fixed col");
                close(b("t10b").width, 300., "t10 second fixed col");
            },
        );
    }

    #[test]
    fn empty_table_with_mergeable_columns_keeps_specified_width_like_chrome_159() {
        // Chrome 159 (probe codex182r21_159.py): empty auto-layout tables
        // with only mergeable `<col>` tracks still occupy their CSS width.
        check(
            r#"<!doctype html><body style="margin:0;width:800px">
            <table id="t1" style="width:400px;height:40px;border-spacing:0"><col></table>
            <table id="t2" style="width:400px;height:40px;border-spacing:0"></table>
            <table id="t3" style="width:400px;height:40px;border-spacing:0"><col><col></table>
            <table id="t4" style="width:400px;height:40px;border-spacing:0"><colgroup><col></colgroup></table>
            </body>"#,
            |b| {
                for id in ["t1", "t2", "t3", "t4"] {
                    assert!(
                        (b(id).width - 400.).abs() < 0.2,
                        "{id}: got width {}, want 400",
                        b(id).width
                    );
                    assert!(
                        (b(id).height - 40.).abs() < 0.2,
                        "{id}: got height {}, want 40",
                        b(id).height
                    );
                }
            },
        );
    }

    #[test]
    fn column_groups_border_spacing_padding_and_rtl_match_chrome() {
        // Chrome 159 reference widths (probe 15/16).
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <table id="cg" style="border-spacing:0"><colgroup span="2" style="width:25%"></colgroup><tr><td id="cga" style="padding:0"><div style="width:100px;height:10px"></div></td><td id="cgb" style="padding:0"><div style="width:100px;height:10px"></div></td><td id="cgc" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fcolpad" style="table-layout:fixed;width:400px;border-spacing:0"><colgroup span="2" style="width:25%"></colgroup><tr><td style="padding:0"><div style="width:50px;height:10px"></div></td><td style="padding:0"><div style="width:50px;height:10px"></div></td><td id="fcpa" style="padding:0"><div style="width:50px;height:10px"></div></td></tr></table>
            <table id="aspanpad" style="border-spacing:0"><tr><td colspan="2" id="aspc" style="width:50%;padding:10px"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="fspanpad" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td colspan="2" id="fspc" style="width:50%;padding:10px;box-sizing:content-box"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="bspcol" style="border-spacing:10px 0"><tr><td colspan="2" id="bsc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="bspfix" style="table-layout:fixed;width:400px;border-spacing:10px 0"><tr><td colspan="2" id="bsf" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="bsp" style="border-spacing:10px 0"><tr><td id="bspa" style="width:50%;padding:5px"><div style="width:100px;height:10px"></div></td><td id="bspb" style="padding:5px"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="pxpad" style="border-spacing:0"><tr><td id="px1" style="width:100px;padding:0"><div style="width:50px;height:10px"></div></td><td id="px2" style="width:100px;padding:10px;box-sizing:content-box"><div style="width:50px;height:10px"></div></td><td id="px3" style="width:100px;padding:10px;box-sizing:border-box"><div style="width:50px;height:10px"></div></td></tr></table>
            <table id="rtl" style="border-spacing:0" dir="rtl"><tr><td id="rtla" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td id="rtlb" style="padding:0"><div style="width:300px;height:10px"></div></td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("cg").width, 400., "cg table");
                close(b("cga").width, 100., "cg first");
                close(b("cgb").width, 100., "cg second");
                close(b("cgc").width, 200., "cg third");
                close(b("fcolpad").width, 400., "fcolpad table");
                close(b("fcpa").width, 200., "fcolpad third");
                close(b("aspanpad").width, 240., "aspanpad table");
                close(b("aspc").width, 240., "aspanpad cell");
                close(b("fspanpad").width, 400., "fspanpad table");
                close(b("fspc").width, 400., "fspanpad cell");
                close(b("bspcol").width, 220., "bspcol table");
                close(b("bsc").width, 200., "bspcol cell");
                close(b("bsc").x, 10., "bspcol cell x");
                close(b("bspfix").width, 400., "bspfix table");
                close(b("bsf").width, 380., "bspfix cell");
                close(b("bsf").x, 10., "bspfix cell x");
                close(b("bsp").width, 250., "bsp table");
                close(b("bspa").width, 110., "bsp first");
                close(b("bspb").width, 110., "bsp second");
                close(b("bspb").x, 130., "bsp second x");
                close(b("pxpad").width, 320., "pxpad table");
                close(b("px1").width, 100., "pxpad px1");
                close(b("px2").width, 120., "pxpad px2 content-box");
                close(b("px3").width, 100., "pxpad px3 border-box");
                close(b("rtl").width, 400., "rtl table");
                close(b("rtla").width, 100., "rtl first width");
                close(b("rtla").x, 300., "rtl first x");
                close(b("rtlb").width, 300., "rtl second width");
                close(b("rtlb").x, 0., "rtl second x");
            },
        );
    }

    #[test]
    fn percentage_tables_in_ancestors_and_auto_width_fixed_match_chrome() {
        // Chrome 159 reference widths (probe 16/17).
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <div style="display:flex;width:600px"><table id="flex" style="border-spacing:0"><tr><td id="flexc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            <div style="display:grid;width:600px;grid-template-columns:1fr 1fr;justify-items:start"><table id="gridstart" style="border-spacing:0"><tr><td id="gridsc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            <div style="display:grid;width:600px;grid-template-columns:1fr 1fr"><table id="gridstretch" style="border-spacing:0"><tr><td id="gridtc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            <table id="maxc" style="width:max-content;border-spacing:0"><tr><td id="maxcc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="minc" style="width:min-content;border-spacing:0"><tr><td id="mincc" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="f25p" style="table-layout:fixed;width:50%;border-spacing:0"><tr><td id="f25a" style="width:25%;padding:0"><div style="width:100px;height:10px"></div></td><td id="f25b" style="padding:0"><div style="width:100px;height:10px"></div></td></tr></table>
            <table id="autofixed" style="table-layout:fixed;border-spacing:0"><tr><td id="af1" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="af2" style="padding:0"><div style="width:300px;height:10px"></div></td></tr></table>
            <div style="width:600px"><table id="it3" style="display:inline-table;border-spacing:0"><tr><td id="it3a" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td><td id="it3b" style="width:50%;padding:0"><div style="width:100px;height:10px"></div></td></tr></table></div>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("flex").width, 100., "flex table");
                close(b("flexc").width, 100., "flex cell");
                close(b("gridstart").width, 200., "grid start table");
                close(b("gridsc").width, 200., "grid start cell");
                close(b("gridstretch").width, 300., "grid stretch table");
                close(b("gridtc").width, 300., "grid stretch cell");
                close(b("maxc").width, 100., "max-content table");
                close(b("maxcc").width, 100., "max-content cell");
                close(b("minc").width, 100., "min-content table");
                close(b("mincc").width, 100., "min-content cell");
                close(b("f25p").width, 400., "f25p table");
                close(b("f25a").width, 100., "f25p 25% cell");
                close(b("f25b").width, 300., "f25p auto cell");
                close(b("autofixed").width, 600., "auto-width fixed table");
                close(b("af1").width, 300., "auto-width fixed first");
                close(b("af2").width, 300., "auto-width fixed second");
                close(b("it3").width, 200., "inline-table width");
                close(b("it3a").width, 100., "inline-table first");
                close(b("it3b").width, 100., "inline-table second");
            },
        );
    }

    #[test]
    fn fixed_colspan_percent_padding_is_not_applied_per_spanned_column() {
        // Chrome 159 reference widths (probes pbp_final/colspan2/my_colspan):
        // fixed-layout spanning cells contribute their percentage divided by
        // the effective span, but Blink does not propagate a content-box
        // border/padding to the spanned columns, so padding/border of a
        // colspan cell must never be added once per spanned column.
        check(
            r#"<!doctype html><body style="margin:0;width:800px;font:16px monospace">
            <table id="cs_pad" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="cs_pad_a" style="padding:0"><div style="width:20px;height:10px"></div></td><td colspan="2" id="cs_pad_bc" style="width:50%;padding:10px;border:5px solid;box-sizing:content-box"><div style="width:20px;height:10px"></div></td></tr></table>
            <table id="cs_lead" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td colspan="2" id="cs_lead_bc" style="width:50%;padding:10px;border:5px solid;box-sizing:content-box"><div style="width:20px;height:10px"></div></td><td id="cs_lead_c" style="padding:0"><div style="width:20px;height:10px"></div></td></tr></table>
            <table id="cs_bs" style="table-layout:fixed;width:400px;border-spacing:10px 0"><tr><td id="cs_bs_a" style="padding:0"><div style="width:20px;height:10px"></div></td><td colspan="2" id="cs_bs_bc" style="width:50%;padding:10px;border:5px solid;box-sizing:content-box"><div style="width:20px;height:10px"></div></td></tr></table>
            <table id="cs_mix" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="cs_mix_a" style="width:25%;padding:10px;box-sizing:content-box"><div style="width:20px;height:10px"></div></td><td colspan="2" id="cs_mix_bc" style="width:50%;padding:10px;box-sizing:content-box"><div style="width:20px;height:10px"></div></td></tr></table>
            <table id="cs_sp" style="table-layout:fixed;width:400px;border-spacing:10px 0"><tr><td id="cs_sp_a" style="width:50%;padding:10px;border:5px solid;box-sizing:content-box"><div style="width:20px;height:10px"></div></td><td id="cs_sp_b" style="padding:0"><div style="width:20px;height:10px"></div></td></tr></table>
            <table id="cs_single" style="table-layout:fixed;width:400px;border-spacing:0"><tr><td id="cs_single_a" style="padding:0"><div style="width:20px;height:10px"></div></td><td id="cs_single_b" style="width:50%;padding:10px;border:5px solid;box-sizing:content-box"><div style="width:20px;height:10px"></div></td></tr></table>
            </body>"#,
            |b| {
                let close = |got: f32, want: f32, what: &str| {
                    assert!(
                        (got - want).abs() < 0.2,
                        "{what}: got {got}, want {want}"
                    );
                };
                close(b("cs_pad").width, 400., "cs_pad table");
                close(b("cs_pad_a").width, 200., "cs_pad auto cell");
                close(b("cs_pad_bc").width, 200., "cs_pad spanning cell");
                close(b("cs_lead").width, 400., "cs_lead table");
                close(b("cs_lead_bc").width, 200., "cs_lead spanning cell");
                close(b("cs_lead_c").width, 200., "cs_lead auto cell");
                close(b("cs_bs").width, 400., "cs_bs table");
                close(b("cs_bs_a").x, 10., "cs_bs auto cell x");
                close(b("cs_bs_a").width, 180., "cs_bs auto cell width");
                close(b("cs_bs_bc").x, 200., "cs_bs spanning cell x");
                close(b("cs_bs_bc").width, 190., "cs_bs spanning cell width");
                close(b("cs_mix").width, 400., "cs_mix table");
                close(b("cs_mix_a").width, 150., "cs_mix 25% cell");
                close(b("cs_mix_bc").width, 250., "cs_mix spanning cell");
                close(b("cs_sp").width, 400., "cs_spacing table");
                close(b("cs_sp_a").x, 10., "cs_spacing percent cell x");
                close(b("cs_sp_a").width, 215., "cs_spacing percent cell width");
                close(b("cs_sp_b").x, 235., "cs_spacing auto cell x");
                close(b("cs_sp_b").width, 155., "cs_spacing auto cell width");
                close(b("cs_single").width, 400., "cs_single table");
                close(b("cs_single_a").width, 170., "cs_single auto cell");
                close(b("cs_single_b").width, 230., "cs_single percent cell");
            },
        );
    }
}
