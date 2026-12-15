//! Local SVG paint servers. Invert the complete transformation once per
//! painted shape and evaluate the gradient in its own coordinate system.
use super::*;

#[derive(Clone, Copy)]
enum Coordinates {
    Linear {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    Radial {
        fx: f32,
        fy: f32,
        fr: f32,
        dx: f32,
        dy: f32,
        dr: f32,
    },
    Last,
}
impl Coordinates {
    fn position(self, x: f32, y: f32) -> Option<f32> {
        match self {
            Self::Linear {
                x: x0,
                y: y0,
                dx,
                dy,
            } => Some((x - x0) * dx + (y - y0) * dy),
            Self::Last => Some(1.),
            Self::Radial {
                fx,
                fy,
                fr,
                dx,
                dy,
                dr,
            } => {
                let (px, py) = (x - fx, y - fy);
                if dx == 0. && dy == 0. && dr != 0. {
                    return Some((px.hypot(py) - fr) / dr);
                }
                // |P - (F + t * (C-F))| = fr + t * (r-fr).
                let a = dx * dx + dy * dy - dr * dr;
                let h = px * dx + py * dy + fr * dr;
                let c = px * px + py * py - fr * fr;
                if a.abs() < 1e-10 {
                    let t = c / (2. * h);
                    return (t.is_finite() && fr + t * dr >= 0.).then_some(t);
                }
                let d = h * h - a * c;
                if d < 0. {
                    return None;
                }
                let root = d.sqrt();
                let t0 = (h - root) / a;
                let t1 = (h + root) / a;
                [t0.max(t1), t0.min(t1)]
                    .into_iter()
                    .find(|t| fr + t * dr >= 0.)
            }
        }
    }
}

enum Spread {
    Pad,
    Reflect,
    Repeat,
}
pub(super) struct Brush {
    transform: Affine2D,
    coords: Coordinates,
    spread: Spread,
    stops: Vec<(f32, [u8; 4])>,
}

impl Brush {
    pub(super) fn sample(&self, x: f32, y: f32) -> [u8; 4] {
        let (u, v) = self.transform.apply(x, y);
        let Some(t) = self.coords.position(u, v).filter(|t| t.is_finite()) else {
            return [0; 4];
        };
        let stops = &self.stops;
        if matches!(self.coords, Coordinates::Last) {
            return stops[stops.len() - 1].1;
        }
        let t = match self.spread {
            Spread::Pad => t.clamp(0., 1.),
            Spread::Repeat => t.rem_euclid(1.),
            Spread::Reflect => 1. - (1. - t.rem_euclid(2.)).abs(),
        };
        let i = stops.partition_point(|(p, _)| *p <= t);
        if i == 0 {
            return stops[0].1;
        }
        if i == stops.len() {
            return stops[i - 1].1;
        }
        let (p0, a) = stops[i - 1];
        let (p1, b) = stops[i];
        let k = (t - p0) / (p1 - p0);
        std::array::from_fn(|j| (a[j] as f32 + (b[j] as f32 - a[j] as f32) * k).round() as u8)
    }
}

impl Scene {
    pub(super) fn gradient(
        &self,
        link: Option<&str>,
        style: &SvgStyle,
        bounds: [f32; 4],
        b: &mut Budget,
    ) -> Option<Brush> {
        let mut id = *self.ids.get(link?)?;
        let radial = self.nodes[id].name == "radialgradient";
        let mut chain: Vec<usize> = Vec::new();
        let mut stops: Vec<(f32, [u8; 4])> = Vec::new();
        for _ in 0..16 {
            if chain.contains(&id) {
                return None;
            }
            let e = &self.nodes[id];
            if !matches!(e.name.as_str(), "lineargradient" | "radialgradient") || !b.spend(e.cost) {
                return None;
            }
            chain.push(id);
            if stops.is_empty() {
                let color = e
                    .css
                    .color
                    .or_else(|| {
                        e.attr("color")
                            .and_then(|c| parse_svg_paint(c, style.color))
                    })
                    .unwrap_or(style.color);
                for idx in self.children(id) {
                    let stop = &self.nodes[idx];
                    if !b.spend(stop.cost) || stops.len() >= 4096 {
                        return None;
                    }
                    if stop.name != "stop" {
                        continue;
                    }
                    let offset = stop
                        .length("offset", 1., 0.)
                        .clamp(stops.last().map_or(0., |s| s.0), 1.);
                    let current = stop
                        .css
                        .color
                        .or_else(|| stop.attr("color").and_then(|c| parse_svg_paint(c, color)))
                        .unwrap_or(color);
                    let c = stop
                        .attr("stop-color")
                        .and_then(|s| parse_svg_paint(s, current))
                        .unwrap_or([0, 0, 0, 255]);
                    let alpha = stop.length("stop-opacity", 1., 1.).clamp(0., 1.);
                    stops.push((offset, apply_alpha(c, alpha)));
                }
            }
            let Some(&next) = e.href().and_then(|h| self.ids.get(h)) else {
                break;
            };
            id = next;
        }
        if stops.is_empty() {
            return None;
        }
        let attr = |key: &str| chain.iter().find_map(|&i| self.nodes[i].attr(key));
        let len = |key, basis, default| attr(key).and_then(|v| size(v, basis)).unwrap_or(default);
        let (mut transform, (w, h)) = if attr("gradientUnits") == Some("userSpaceOnUse") {
            (style.transform, style.viewport)
        } else {
            let [x, y, w, h] = bounds;
            if w <= 0. || h <= 0. || !bounds.iter().all(|v| v.is_finite()) {
                return None;
            }
            (
                style.transform.then(Affine2D {
                    m: [w, 0., 0., h, x, y],
                }),
                (1., 1.),
            )
        };
        if let Some(raw) = attr("gradientTransform") {
            transform = transform.then(parse_svg_transform(raw));
        }
        let coords = if radial {
            let x = len("cx", w, w * 0.5);
            let y = len("cy", h, h * 0.5);
            let base = w.hypot(h) * std::f32::consts::FRAC_1_SQRT_2;
            let r = len("r", base, base * 0.5);
            let fx = len("fx", w, x);
            let fy = len("fy", h, y);
            let fr = len("fr", base, 0.);
            if r < 0. || fr < 0. {
                return None;
            }
            if r == 0. || (x == fx && y == fy && fr == r) {
                Coordinates::Last
            } else {
                Coordinates::Radial {
                    fx,
                    fy,
                    fr,
                    dx: x - fx,
                    dy: y - fy,
                    dr: r - fr,
                }
            }
        } else {
            let x = len("x1", w, 0.);
            let y = len("y1", h, 0.);
            let dx = len("x2", w, w) - x;
            let dy = len("y2", h, 0.) - y;
            let norm = dx * dx + dy * dy;
            if norm == 0. {
                Coordinates::Last
            } else {
                Coordinates::Linear {
                    x,
                    y,
                    dx: dx / norm,
                    dy: dy / norm,
                }
            }
        };
        let spread = match attr("spreadMethod") {
            Some("reflect") => Spread::Reflect,
            Some("repeat") => Spread::Repeat,
            _ => Spread::Pad,
        };
        Some(Brush {
            transform: transform.inverse()?,
            coords,
            spread,
            stops,
        })
    }
}
