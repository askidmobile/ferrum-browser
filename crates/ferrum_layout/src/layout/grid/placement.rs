//! Grid auto-placement (CSS Grid §8.5). In column flow, transpose
//! the axes once and use the same packing algorithm and cursor.
use super::{
    lines::{Lines, Range},
    *,
};

#[derive(Clone, Copy, Default)]
pub(super) struct Extent {
    pub first: usize,
    pub count: usize,
}
impl Extent {
    fn new(explicit: i32, ranges: impl Iterator<Item = Range>) -> Self {
        let (mut low, mut high) = (0i64, explicit as i64);
        for Range { start, span } in ranges {
            if let Some(x) = start {
                let x = x as i64;
                low = low.min(x);
                high = high.max(x + span as i64);
            }
        }
        Self {
            first: (-low) as usize,
            count: ((high - low) as usize).min(LIMIT),
        }
    }
    fn shift(&self, range: &mut Range) {
        if let Some(start) = range.start.as_mut() {
            let shifted = (*start as i64 + self.first as i64).clamp(0, LIMIT as i64 - 1) as i32;
            *start = shifted;
            range.span = range.span.min(LIMIT - shifted as usize);
        }
    }
}

pub(super) struct Cell {
    pub item: usize,
    pub c0: usize,
    pub c1: usize,
    pub r0: usize,
    pub r1: usize,
}
pub(super) struct Grid {
    pub columns: Extent,
    pub rows: Extent,
    pub cells: Vec<Cell>,
}

impl Range {
    /// Resolve signed and named lines first, then intersect with the shared
    /// tracks before any implicit tracks can shift the origin. A wholly
    /// out-of-bounds item occupies just the nearest edge track.
    fn bound_to(&mut self, count: i32) {
        if let Some(start) = self.start {
            let first = start.clamp(0, count - 1);
            let end = (start + self.span as i32).clamp(first + 1, count);
            self.start = Some(first);
            self.span = (end - first) as usize;
        } else {
            self.span = self.span.min(count as usize);
        }
    }
}

