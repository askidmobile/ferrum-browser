use super::*;

pub(super) fn fixed(t: &GridTrack, basis: Option<f32>) -> Option<f32> {
    Some(
        match t {
            GridTrack::Px(n) => *n,
            GridTrack::Percent(n) => basis? * (*n / 100.),
            GridTrack::Calc { px, percent } => *px + basis? * (*percent / 100.),
            GridTrack::Math(v) => v.resolve_or(basis?, 0.),
            _ => return None,
        }
        .max(0.),
    )
}

/// Keep the two breadths independent. For example minmax(0, 100%)
/// has a fixed minimum and a percentage growth limit, not a fixed size.
pub(super) fn bounds(t: &GridTrack) -> (&GridTrack, &GridTrack) {
    if let GridTrack::MinMax(range) = t {
        (&range.0, &range.1)
    } else {
        (t, t)
    }
}
fn maximum(t: &GridTrack, basis: Option<f32>) -> Option<f32> {
    match t {
        GridTrack::MinMax(b) => fixed(&b.1, basis),
        GridTrack::FitContent(len) => match len {
            LengthVal::Px(n) => Some(n.max(0.)),
            other => basis.and_then(|b| other.resolve(b)).map(|n| n.max(0.)),
        },
        _ => None,
    }
}

/// Distribute the available space among bounded tracks before using
/// flexible fractions. Each upper bound can freeze a track at most once.
pub(super) fn maximize(values: &mut [f32], defs: &[GridTrack], basis: f32, available: f32) {
    let mut left = available - values.iter().sum::<f32>();
    if left <= 0. {
        return;
    }
    let mut increments: Vec<_> = defs
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let room = maximum(t, Some(basis))? - values[i];
            (room > 0.).then_some((room, i))
        })
        .collect();
    increments.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    for (k, &(room, i)) in increments.iter().enumerate() {
        let extra = room.min(left / (increments.len() - k) as f32);
        values[i] += extra;
        left -= extra;
    }
}
/// Resolve the common size of a fraction while freezing tracks at
/// their intrinsic floor or their explicit upper bound.
pub(super) fn flex(values: &mut [f32], fr: &[f32], available: Option<f32>, tracks: &[GridTrack]) {
    if !fr.iter().any(|&k| k > 0.) {
        return;
    }
    let mut active: Vec<_> = fr
        .iter()
        .enumerate()
        .filter_map(|(i, &k)| (k > 0.).then_some(i))
        .collect();
    let mut free = available.unwrap_or(0.)
        - values
            .iter()
            .zip(fr)
            .filter(|(_, k)| **k == 0.)
            .map(|(a, _)| *a)
            .sum::<f32>();
    let natural = active
        .iter()
        .map(|&i| values[i] / fr[i].max(1.))
        .fold(0., f32::max);
    while !active.is_empty() {
        let weight = active.iter().map(|&i| fr[i]).sum::<f32>().max(1.);
        let unit = if available.is_some() {
            (free / weight).max(0.)
        } else {
            natural
        };
        let prev = active.len();
        active.retain(|&i| {
            let wanted = fr[i] * unit;
            let cap = match &tracks[i] {
                GridTrack::FitContent(LengthVal::Px(n)) => n.max(0.),
                GridTrack::FitContent(len) => available
                    .and_then(|a| len.resolve(a))
                    .map_or(f32::INFINITY, |n| n.max(0.)),
                _ => f32::INFINITY,
            };
            if wanted < values[i] || wanted > cap {
                values[i] = wanted.max(values[i]).min(cap);
                free -= values[i];
                false
            } else {
                true
            }
        });
        if active.len() == prev {
            for &i in &active {
                values[i] = fr[i] * unit
            }
            break;
        }
    }
}

pub(super) fn stretch_item(st: &mut ComputedStyle, parent: &ComputedStyle, w: f32, h: f32) {
    if st.height.is_auto()
        && !st.height_intrinsic.is_intrinsic()
        && st.align_self.unwrap_or(parent.align_items) == AlignItems::Stretch
        && !st.margin_top.is_auto()
        && !st.margin_bottom.is_auto()
        && st.aspect_ratio.is_none()
    {
        let (pad, border, margin) = resolve_edges(st, w);
        let mut available = h - margin.vertical();
        if st.box_sizing != BoxSizing::BorderBox {
            available -= pad.vertical() + border.vertical()
        }
        st.height = LengthVal::Px(available.max(0.));
    }
}

