//! Intrinsic inline sizing uses the same resolved grid positions as layout.
//! Percentages are cyclic here and cannot use the viewport as their basis.
use super::*;

fn definite(track: &GridTrack) -> Option<f32> {
    match track {
        GridTrack::Px(px) => Some(px.max(0.)),
        GridTrack::Calc { px, percent } if percent.abs() < 1e-6 => Some(px.max(0.)),
        _ => None,
    }
}

fn fit_content_limit(track: &GridTrack) -> Option<f32> {
    match track {
        GridTrack::FitContent(LengthVal::Px(px)) => Some(px.max(0.)),
        GridTrack::FitContent(LengthVal::Calc { px, percent }) if percent.abs() < 1e-6 => {
            Some(px.max(0.))
        }
        GridTrack::FitContent(_) => Some(f32::INFINITY),
        _ => None,
    }
}

struct Column {
    width: f32,
    limit: f32,
    fit_cap: Option<f32>,
    min_track: bool,
    fr: f32,
    increase: f32,
}

impl Column {
    fn new(track: &GridTrack, min_only: bool) -> Self {
        let (lo, hi) = sizing::bounds(track);
        let floor = definite(lo);
        let width = floor.unwrap_or(0.);
        let cap = if min_only { floor } else { definite(hi) };
        let fit_cap = fit_content_limit(track);
        let limit = fit_cap.unwrap_or_else(|| cap.unwrap_or(f32::INFINITY));
        let min_track = min_only || matches!(hi, GridTrack::MinContent);
        Self {
            width: width.max(cap.unwrap_or(0.)),
            limit: limit.max(width),
            fit_cap,
            min_track,
            fr: if let GridTrack::Fr(f) = hi { *f } else { 0. },
            increase: 0.,
        }
    }
}

/// Determine the fraction for this span before sharing the largest such
/// fraction across the grid. A frozen track consumes its base size first.
fn fraction(columns: &[Column], mut room: f32) -> f32 {
    let mut weight = 0f32;
    let mut floors = Vec::new();
    for c in columns {
        if c.fr > 0. {
            weight += c.fr;
            if c.width > 0. {
                floors.push(c);
            }
        } else {
            room -= c.width;
        }
    }
    // Resolve the largest floor first. Freezing a track can only reduce
    // the fraction, so one ordered pass suffices even for wide spans.
    floors.sort_unstable_by(|a, b| (b.width / b.fr).total_cmp(&(a.width / a.fr)));
    for c in floors {
        if c.width <= c.fr * room / weight.max(1.) {
            break;
        }
        room -= c.width;
        weight -= c.fr;
    }
    (room / weight.max(1.)).max(0.)
}

fn plan_increases(columns: &mut [Column], room: f32, flex: bool) {
    let mut extra = room - columns.iter().map(|c| c.width).sum::<f32>();
    if extra <= 0. {
        return;
    }
    let can_grow = |c: &Column| (c.width < c.limit || (flex && c.fr > 0.)) && (!flex || c.fr > 0.);
    let mut count = 0;
    let mut weight = 0f32;
    let mut caps = Vec::new();
    for c in columns.iter().filter(|c| can_grow(c)) {
        count += 1;
        weight += c.fr;
        let lim = if flex && c.fr > 0. { f32::INFINITY } else { c.limit };
        if lim.is_finite() {
            caps.push(lim - c.width);
        }
    }
    if count == 0 {
        return;
    }
    // Reassign excess beyond fit-content() limits to the uncapped tracks.
    caps.sort_unstable_by(f32::total_cmp);
    for cap in caps {
        if count == 1 || cap * count as f32 >= extra {
            break;
        }
        extra -= cap;
        count -= 1;
    }
    for c in columns.iter_mut().filter(|c| can_grow(c)) {
        let share = c.fr / weight.max(1.) + (1. - weight).max(0.) / count as f32;
        c.increase = c.increase.max(extra * share);
    }
}

