//! Resolve a gradient once per box. Positions are in CSS pixels along
//! the gradient line, or turns for conic gradients.
use super::*;

enum Axis {
    Linear { dx: f32, dy: f32, offset: f32 },
    Radial { cx: f32, cy: f32, scale: f32 },
    Conic { cx: f32, cy: f32, from: f32 },
}
struct Stop {
    at: f32,
    color: CssColor,
    exponent: f32,
}

pub struct Resolved {
    axis: Axis,
    stops: Vec<Stop>,
    period: Option<f32>,
}

impl Position {
    fn coords(&self, w: f32, h: f32) -> (f32, f32) {
        (self.x.resolve_or(w, w * 0.5), self.y.resolve_or(h, h * 0.5))
    }
}

impl Extent {
    fn radii(&self, cx: f32, cy: f32, w: f32, h: f32) -> (f32, f32) {
        match *self {
            Extent::Size(ref x, ref y) => (x.resolve_or(w, 0.), y.resolve_or(h, 0.)),
            Extent::Auto {
                circle,
                nearest,
                corner,
            } => {
                let choose = if nearest { f32::min } else { f32::max };
                let x = choose(cx.abs(), (w - cx).abs());
                let y = choose(cy.abs(), (h - cy).abs());
                if circle {
                    let r = if corner { x.hypot(y) } else { choose(x, y) };
                    (r, r)
                } else if corner {
                    let f = std::f32::consts::SQRT_2;
                    (x * f, y * f)
                } else {
                    (x, y)
                }
            }
        }
    }
}

impl Kind {
    fn axis(&self, w: f32, h: f32) -> (Axis, f32) {
        let linear = |dx: f32, dy: f32| {
            // Avoid tiny residuals at right angles. Aligned gradients
            // only require one row or one column of computed colors.
            let dx = if dx.abs() < 1e-6 { 0. } else { dx };
            let dy = if dy.abs() < 1e-6 { 0. } else { dy };
            let length = dx.abs() * w + dy.abs() * h;
            let offset = (length - w * dx - h * dy) * 0.5;
            (Axis::Linear { dx, dy, offset }, length)
        };
        match self {
            Kind::Linear(angle) => {
                let (dx, cos) = angle.rem_euclid(360.).to_radians().sin_cos();
                linear(dx, -cos)
            }
            Kind::Corner(sx, sy) => {
                // The line is perpendicular to the diagonal through
                // the two neighboring corners, even in non-square boxes.
                let d = w.hypot(h).max(1e-8);
                linear(sx * h / d, sy * w / d)
            }
            Kind::Radial { center, extent } => {
                let (cx, cy) = center.coords(w, h);
                let (rx, ry) = extent.radii(cx, cy, w, h);
                let x = rx.max(1e-8);
                (
                    Axis::Radial {
                        cx,
                        cy,
                        scale: x / ry.max(1e-8),
                    },
                    x,
                )
            }
            Kind::Conic { center, from } => {
                let (cx, cy) = center.coords(w, h);
                (
                    Axis::Conic {
                        cx,
                        cy,
                        from: *from,
                    },
                    1.,
                )
            }
        }
    }
}