/// Measure short spans first. Items with identical span lengths use
/// the same starting sizes and contribute the largest required increase
/// per track. Gutters are part of an item's span, never extra content.
fn accommodate(
    sizes: &mut [f32],
    locked: &[bool],
    intrinsic: &[bool],
    caps: &[f32],
    fr: &[f32],
    gap: f32,
    cells: &[Cell],
    boxes: &[LayoutNode],
    constraint: Option<f32>,
) {
    let mut work = 2_097_152usize;
    let mut spans = Vec::new();
    for (j, p) in cells.iter().enumerate() {
        if p.r1 == p.r0 + 1 {
            if !locked[p.r0] && intrinsic[p.r0] {
                let item = &boxes[j];
                let dims = &item.dims;
                let mut contribution = dims.margin_box().height;
                // A scrollable item has no implicit content floor in a
                // definite flexible track (CSS Grid §6.6). The scroller
                // keeps its padding/borders, margins and explicit minimum.
                if let Some(height) = constraint
                    && fr[p.r0] > 0.
                    && item.style.height.is_auto()
                    && !item.style.height_intrinsic.is_intrinsic()
                    && (!item.style.min_height.is_auto() || matches!(
                        item.style.overflow_y,
                        ferrum_css::style::Overflow::Auto | ferrum_css::style::Overflow::Scroll
                            | ferrum_css::style::Overflow::Hidden
                    ))
                {
                    contribution = apply_explicit_height_constraints(
                        &item.style, height, &dims.padding, &dims.border, 0.,
                    ) + dims.padding.vertical() + dims.border.vertical() + dims.margin.vertical();
                }
                sizes[p.r0] = sizes[p.r0].max(contribution);
            }
        } else if let Some(left) = work.checked_sub(p.r1 - p.r0) {
            work = left;
            let flex = fr[p.r0..p.r1].iter().any(|k| *k > 0.);
            spans.push((flex, p.r1 - p.r0, j));
        }
    }
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable();
    let mut extra = vec![0f32; sizes.len()];
    for group in spans.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        for &(flex, span, j) in group {
            let p = &cells[j];
            let used = sizes[p.r0..p.r1].iter().sum::<f32>() + gap * (span - 1) as f32;
            let needed = boxes[j].dims.margin_box().height - used;
            if needed <= 0. {
                continue;
            }
            let bounds = |i: usize| {
                if locked[i] || !intrinsic[i] {
                    0.
                } else {
                    (caps[i] - sizes[i]).max(0.)
                }
            };
            let room = if flex {
                0.
            } else {
                (p.r0..p.r1).map(bounds).sum::<f32>()
            };
            let remaining = (needed - room).max(0.);
            let weight = |i: usize| {
                if locked[i] {
                    0.
                } else if flex {
                    fr[i]
                } else if intrinsic[i] && caps[i] == 0. {
                    1.
                } else {
                    0.
                }
            };
            let weight_sum = (p.r0..p.r1).map(weight).sum::<f32>();
            for i in p.r0..p.r1 {
                let mut increase = if !flex && room > 0. {
                    bounds(i) * needed.min(room) / room
                } else {
                    0.
                };
                if weight_sum > 0. {
                    increase += remaining * weight(i) / weight_sum;
                }
                extra[i] = extra[i].max(increase);
            }
        }
        for (h, d) in sizes.iter_mut().zip(&mut extra) {
            *h += *d;
            *d = 0.;
        }
    }
}

fn measure(
    defs: &[GridTrack],
    height: Option<f32>,
    gap: f32,
    cells: &[Cell],
    boxes: &[LayoutNode],
    align: JustifyContent,
) -> Vec<f32> {
    let available = height.map(|n| (n - gap * defs.len().saturating_sub(1) as f32).max(0.));
    let mut sizes = vec![0.; defs.len()];
    let mut locked = vec![false; defs.len()];
    let mut intrinsic = vec![true; defs.len()];
    let mut caps = vec![0.; defs.len()];
    let mut fr = vec![0.; defs.len()];
    for (i, t) in defs.iter().enumerate() {
        let (lo, hi) = bounds(t);
        if let Some(n) = fixed(lo, height) {
            sizes[i] = n;
            intrinsic[i] = false;
            locked[i] = !matches!(t, GridTrack::MinMax(_));
        }
        if let GridTrack::Fr(k) = hi {
            fr[i] = *k;
        }
        // `fit-content()` floors at the item's min-content block size rather than clamping below content.
        caps[i] = if matches!(t, GridTrack::FitContent(_)) {
            0.
        } else {
            maximum(t, height).unwrap_or(0.)
        };
    }
    accommodate(
        &mut sizes, &locked, &intrinsic, &caps, &fr, gap, cells, boxes, height,
    );
    // Where the minimum is fixed, a non-spanning item can raise the
    // growth limit during intrinsic sizing, but not the initial base size.
    for (p, b) in cells.iter().zip(boxes) {
        let i = p.r0;
        if p.r1 == i + 1
            && !intrinsic[i]
            && !locked[i]
            && (height.is_none()
                || matches!(
                    bounds(&defs[i]).1,
                    GridTrack::Auto | GridTrack::MinContent | GridTrack::MaxContent
                ))
        {
            let cap = maximum(&defs[i], height).unwrap_or(f32::INFINITY);
            sizes[i] = sizes[i].max(b.dims.margin_box().height.min(cap));
        }
    }
    if let (Some(limit), Some(h)) = (available, height) {
        maximize(&mut sizes, defs, h, limit);
    }
    flex(&mut sizes, &fr, available, defs);
    if let Some(limit) = available
        && matches!(align, JustifyContent::Normal | JustifyContent::Stretch)
    {
        let extra = limit - sizes.iter().sum::<f32>();
        let auto = |t: &GridTrack| matches!(bounds(t).1, GridTrack::Auto);
        let count = defs.iter().filter(|t| auto(t)).count();
        if count > 0 && extra > 0. {
            for (i, t) in defs.iter().enumerate() {
                if auto(t) {
                    sizes[i] += extra / count as f32;
                }
            }
        }
    }
    sizes
}