pub(in super::super) fn intrinsic_columns(
    ctx: &mut LayoutSession<'_, '_>,
    style: &ComputedStyle,
    items: &[FlexChild],
    min_only: bool,
) -> f32 {
    let explicit = &style.grid_template_columns;
    // A plain, single-column stack needs neither a placement matrix nor
    // a track vector, regardless of the number of children.
    if explicit.is_empty()
        && style.grid_auto_columns.is_empty()
        && style.grid_template_areas.is_empty()
        && !style.grid_auto_flow_column
        && items.iter().all(|child| match child {
            FlexChild::Node(id) => {
                let item = &ctx.styles[id];
                item.grid_column.is_auto() && item.grid_row.is_auto()
            }
            FlexChild::Pseudo { .. } => child
                .generated(ctx.styles, style)
                .is_none_or(|(st, _)| st.grid_column.is_auto() && st.grid_row.is_auto()),
            FlexChild::TextRun(_) => true,
        })
    {
        return items
            .iter()
            .map(|child| measure_grid_child(ctx, style, child, min_only))
            .fold(0., f32::max);
    }
    let grid = placement::place(style, ctx.styles, items, explicit.len(), [false; 2]);
    let expanded;
    let defs = if grid.columns.first == 0 && grid.columns.count == explicit.len() {
        explicit
    } else {
        expanded = tracks(grid.columns, explicit, &style.grid_auto_columns);
        &expanded
    };
    let mut columns: Vec<_> = defs.iter().map(|t| Column::new(t, min_only)).collect();
    let mut spans = Vec::new();
    let mut work = 2_097_152usize;
    for p in &grid.cells {
        let n = p.c1 - p.c0;
        let child = &items[p.item];
        if n == 1 {
            let c = &mut columns[p.c0];
            if let Some(arg) = c.fit_cap {
                // CSS Grid §7.2.1: `fit-content(arg)` represents `min(max-content, max(auto, arg))`
                // so a non-spanning item always floors the track at its min-content contribution!
                let min_c = measure_grid_child(ctx, style, child, true);
                let contrib = if min_only {
                    min_c
                } else {
                    let max_c = measure_grid_child(ctx, style, child, false);
                    max_c.min(min_c.max(arg))
                };
                c.width = c.width.max(contrib);
                c.limit = c.limit.max(c.width);
            } else if c.width < c.limit {
                let use_min = c.min_track;
                c.width = c
                    .width
                    .max(measure_grid_child(ctx, style, child, use_min).min(c.limit));
            }
        } else if let Some(left) = work.checked_sub(n) {
            work = left;
            let flex = columns[p.c0..p.c1].iter().any(|c| c.fr > 0.);
            spans.push((flex, n, p));
        }
    }
    // CSS Grid §12.5. Equal-length spans see the same starting widths.
    // All flexible spans are sized together after the inflexible ones.
    spans.sort_unstable_by_key(|&(flex, n, _)| (flex, n));
    let mut unit = 0f32;
    for group in spans.chunk_by(|a, b| a.0 == b.0 && (a.0 || a.1 == b.1)) {
        let flex_group = group[0].0;
        for &(flex, n, p) in group {
            let slice = &mut columns[p.c0..p.c1];
            if slice
                .iter()
                .all(|c| c.width >= c.limit && !(flex && c.fr > 0.))
            {
                continue;
            }
            let room = measure_grid_child(ctx, style, &items[p.item], min_only)
                - style.column_gap * (n - 1) as f32;
            if flex && !min_only {
                unit = unit.max(fraction(slice, room));
            } else {
                plan_increases(slice, room, flex);
            }
        }
        for c in &mut columns {
            let lim = if flex_group && c.fr > 0. {
                f32::INFINITY
            } else {
                c.limit
            };
            c.width = (c.width + c.increase).min(lim);
            c.increase = 0.;
        }
    }
    if !min_only {
        for c in &columns {
            if c.fr > 0. {
                unit = unit.max(c.width / c.fr.max(1.));
            }
        }
    }
    columns
        .iter()
        .map(|c| c.width.max(c.fr * unit))
        .sum::<f32>()
        + style.column_gap * columns.len().saturating_sub(1) as f32
}