impl Gradient {
    pub fn resolve(&self, w: f32, h: f32) -> Resolved {
        let (axis, len) = self.kind.axis(w, h);
        let mut positions: Vec<_> = self
            .points
            .iter()
            .map(|s| {
                s.at.as_ref()
                    .and_then(|v| v.resolve(len))
                    .filter(|v| v.is_finite())
            })
            .collect();
        let last = positions.len() - 1;
        let mut start = 0;
        let mut position = *positions[0].get_or_insert(0.);
        positions[last].get_or_insert(len);
        // CSS Images §3.4.3: pin decreasing stops. Distribute each
        // contiguous run of auto stops between its actual neighbors.
        for i in 1..=last {
            if let Some(requested) = positions[i] {
                let end = requested.max(position);
                positions[i] = Some(end);
                let step = (end - position) / (i - start) as f32;
                for (offset, value) in positions[start + 1..i].iter_mut().enumerate() {
                    *value = Some(position + step * (offset + 1) as f32);
                }
                start = i;
                position = end;
            }
        }
        let mut stops: Vec<Stop> = Vec::with_capacity(positions.len());
        let mut hint = None;
        for (point, at) in self.points.iter().zip(positions) {
            let at = at.unwrap();
            if let Some(color) = point.color {
                if let Some(x) = hint.take()
                    && let Some(prev) = stops.last_mut()
                    && at > prev.at
                {
                    let r: f32 = (x - prev.at) / (at - prev.at);
                    prev.exponent = if r <= 0. {
                        0.
                    } else if r >= 1. {
                        f32::INFINITY
                    } else {
                        -1. / r.log2()
                    };
                }
                stops.push(Stop {
                    at,
                    color,
                    exponent: 1.,
                });
            } else {
                hint = Some(at);
            }
        }
        let period = self.repeat.then(|| stops.last().unwrap().at - stops[0].at);
        Resolved {
            axis,
            stops,
            period,
        }
    }
}
impl Resolved {
    pub fn varies_x(&self) -> bool {
        !matches!(self.axis, Axis::Linear { dx: 0., .. })
    }
    pub fn varies_y(&self) -> bool {
        !matches!(self.axis, Axis::Linear { dy: 0., .. })
    }
    pub fn solid(&self) -> Option<CssColor> {
        let first = self.stops[0].color;
        if self.period == Some(0.) {
            return Some(self.average());
        }
        self.stops.iter().all(|s| s.color == first).then_some(first)
    }
    /// Coordinates relative to the top left of the gradient box.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> CssColor {
        let mut t = match self.axis {
            Axis::Linear { dx, dy, offset } => x * dx + y * dy + offset,
            Axis::Radial { cx, cy, scale } => {
                let dx = x - cx;
                let dy = (y - cy) * scale;
                (dx * dx + dy * dy).sqrt()
            }
            Axis::Conic { cx, cy, from } => {
                ((x - cx).atan2(cy - y) / std::f32::consts::TAU - from).rem_euclid(1.)
            }
        };
        let first = &self.stops[0];
        if let Some(period) = self.period {
            if period <= 0. {
                return self.average();
            }
            t = first.at + (t - first.at).rem_euclid(period)
        }
        if t < first.at {
            return first.color;
        }
        let n = self.stops.len();
        if t >= self.stops[n - 1].at {
            return self.stops[n - 1].color;
        }
        // Equal-position stops make hard edges. At the edge itself
        // select the last specified color at that position.
        let j = if n == 2 {
            1
        } else {
            self.stops.partition_point(|s| s.at <= t)
        };
        if j == 0 || j >= n {
            return first.color;
        }
        let a = &self.stops[j - 1];
        let b = &self.stops[j];
        let mut fraction = (t - a.at) / (b.at - a.at);
        if a.exponent != 1. && fraction > 0. {
            fraction = fraction.powf(a.exponent)
        }
        interpolate(a.color, b.color, fraction)
    }

    // Repeating gradients with a zero period become a constant average.
    fn average(&self) -> CssColor {
        let mut channels = [0f32; 4];
        let n = self.stops.len();
        for (i, stop) in self.stops.iter().enumerate() {
            let color = stop.color.to_rgba_array();
            let weight = if i == 0 || i == n - 1 { 0.5 } else { 1. };
            for k in 0..3 {
                channels[k] += color[k] as f32 * color[3] as f32 * weight;
            }
            channels[3] += color[3] as f32 * weight;
        }
        let channel = |i: usize| (channels[i] / channels[3]).round() as u8;
        CssColor::rgba(
            channel(0),
            channel(1),
            channel(2),
            (channels[3] / (n - 1) as f32).round() as u8,
        )
    }
}

#[inline]
fn interpolate(a: CssColor, b: CssColor, t: f32) -> CssColor {
    let (weight, alpha) = if a.a == b.a {
        (t, a.a)
    } else {
        let right = t * b.a as f32;
        let alpha = (1. - t) * a.a as f32 + right;
        if alpha < 0.5 {
            return CssColor::TRANSPARENT;
        }
        (right / alpha, (alpha + 0.5) as u8)
    };
    let mix = |l: u8, r: u8| (l as f32 + (r as f32 - l as f32) * weight + 0.5) as u8;
    CssColor::rgba(mix(a.r, b.r), mix(a.g, b.g), mix(a.b, b.b), alpha)
}