pub(super) fn rows(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    height: Option<f32>,
    columns: Axis,
    defs: &[GridTrack],
    items: &[FlexChild],
    cells: &[Cell],
) -> f32 {
    let cy = ln.dims.content.y;
    let s = &ln.style;
    let gap = s.row_gap;
    let available = height.map(|n| (n - gap * defs.len().saturating_sub(1) as f32).max(0.));
    let mut sizes = vec![0.; defs.len()];
    let mut locked = vec![false; defs.len()];
    let mut fr = vec![0.; defs.len()];
    for (i, t) in defs.iter().enumerate() {
        if let Some(n) = fixed(t, height) {
            sizes[i] = n;
            locked[i] = true;
        } else if let GridTrack::Fr(k) = bounds(t).1 {
            fr[i] = *k
        }
    }
    let mut provisional = sizes.clone();
    if available.is_some() {
        flex(&mut provisional, &fr, available, defs);
    }
    let full = defs
        .iter()
        .enumerate()
        .all(|(i, _)| locked[i] || fr[i] > 0.);
    let mut definite = vec![0usize];
    for &k in &locked {
        definite.push(definite.last().unwrap() + usize::from(!k))
    }
    let initial = Axis::new(0., &provisional, gap, None, JustifyContent::Start);
    let mut boxes = Vec::with_capacity(cells.len());
    let mut indefinite = Vec::with_capacity(cells.len());
    for p in cells {
        let width = columns.span(p.c0, p.c1);
        let h = if definite[p.r1] == definite[p.r0] || height.is_some() && full {
            Some(initial.span(p.r0, p.r1))
        } else if p.r0 == 0
            && p.r1 == defs.len()
            && matches!(
                s.align_content,
                JustifyContent::Normal | JustifyContent::Stretch
            )
        {
            height
        } else {
            None
        };
        let child = super::layout_grid_child(
            ctx,
            ln,
            &items[p.item],
            columns.lines[p.c0],
            cy,
            width,
            h,
            pos_cb,
            Some((&columns, h.map(|_| &initial), p)),
        );
        boxes.push(child);
        indefinite.push(h.is_none());
    }
    let mut sizes = measure(defs, height, gap, cells, &boxes, s.align_content);
    let intrinsic = sizes.iter().sum::<f32>() + gap * defs.len().saturating_sub(1) as f32;
    // A cyclic percentage is indefinite during intrinsic sizing. Resolve
    // it against that result without changing the outer size a second time.
    let cyclic = |t: &GridTrack| {
        matches!(
            t,
            GridTrack::Percent(_) | GridTrack::Calc { .. } | GridTrack::Math(_)
        )
    };
    if height.is_none()
        && defs
            .iter()
            .any(|t| cyclic(bounds(t).0) || cyclic(bounds(t).1))
    {
        sizes = measure(defs, Some(intrinsic), gap, cells, &boxes, s.align_content);
    }
    let rows = Axis::new(cy, &sizes, gap, height.or(Some(intrinsic)), s.align_content);
    ln.grid_extent = [columns.end_offset(ln.dims.content.x), rows.end_offset(cy)];
    for ((p, mut child), was_indef) in cells.iter().zip(boxes).zip(indefinite) {
        // Intrinsic rows and distributed row gutters are only known now.
        // Limit nested remeasurement just like percentage and stretch passes.
        if ctx.flex_pass < 3
            && let Some(id) = child.dom_node
            && matches!(ctx.styles[&id].grid_template_rows.as_slice(), [GridTrack::Subgrid])
            && (was_indef || rows.gap != initial.gap
                || (p.r0..p.r1).any(|i| rows.span(i,i+1) != initial.span(i,i+1)))
        {
            ctx.flex_pass += 1;
            child = super::layout_grid_child(
                ctx, ln, &items[p.item], columns.lines[p.c0], cy, columns.span(p.c0, p.c1),
                Some(rows.span(p.r0, p.r1)), pos_cb, Some((&columns, Some(&rows), p)),
            );
            ctx.flex_pass -= 1;
        }
        align_child(
            ctx,
            ln,
            &items[p.item],
            &mut child,
            rows.span(p.r0, p.r1),
            rows.lines[p.r0] - cy,
            pos_cb,
            columns.lines[p.c0],
            cy,
            columns.span(p.c0, p.c1),
            was_indef,
        );
        ln.children.push(child);
    }
    intrinsic
}
