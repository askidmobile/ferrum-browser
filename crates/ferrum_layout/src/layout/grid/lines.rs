//! Resolve signed and named grid lines against the explicit grid. Positions
//! are still signed here: implicit tracks can precede the first explicit line.
use super::*;
#[derive(Default)]
pub(super) struct Lines {
    pub size: i32,
    named: HashMap<String, Vec<i32>>,
}

#[derive(Clone, Copy)]
pub(super) struct Range {
    pub start: Option<i32>,
    pub span: usize,
}

impl Lines {
    pub fn new(size: usize, explicit: &[Vec<String>], areas: &[Vec<String>], rows: bool) -> Self {
        let mut lines = Self {
            size: size.min(LIMIT) as i32,
            ..Self::default()
        };
        for (i, names) in explicit.iter().take(size + 1).enumerate() {
            for name in names {
                lines.named.entry(name.clone()).or_default().push(i as i32);
            }
        }
        let mut edges: HashMap<&str, (i32, i32)> = HashMap::new();
        for (r, row) in areas.iter().take(LIMIT).enumerate() {
            for (c, key) in row.iter().take(LIMIT).enumerate() {
                if key.starts_with('.') {
                    continue;
                }
                let i = if rows { r } else { c } as i32;
                let e = edges.entry(key).or_insert((i, i + 1));
                e.0 = e.0.min(i);
                e.1 = e.1.max(i + 1);
            }
        }
        for (name, (lo, hi)) in edges {
            lines
                .named
                .entry(format!("{name}-start"))
                .or_default()
                .push(lo);
            lines
                .named
                .entry(format!("{name}-end"))
                .or_default()
                .push(hi);
        }
        for v in lines.named.values_mut() {
            v.sort_unstable();
            v.dedup();
        }
        lines
    }
    fn find(&self, name: &str, from: i32, n: i32) -> i32 {
        let list = self.named.get(name).map(Vec::as_slice).unwrap_or_default();
        if n > 0 {
            let choices = &list[list.partition_point(|&i| i <= from)..];
            choices
                .get(n as usize - 1)
                .copied()
                .unwrap_or_else(|| from.max(self.size) + n - choices.len() as i32)
        } else {
            let count = list.partition_point(|&i| i < from) as i32;
            if count + n >= 0 {
                list[(count + n) as usize]
            } else {
                from.min(0) + count + n
            }
        }
    }
    fn index(&self, line: &GridLine, start: bool) -> Option<i32> {
        let n = match line {
            GridLine::Line(n, name) => {
                let n = (*n).clamp(-1025, 1025);
                if let Some(name) = name {
                    self.find(name, if n > 0 { -1 } else { self.size + 1 }, n)
                } else if n > 0 {
                    n - 1
                } else {
                    self.size + 1 + n
                }
            }
            GridLine::Ident(name) => {
                let edge = if start { "start" } else { "end" };
                self.named
                    .get(&format!("{name}-{edge}"))
                    .and_then(|v| v.first())
                    .copied()
                    .unwrap_or_else(|| self.find(name, -1, 1))
            }
            _ => return None,
        };
        Some(n)
    }
    fn opposite(&self, from: i32, line: &GridLine, dir: i32) -> i32 {
        let GridLine::Span(n, name) = line else {
            return from + dir;
        };
        let offset = (*n).min(LIMIT as u32) as i32 * dir;
        if let Some(name) = name {
            self.find(name, from, offset)
        } else {
            from + offset
        }
    }
    pub fn resolve(&self, axis: &GridPlacement) -> Range {
        let (s, e) = (&axis.start, &axis.end);
        let (a, b) = match (self.index(s, true), self.index(e, false)) {
            (Some(a), Some(b)) => (a.min(b), a.max(b)),
            (Some(a), None) => (a, self.opposite(a, e, 1)),
            (None, Some(b)) => (self.opposite(b, s, -1), b),
            (None, None) => {
                // A span at both ends drops the end span. An automatic
                // position has no named anchor, so a named span becomes 1.
                let span = match if matches!(s, GridLine::Span(..)) {
                    s
                } else {
                    e
                } {
                    GridLine::Span(n, None) => (*n as usize).clamp(1, LIMIT),
                    _ => 1,
                };
                return Range { start: None, span };
            }
        };
        Range {
            start: Some(a.clamp(-(LIMIT as i32), LIMIT as i32 - 1)),
            span: ((b - a) as usize).clamp(1, LIMIT),
        }
    }
}