struct Request {
    item: usize,
    x: Range,
    y: Range,
}
/// Use lazily allocated row masks instead of a hash entry for every
/// occupied cell. Bound the work even on many overlapping "dense" spans.
struct Occupancy {
    rows: Vec<Vec<u64>>,
    work: usize,
}
impl Occupancy {
    fn visit(&mut self, x: usize, y: usize, w: usize, h: usize, mark: bool) -> bool {
        let to = x + w;
        let first = x / 64;
        let end = to.div_ceil(64);
        let work = h * (end - first);
        self.work = self.work.saturating_sub(work.max(1));
        if self.work == 0 {
            return true;
        }
        if mark {
            self.rows.resize_with(self.rows.len().max(y + h), Vec::new)
        }
        for row in self.rows.iter_mut().skip(y).take(h) {
            if mark && row.len() < end {
                row.resize(end, 0);
            }
            for i in first..end.min(row.len()) {
                let lo = x.saturating_sub(i * 64);
                let hi = (to - i * 64).min(64);
                let mask = (u64::MAX << lo) & (u64::MAX >> (64 - hi));
                if mark {
                    row[i] |= mask;
                } else if row[i] & mask != 0 {
                    return false;
                }
            }
        }
        true
    }
    fn set(&mut self, r: &mut Request, x: usize, y: usize) {
        let x = x.min(LIMIT - r.x.span);
        let y = y.min(LIMIT - r.y.span);
        r.x.start = Some(x as i32);
        r.y.start = Some(y as i32);
        self.visit(x, y, r.x.span, r.y.span, true);
    }
    fn vacant(&mut self, r: &Request, x: usize, y: usize) -> bool {
        self.visit(x, y, r.x.span, r.y.span, false)
    }
}
pub(super) fn place(
    style: &ComputedStyle,
    styles: &HashMap<NodeId, ComputedStyle>,
    items: &[FlexChild],
    explicit_cols: usize,
    shared: [bool; 2],
) -> Grid {
    let transpose = style.grid_auto_flow_column;
    let dense = style.grid_auto_flow_dense;
    let areas = &style.grid_template_areas;
    let cols = Lines::new(
        if shared[0] { explicit_cols } else { explicit_cols.max(areas.iter().map(Vec::len).max().unwrap_or(0)) },
        &style.grid_col_line_names,
        areas,
        false,
    );
    let rows = Lines::new(
        if shared[1] { style.grid_template_rows.len() } else { style.grid_template_rows.len().max(areas.len()) },
        &style.grid_row_line_names,
        areas,
        true,
    );
    let auto_placement = ferrum_css::GridPlacement::default();
    let mut items: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(item, child)| {
            let (gc, gr) = match child {
                FlexChild::Node(id) => {
                    let st = &styles[id];
                    (&st.grid_column, &st.grid_row)
                }
                FlexChild::Pseudo { .. } => child
                    .generated(styles, style)
                    .map_or((&auto_placement, &auto_placement), |(st, _)| {
                        (&st.grid_column, &st.grid_row)
                    }),
                FlexChild::TextRun(_) => (&auto_placement, &auto_placement),
            };
            let mut c = cols.resolve(gc);
            let mut r = rows.resolve(gr);
            if shared[0] { c.bound_to(cols.size); }
            if shared[1] { r.bound_to(rows.size); }
            let (x, y) = if transpose { (r, c) } else { (c, r) };
            Request { item, x, y }
        })
        .collect();
    let mut width = Extent::new(
        if transpose { rows.size } else { cols.size },
        items.iter().map(|r| r.x),
    );
    let mut height = Extent::new(
        if transpose { cols.size } else { rows.size },
        items.iter().map(|r| r.y),
    );
    // A shared axis can be filled, but auto-placement cannot grow it.
    let [share_x, share_y] = if transpose { [shared[1], shared[0]] } else { shared };
    let x_limit = if share_x { width.count } else { LIMIT };
    let y_limit = if share_y { height.count } else { LIMIT };
    let mut taken = Occupancy {
        rows: Vec::new(),
        work: 2_097_152,
    };
    for r in &mut items {
        width.shift(&mut r.x);
        height.shift(&mut r.y);
        if let (Some(x), Some(y)) = (r.x.start, r.y.start) {
            taken.set(r, x as usize, y as usize)
        }
    }
    // Items locked to a row may grow the implicit grid beyond the
    // initial column count. Explicit items can overlap each other.
    let mut next = Vec::<usize>::new();
    for r in &mut items {
        if let (None, Some(y)) = (r.x.start, r.y.start) {
            let y = y as usize;
            if y >= next.len() {
                next.resize(y + 1, 0)
            }
            let mut x = if dense { 0 } else { next[y] };
            while x + r.x.span <= x_limit && !taken.vacant(r, x, y) {
                x += 1;
            }
            if share_x {
                x = x.min(x_limit - 1);
                r.x.span = r.x.span.min(x_limit - x);
            }
            taken.set(r, x, y);
            next[y] = (x + r.x.span).min(x_limit);
            width.count = width.count.max(next[y]);
        } else {
            width.count = width.count.max(r.x.span);
        }
    }
    let (mut x, mut y) = (0, 0);
    let mut cells = Vec::with_capacity(items.len());
    for mut r in items {
        if r.y.start.is_none() {
            if dense {
                (x, y) = (0, 0)
            }
            if let Some(c) = r.x.start {
                let c = c as usize;
                if c < x {
                    y += 1
                }
                x = c;
                while y + r.y.span <= y_limit && !taken.vacant(&r, x, y) {
                    y += 1
                }
            } else {
                loop {
                    if x + r.x.span > width.count {
                        x = 0;
                        y += 1
                    }
                    if y + r.y.span > y_limit || taken.vacant(&r, x, y) {
                        break;
                    }
                    x += 1;
                }
            }
            y = y.min(y_limit - 1);
            if share_y {
                r.y.span = r.y.span.min(y_limit - y);
            }
            taken.set(&mut r, x, y);
        }
        height.count = height.count.max(r.y.start.unwrap() as usize + r.y.span);
        let (c, rw) = if transpose { (r.y, r.x) } else { (r.x, r.y) };
        let c0 = c.start.unwrap() as usize;
        let r0 = rw.start.unwrap() as usize;
        cells.push(Cell {
            item: r.item,
            c0,
            r0,
            c1: c0 + c.span,
            r1: r0 + rw.span,
        });
    }
    let (columns, rows) = if transpose {
        (height, width)
    } else {
        (width, height)
    };
    Grid {
        columns,
        rows,
        cells,
    }
}
