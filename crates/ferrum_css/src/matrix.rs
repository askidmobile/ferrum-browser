//! Column-major transform matrices shared with the Geometry Interfaces API.
use std::ops::Mul;
pub const TWO_D: [usize; 6] = [0, 1, 4, 5, 12, 13];
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    pub m: [f64; 16],
    pub is_2d: bool,
}
impl Default for Matrix {
    fn default() -> Self {
        let mut m = [0.; 16];
        for i in 0..4 {
            m[i * 5] = 1.;
        }
        Self { m, is_2d: true }
    }
}
impl Mul for Matrix {
    type Output = Self;
    fn mul(self, b: Self) -> Self {
        let mut m = [0.; 16];
        for col in 0..4 {
            for row in 0..4 {
                m[col * 4 + row] = (0..4).map(|i| self.m[4 * i + row] * b.m[col * 4 + i]).sum();
            }
        }
        Self {
            m,
            is_2d: self.is_2d && b.is_2d,
        }
    }
}
impl Matrix {
    pub fn from_slice(values: &[f64]) -> Option<Self> {
        let mut out = Self::default();
        match values.len() {
            6 => {
                for (i, &v) in TWO_D.iter().zip(values) {
                    out.m[*i] = v;
                }
            }
            16 => {
                out.m.copy_from_slice(values);
                out.is_2d = false;
            }
            _ => return None,
        }
        Some(out)
    }
    pub fn translation(x: f64, y: f64, z: f64) -> Self {
        let mut t = Self::default();
        t.m[12..15].copy_from_slice(&[x, y, z]);
        t.is_2d = z == 0.;
        t
    }
    pub fn scale(x: f64, y: f64, z: f64) -> Self {
        let mut t = Self::default();
        t.m[0] = x;
        t.m[5] = y;
        t.m[10] = z;
        t.is_2d = z == 1.;
        t
    }
    pub fn rotate(x: f64, y: f64, z: f64, angle: f64) -> Self {
        let norm = x.hypot(y).hypot(z);
        if norm == 0. {
            return Self::default();
        }
        let (x, y, z) = (x / norm, y / norm, z / norm);
        let (s, c) = angle.to_radians().sin_cos();
        let k = 1. - c;
        let mut t = Self::default();
        t.m[0] = x * x * k + c;
        t.m[1] = y * x * k + z * s;
        t.m[2] = z * x * k - y * s;
        t.m[4] = x * y * k - z * s;
        t.m[5] = y * y * k + c;
        t.m[6] = z * y * k + x * s;
        t.m[8] = x * z * k + y * s;
        t.m[9] = y * z * k - x * s;
        t.m[10] = z * z * k + c;
        t.is_2d = x == 0. && y == 0.;
        t
    }
    pub fn skew(x: f64, y: f64) -> Self {
        let mut t = Self::default();
        t.m[4] = x.to_radians().tan();
        t.m[1] = y.to_radians().tan();
        t
    }
    pub fn point(&self, p: [f64; 4]) -> [f64; 4] {
        std::array::from_fn(|row| (0..4).map(|c| self.m[c * 4 + row] * p[c]).sum())
    }
    pub fn inverse(self) -> Self {
        let mut a = self.m;
        let mut out = Self::default();
        out.is_2d = self.is_2d;
        for c in 0..4 {
            let mut pivot = c;
            for r in c + 1..4 {
                if a[c * 4 + r].abs() > a[c * 4 + pivot].abs() {
                    pivot = r;
                }
            }
            let value = a[c * 4 + pivot];
            if value == 0. || !value.is_finite() {
                return Self {
                    m: [f64::NAN; 16],
                    is_2d: false,
                };
            }
            for col in 0..4 {
                let n = 4 * col;
                a.swap(n + pivot, n + c);
                out.m.swap(n + pivot, n + c);
                a[n + c] /= value;
                out.m[n + c] /= value;
            }
            for r in 0..4 {
                if r == c {
                    continue;
                }
                let factor = a[4 * c + r];
                for i in 0..4 {
                    a[4 * i + r] -= factor * a[4 * i + c];
                    out.m[4 * i + r] -= factor * out.m[4 * i + c];
                }
            }
        }
        out
    }
    pub fn css_text(&self) -> String {
        let values = if self.is_2d {
            TWO_D.map(|i| self.m[i]).to_vec()
        } else {
            self.m.to_vec()
        };
        let text = values
            .iter()
            .map(|&v| if v == 0. { "0".into() } else { v.to_string() })
            .collect::<Vec<_>>()
            .join(", ");
        if self.is_2d {
            format!("matrix({text})")
        } else {
            format!("matrix3d({text})")
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        let v = value.trim().to_ascii_lowercase();
        let mut rest = v.as_str();
        let mut t = Self::default();
        if rest == "none" || rest.is_empty() {
            return Some(t);
        }
        while !rest.is_empty() {
            let (f, after) = rest.split_once('(')?;
            let (args, after) = after.split_once(')')?;
            let a = args
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            let num = |i: usize| a.get(i)?.parse::<f64>().ok().filter(|v| v.is_finite());
            let len = |i: usize| length(a.get(i)?);
            let ang = |i: usize| angle(a.get(i)?);
            let mut op = match (f.trim(), a.len()) {
                ("matrix", 6) | ("matrix3d", 16) => {
                    Self::from_slice(&(0..a.len()).map(num).collect::<Option<Vec<_>>>()?)?
                }
                ("translate", 1) | ("translatex", 1) => Self::translation(len(0)?, 0., 0.),
                ("translate", 2) => Self::translation(len(0)?, len(1)?, 0.),
                ("translatey", 1) => Self::translation(0., len(0)?, 0.),
                ("translatez", 1) => Self::translation(0., 0., len(0)?),
                ("translate3d", 3) => Self::translation(len(0)?, len(1)?, len(2)?),
                ("scale", 1) => Self::scale(num(0)?, num(0)?, 1.),
                ("scale", 2) => Self::scale(num(0)?, num(1)?, 1.),
                ("scalex", 1) => Self::scale(num(0)?, 1., 1.),
                ("scaley", 1) => Self::scale(1., num(0)?, 1.),
                ("scalez", 1) => Self::scale(1., 1., num(0)?),
                ("scale3d", 3) => Self::scale(num(0)?, num(1)?, num(2)?),
                ("rotate" | "rotatez", 1) => Self::rotate(0., 0., 1., ang(0)?),
                ("rotatex", 1) => Self::rotate(1., 0., 0., ang(0)?),
                ("rotatey", 1) => Self::rotate(0., 1., 0., ang(0)?),
                ("rotate3d", 4) => Self::rotate(num(0)?, num(1)?, num(2)?, ang(3)?),
                ("skewx" | "skew", 1) => Self::skew(ang(0)?, 0.),
                ("skew", 2) => Self::skew(ang(0)?, ang(1)?),
                ("skewy", 1) => Self::skew(0., ang(0)?),
                ("perspective", 1) => {
                    let mut m = Self::default();
                    let d = len(0)?;
                    if d < 0. {
                        return None;
                    }
                    m.m[11] = -1. / d.max(1.);
                    m.is_2d = false;
                    m
                }
                _ => return None,
            };
            if f.ends_with("3d")
                || matches!(
                    f,
                    "translatez" | "scalez" | "rotatex" | "rotatey" | "rotatez"
                )
            {
                op.is_2d = false;
            }
            t = t * op;
            rest = after.trim_start();
        }
        Some(t)
    }
}
fn unit(s: &str, units: &[(&str, f64)]) -> Option<f64> {
    if s.parse::<f64>().ok() == Some(0.) {
        return Some(0.);
    }
    for &(suffix, factor) in units {
        if let Some(num) = s.strip_suffix(suffix) {
            let v = num.parse::<f64>().ok()? * factor;
            return v.is_finite().then_some(v);
        }
    }
    None
}
pub(crate) fn angle(s: &str) -> Option<f64> {
    unit(
        s,
        &[
            ("deg", 1.),
            ("grad", 0.9),
            ("rad", 180. / std::f64::consts::PI),
            ("turn", 360.),
        ],
    )
}
fn length(s: &str) -> Option<f64> {
    unit(
        s,
        &[
            ("px", 1.),
            ("in", 96.),
            ("cm", 96. / 2.54),
            ("mm", 96. / 25.4),
            ("pt", 96. / 72.),
            ("pc", 16.),
            ("q", 96. / 101.6),
        ],
    )
}

/// Flattened CSS transformation for a painted plane. Kept compact since
/// placements are computed for every box on each scroll / input event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Affine {
    fn default() -> Self {
        Self::IDENTITY
    }
}
impl Affine {
    pub const IDENTITY: Self = Self {
        a: 1.,
        b: 0.,
        c: 0.,
        d: 1.,
        e: 0.,
        f: 0.,
    };
    pub const EMPTY: Self = Self {
        a: 0.,
        d: 0.,
        ..Self::IDENTITY
    };
    pub fn flatten(m: Matrix) -> Self {
        let [a, b, c, d, e, f] = TWO_D.map(|i| {
            let value = m.m[i];
            if value.abs() < 1e-12 {
                0.
            } else {
                value as f32
            }
        });
        let result = Self { a, b, c, d, e, f };
        if result.finite() { result } else { Self::EMPTY }
    }
    pub fn point(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
    pub fn finite(self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|v| v.is_finite())
    }
    pub fn inverse(self) -> Option<Self> {
        if self == Self::IDENTITY {
            return Some(self);
        }
        let det = self.a * self.d - self.b * self.c;
        if det == 0. || !det.is_finite() {
            return None;
        }
        let inv = Self {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        };
        inv.finite().then_some(inv)
    }
    /// Move the origin to (x, y) and convert CSS offsets to pixels.
    pub fn in_space(self, x: f32, y: f32, scale: f32) -> Self {
        Self {
            e: self.e * scale + (1. - self.a) * x - self.c * y,
            f: self.f * scale + (1. - self.d) * y - self.b * x,
            ..self
        }
    }
}
impl Mul for Affine {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        if rhs == Self::IDENTITY {
            return self;
        }
        if self == Self::IDENTITY {
            return rhs;
        }
        let (e, f) = self.point(rhs.e, rhs.f);
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e,
            f,
        }
    }
}
