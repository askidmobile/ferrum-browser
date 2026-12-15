use super::*;

pub(super) fn view_box(e: &Element) -> Option<[f32; 4]> {
    let nums = parse_numbers(e.attr("viewBox")?);
    let [x, y, w, h] = nums.as_slice() else {
        return None;
    };
    (nums.iter().all(|n| n.is_finite()) && *w > 0. && *h > 0.).then_some([*x, *y, *w, *h])
}
pub(super) fn viewport(e: &Element, [x, y, w, h]: [f32; 4], width: f32, height: f32) -> Affine2D {
    let align = e
        .attr("preserveAspectRatio")
        .unwrap_or("xMidYMid meet")
        .to_ascii_lowercase();
    let (mut sx, mut sy) = (width / w.max(1e-6), height / h.max(1e-6));
    if !align.contains("none") {
        sx = if align.contains("slice") {
            sx.max(sy)
        } else {
            sx.min(sy)
        };
        sy = sx;
    }
    let factor = |min: &str, max: &str| {
        if align.contains(min) {
            0.
        } else if align.contains(max) {
            1.
        } else {
            0.5
        }
    };
    Affine2D {
        m: [
            sx,
            0.,
            0.,
            sy,
            (width - w * sx) * factor("xmin", "xmax") - x * sx,
            (height - h * sy) * factor("ymin", "ymax") - y * sy,
        ],
    }
}

impl Affine2D {
    pub(super) fn translated(self, x: f32, y: f32) -> Self {
        self.then(Self {
            m: [1., 0., 0., 1., x, y],
        })
    }
    pub(super) fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.m;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        Some(Self {
            m: [
                d / det,
                -b / det,
                -c / det,
                a / det,
                (c * f - d * e) / det,
                (b * e - a * f) / det,
            ],
        })
    }
}

pub(super) fn shape(e: &Element, style: &SvgStyle) -> Paths {
    let (width, height) = style.viewport;
    let x = |name| e.length(name, width, 0.);
    let y = |name| e.length(name, height, 0.);
    let mut paths = vec![];
    let quality =
        |r: f32| ((r * style.transform.avg_scale()).max(1.).sqrt() * 6.).clamp(16., 192.) as usize;
    match e.name.as_str() {
        "rect" => {
            let (x0, y0, w, h) = (x("x"), y("y"), x("width"), y("height"));
            if w <= 0. || h <= 0. {
                return paths;
            }
            let rx = e.length("rx", width, y("ry")).clamp(0., w * 0.5);
            let ry = e.length("ry", height, x("rx")).clamp(0., h * 0.5);
            if rx > 0. && ry > 0. {
                let steps = quality(rx.max(ry)) / 4;
                let mut points = Vec::new();
                for (i, (cx, cy)) in [
                    (x0 + w - rx, y0 + ry),
                    (x0 + w - rx, y0 + h - ry),
                    (x0 + rx, y0 + h - ry),
                    (x0 + rx, y0 + ry),
                ]
                .into_iter()
                .enumerate()
                {
                    for s in 0..=steps {
                        let radians = (i as f32 - 1. + s as f32 / steps as f32) * PI * 0.5;
                        points.push((cx + rx * radians.cos(), cy + ry * radians.sin()));
                    }
                }
                paths.push((points, true));
            } else {
                paths.push((
                    vec![(x0, y0), (x0 + w, y0), (x0 + w, y0 + h), (x0, y0 + h)],
                    true,
                ));
            }
        }
        "ellipse" | "circle" => {
            let (cx, cy) = (x("cx"), y("cy"));
            let (rx, ry) = if e.name == "circle" {
                let r = e.length(
                    "r",
                    width.hypot(height) * std::f32::consts::FRAC_1_SQRT_2,
                    0.,
                );
                (r, r)
            } else {
                (x("rx"), y("ry"))
            };
            if rx > 0. && ry > 0. {
                let n = quality(rx.max(ry));
                let pts = (0..n)
                    .map(|i| {
                        let a = i as f32 * PI * 2. / n as f32;
                        (cx + rx * a.cos(), cy + ry * a.sin())
                    })
                    .collect();
                paths.push((pts, true));
            }
        }
        "line" => paths.push((vec![(x("x1"), y("y1")), (x("x2"), y("y2"))], false)),
        "polygon" | "polyline" => {
            let nums = parse_numbers(e.attr("points").unwrap_or(""));
            let pts = nums.chunks_exact(2).map(|xy| (xy[0], xy[1])).collect();
            paths.push((pts, e.name == "polygon"));
        }
        "path" => paths = parse_svg_path(e.attr("d").unwrap_or("")),
        _ => {}
    }
    paths
}
pub(super) fn bounds(paths: &Paths) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = min_x;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = max_x;
    for &(x, y) in paths.iter().flat_map(|(path, _)| path) {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    [min_x, min_y, max_x - min_x, max_y - min_y]
}
