//! The dash phase is a distance along a complete subpath. Measure it in
//! user-space units even though path vertices have already been transformed.
use super::Canvas2dContext;
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct LineDash(Option<Arc<Pattern>>);

#[derive(Debug)]
struct Stop {
    length: f64,
    end: f64,
    ink: f64,
}

#[derive(Debug)]
pub(super) struct Pattern {
    stops: Vec<Stop>,
    width: f64,
    ink: f64,
}

impl Canvas2dContext {
    pub fn set_line_dash(&mut self, segments: &[f64]) {
        if segments.iter().any(|n| !n.is_finite() || *n < 0.) {
            return;
        }
        if segments.is_empty() {
            self.state.line_dash = LineDash::default();
            return;
        }
        let n = segments.len();
        let count = if n % 2 == 0 { n } else { 2 * n };
        let mut stops = Vec::with_capacity(count);
        let mut width = 0.;
        let mut ink = 0.;
        for i in 0..count {
            let length = segments[i % n];
            width = (width + length).min(f64::MAX);
            if i % 2 == 0 {
                ink = (ink + length).min(f64::MAX);
            }
            stops.push(Stop {
                length,
                end: width,
                ink,
            });
        }
        self.state.line_dash = LineDash(Some(Arc::new(Pattern { stops, width, ink })));
    }

    pub fn get_line_dash(&self) -> Vec<f64> {
        self.state
            .line_dash
            .0
            .as_ref()
            .map_or_else(Vec::new, |p| p.stops.iter().map(|s| s.length).collect())
    }

    pub fn set_line_dash_offset(&mut self, offset: f64) {
        if offset.is_finite() {
            self.state.line_dash_offset = offset;
        }
    }
}

impl LineDash {
    pub(super) fn active(&self) -> Option<&Pattern> {
        // Both an all-zero list and a pattern with only zero gaps are solid.
        self.0.as_deref().filter(|p| p.width > p.ink)
    }
}

pub(super) struct Segment<'a> {
    pattern: &'a Pattern,
    start: f64,
    length: f64,
    units_per_pixel: f64,
}

impl Pattern {
    pub(super) fn segment(
        &self,
        transform: [f32; 6],
        dx: f32,
        dy: f32,
        phase: &mut f64,
    ) -> Option<Segment<'_>> {
        let [a, b, c, d, _, _] = transform.map(f64::from);
        let (dx, dy) = (f64::from(dx), f64::from(dy));
        let det = a * d - b * c;
        let length = (d * dx - c * dy).hypot(a * dy - b * dx) / det.abs();
        if !length.is_finite() || length <= 0. {
            return None;
        }
        let start = phase.rem_euclid(self.width);
        *phase = (start + length).rem_euclid(self.width);
        Some(Segment {
            pattern: self,
            start,
            length,
            units_per_pixel: length / dx.hypot(dy),
        })
    }

    // Integral of the on/off pattern inside one period.
    fn ink_before(&self, at: f64) -> f64 {
        let index = self.stops.partition_point(|s| s.end <= at);
        if index == 0 {
            return at;
        }
        let previous = &self.stops[index - 1];
        if index % 2 == 0 {
            previous.ink + (at - previous.end)
        } else {
            previous.ink
        }
    }

    // Integrate across the pixel instead of emitting tiny line fragments.
    // Time is bounded even for subpixel dashes and huge off-screen segments.
    fn ink_over(&self, from: f64, span: f64) -> f64 {
        let start = from.rem_euclid(self.width);
        let index = self.stops.partition_point(|s| s.end <= start);
        if let Some(stop) = self.stops.get(index)
            && stop.end - start >= span
        {
            // Also avoid subtracting two equal rounded coordinates when the
            // phase is very large compared to the width of a single pixel.
            return if index % 2 == 0 { span } else { 0. };
        }
        let tail = span % self.width;
        let full = (span - tail) * (self.ink / self.width);
        let end = start + tail;
        let part = if end <= self.width {
            self.ink_before(end) - self.ink_before(start)
        } else {
            self.ink - self.ink_before(start) + self.ink_before(end - self.width)
        };
        full + part
    }
}

impl Segment<'_> {
    pub(super) fn coverage(&self, projection: f32) -> f32 {
        let center = f64::from(projection) * self.length;
        let half = self.units_per_pixel * 0.5;
        let left = (center - half).max(0.);
        let right = (center + half).min(self.length);
        if right <= left {
            return 0.;
        }
        let ink = self.pattern.ink_over(self.start + left, right - left);
        (ink / self.units_per_pixel).clamp(0., 1.) as f32
    }
}
