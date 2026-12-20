//! CSS Transforms. Keep percentages unresolved until the reference box
//! exists, and angles intact so animation can cover more than one turn.
use crate::{
    LengthVal, UnitContext,
    matrix::{self, Affine, Matrix},
    values::{parse_length, parse_number, split_top_level_commas, split_top_level_spaces},
};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
enum Operation {
    Translate(LengthVal, LengthVal, f64),
    Scale([f64; 3]),
    Rotate([f64; 3], f64),
    Skew(f64, f64),
    Matrix(Box<Matrix>),
    Blended(Box<(Matrix, [f64; 4])>),
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List(Option<Arc<[Operation]>>);

const DEFAULT_ORIGIN: [LengthVal; 2] = [LengthVal::Percent(50.), LengthVal::Percent(50.)];
static DEFAULT_ORIGIN_STATIC: [LengthVal; 2] = [LengthVal::Percent(50.), LengthVal::Percent(50.)];
static EMPTY_LIST: List = List(None);

#[derive(Clone, Debug, PartialEq)]
struct TransformsInner {
    // CSS Transforms 2 §5: individual transforms precede the list.
    lists: [List; 4],
    origin: [LengthVal; 2],
}

impl Default for TransformsInner {
    fn default() -> Self {
        Self {
            lists: Default::default(),
            origin: DEFAULT_ORIGIN,
        }
    }
}

impl TransformsInner {
    fn is_default(&self) -> bool {
        self.lists.iter().all(|l| l.0.is_none()) && self.origin == DEFAULT_ORIGIN
    }
}

#[derive(Clone, Debug, Default)]
pub struct Transforms(Option<Box<TransformsInner>>);

impl PartialEq for Transforms {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            (Some(a), None) => a.is_default(),
            (None, Some(b)) => b.is_default(),
        }
    }
}

fn slot(name: &str) -> usize {
    match name {
        "translate" => 0,
        "rotate" => 1,
        "scale" => 2,
        _ => 3,
    }
}
impl Transforms {
    pub fn active(&self) -> bool {
        self.0
            .as_deref()
            .is_some_and(|inner| inner.lists.iter().any(|l| l.0.is_some()))
    }
    pub fn get(&self, name: &str) -> &List {
        self.0
            .as_deref()
            .map_or(&EMPTY_LIST, |inner| &inner.lists[slot(name)])
    }
    pub fn set(&mut self, name: &str, list: List) {
        let idx = slot(name);
        if list.0.is_none() {
            if let Some(inner) = self.0.as_deref_mut() {
                inner.lists[idx] = list;
                if inner.is_default() {
                    self.0 = None;
                }
            }
            return;
        }
        let inner = self
            .0
            .get_or_insert_with(|| Box::new(TransformsInner::default()));
        inner.lists[idx] = list;
    }
    pub fn origin(&self) -> &[LengthVal; 2] {
        self.0
            .as_deref()
            .map_or(&DEFAULT_ORIGIN_STATIC, |inner| &inner.origin)
    }
    pub fn copy_origin_from(&mut self, other: &Self) {
        let origin = other.origin();
        if *origin == DEFAULT_ORIGIN {
            if let Some(inner) = self.0.as_deref_mut() {
                inner.origin = DEFAULT_ORIGIN;
                if inner.is_default() {
                    self.0 = None;
                }
            }
            return;
        }
        let inner = self
            .0
            .get_or_insert_with(|| Box::new(TransformsInner::default()));
        inner.origin = origin.clone();
    }
    pub fn set_origin(&mut self, value: &str, ctx: UnitContext) {
        let mut parts = split_top_level_spaces(value);
        if parts.len() == 3 {
            if distance(parts[2], ctx).is_none() {
                return;
            }
            parts.pop();
        }
        if (1..=2).contains(&parts.len())
            && let Some(p) = crate::gradient::object_position(&parts.join(" "), ctx)
        {
            if p == DEFAULT_ORIGIN {
                if let Some(inner) = self.0.as_deref_mut() {
                    inner.origin = p;
                    if inner.is_default() {
                        self.0 = None;
                    }
                }
            } else {
                self.0
                    .get_or_insert_with(|| Box::new(TransformsInner::default()))
                    .origin = p;
            }
        }
    }
    pub fn pivot(&self, w: f32, h: f32) -> (f32, f32) {
        let Some(inner) = self.0.as_deref() else {
            return (w * 0.5, h * 0.5);
        };
        (
            inner.origin[0].resolve_or(w, w * 0.5),
            inner.origin[1].resolve_or(h, h * 0.5),
        )
    }
    pub fn resolve(&self, w: f32, h: f32) -> Affine {
        let Some(inner) = self.0.as_deref() else {
            return Affine::IDENTITY;
        };
        if !inner.lists.iter().any(|l| l.0.is_some()) {
            return Affine::IDENTITY;
        }
        let steps = inner.lists.iter().flat_map(|l| l.ops());
        Affine::flatten(compose(steps, w, h))
    }
    /// Computes a conservative axis-aligned bounding box `(min_x, min_y, max_x, max_y)`
    /// relative to the untranslated element border box `[0, w] x [0, h]` that encloses
    /// the element for EVERY interpolation factor `t in [0, 1]` between `a` and `b`.
    /// Returns `None` when any operation cannot be bounded soundly (e.g. `skew`,
    /// `matrix`, mismatched op lists falling back to matrix decomposition, 3D axes,
    /// differing `transform-origin`, or non-finite values).
    pub fn interval_bounds(a: &Self, b: &Self, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
        if !w.is_finite() || !h.is_finite() || w < 0.0 || h < 0.0 {
            return None;
        }
        let (ox_a, oy_a) = a.pivot(w, h);
        let (ox_b, oy_b) = b.pivot(w, h);
        if !ox_a.is_finite()
            || !oy_a.is_finite()
            || !ox_b.is_finite()
            || !oy_b.is_finite()
            || (ox_a - ox_b).abs() > 1e-3
            || (oy_a - oy_b).abs() > 1e-3
        {
            return None;
        }
        let (ox, oy) = (ox_a as f64, oy_a as f64);
        let mut xmin = -ox;
        let mut xmax = w as f64 - ox;
        let mut ymin = -oy;
        let mut ymax = h as f64 - oy;
        for slot_idx in (0..4).rev() {
            let la = a
                .0
                .as_deref()
                .map_or(&[][..], |inner| inner.lists[slot_idx].ops());
            let lb = b
                .0
                .as_deref()
                .map_or(&[][..], |inner| inner.lists[slot_idx].ops());
            let n = la.len().max(lb.len());
            for i in (0..n).rev() {
                let (op_a, op_b) = match (la.get(i), lb.get(i)) {
                    (Some(x), Some(y)) => (x.clone(), y.clone()),
                    (Some(x), None) => (x.clone(), x.neutral()),
                    (None, Some(y)) => (y.neutral(), y.clone()),
                    (None, None) => unreachable!(),
                };
                match (op_a, op_b) {
                    (
                        Operation::Translate(xa, ya, za),
                        Operation::Translate(xb, yb, zb),
                    ) => {
                        if za != 0.0 || zb != 0.0 {
                            return None;
                        }
                        let txa = xa.resolve_or(w, 0.0) as f64;
                        let txb = xb.resolve_or(w, 0.0) as f64;
                        let tya = ya.resolve_or(h, 0.0) as f64;
                        let tyb = yb.resolve_or(h, 0.0) as f64;
                        if !(txa.is_finite()
                            && txb.is_finite()
                            && tya.is_finite()
                            && tyb.is_finite())
                        {
                            return None;
                        }
                        xmin += txa.min(txb);
                        xmax += txa.max(txb);
                        ymin += tya.min(tyb);
                        ymax += tya.max(tyb);
                    }
                    (Operation::Scale(sa), Operation::Scale(sb)) => {
                        if !(sa[0].is_finite()
                            && sb[0].is_finite()
                            && sa[1].is_finite()
                            && sb[1].is_finite())
                        {
                            return None;
                        }
                        let sx0 = sa[0].min(sb[0]);
                        let sx1 = sa[0].max(sb[0]);
                        let sy0 = sa[1].min(sb[1]);
                        let sy1 = sa[1].max(sb[1]);
                        let xs = [xmin * sx0, xmin * sx1, xmax * sx0, xmax * sx1];
                        let ys = [ymin * sy0, ymin * sy1, ymax * sy0, ymax * sy1];
                        xmin = xs.into_iter().fold(f64::INFINITY, f64::min);
                        xmax = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
                        ymin = ys.into_iter().fold(f64::INFINITY, f64::min);
                        ymax = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
                    }
                    (Operation::Rotate(aa, da), Operation::Rotate(ab, db)) => {
                        if aa[0] != 0.0
                            || aa[1] != 0.0
                            || ab[0] != 0.0
                            || ab[1] != 0.0
                            || !da.is_finite()
                            || !db.is_finite()
                        {
                            return None;
                        }
                        // Any 2D rotation preserves Euclidean distance from the pivot,
                        // so `[-r, r] x [-r, r]` conservatively bounds every angle in `[da, db]`.
                        let r = xmin.abs().max(xmax.abs()).hypot(ymin.abs().max(ymax.abs()));
                        if !r.is_finite() {
                            return None;
                        }
                        xmin = -r;
                        xmax = r;
                        ymin = -r;
                        ymax = r;
                    }
                    _ => return None,
                }
            }
        }
        let out = (
            (xmin + ox) as f32,
            (ymin + oy) as f32,
            (xmax + ox) as f32,
            (ymax + oy) as f32,
        );
        (out.0.is_finite() && out.1.is_finite() && out.2.is_finite() && out.3.is_finite())
            .then_some(out)
    }
    pub fn css_transform(&self, w: f32, h: f32) -> String {
        let l = self.get("transform");
        if l.0.is_none() {
            return "none".into();
        }
        let mut m = compose(l.ops().iter(), w, h);
        for x in &mut m.m {
            if x.abs() < 1e-12 {
                *x = 0.;
            }
        }
        m.css_text()
    }
}
fn compose<'a>(mut it: impl Iterator<Item = &'a Operation>, w: f32, h: f32) -> Matrix {
    let Some(first) = it.next() else {
        return Matrix::default();
    };
    it.fold(first.resolve(w, h), |m, op| m * op.resolve(w, h))
}
fn distance(s: &str, ctx: UnitContext) -> Option<f64> {
    if s.contains('%') {
        return None;
    }
    Some(parse_length(s, ctx)?.resolve(0.)? as f64)
}
fn length(s: &str, ctx: UnitContext) -> Option<LengthVal> {
    let val = parse_length(s, ctx)?;
    (!matches!(val, LengthVal::None | LengthVal::Auto)).then_some(val)
}
fn number(s: &str, ctx: UnitContext) -> Option<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .or_else(|| parse_number(s, ctx).map(f64::from))
}
impl Operation {
    fn parse(f: &str, args: &[&str], ctx: UnitContext) -> Option<Self> {
        use Operation::*;
        let len = |i: usize| length(args[i], ctx);
        let z = LengthVal::zero;
        let factor = |i: usize| match args[i].strip_suffix('%') {
            Some(n) => Some(number(n, ctx)? * 0.01),
            _ => number(args[i], ctx),
        };
        let angle = |i: usize| matrix::angle(args[i]);
        let axis = |s: &str| match s {
            "x" => Some([1., 0., 0.]),
            "y" => Some([0., 1., 0.]),
            "z" => Some([0., 0., 1.]),
            _ => None,
        };
        let op = match (f, args.len()) {
            ("translate" | "translatex", 1) => Translate(len(0)?, z(), 0.),
            ("translatey", 1) => Translate(z(), len(0)?, 0.),
            ("translatez", 1) => Translate(z(), z(), distance(args[0], ctx)?),
            ("translate", 2) => Translate(len(0)?, len(1)?, 0.),
            ("translate3d", 3) => Translate(len(0)?, len(1)?, distance(args[2], ctx)?),
            ("scale", 1) => Scale([factor(0)?, factor(0)?, 1.]),
            ("scale", 2) => Scale([factor(0)?, factor(1)?, 1.]),
            ("scalex", 1) => Scale([factor(0)?, 1., 1.]),
            ("scaley", 1) => Scale([1., factor(0)?, 1.]),
            ("scalez", 1) => Scale([1., 1., factor(0)?]),
            ("scale3d", 3) => Scale([factor(0)?, factor(1)?, factor(2)?]),
            ("rotate" | "rotatez", 1) => Rotate([0., 0., 1.], angle(0)?),
            ("rotatex" | "rotatey", 1) => Rotate(axis(&f[6..])?, angle(0)?),
            ("rotate-axis", 2) => {
                if let Some(a) = axis(args[0]) {
                    Rotate(a, angle(1)?)
                } else {
                    Rotate(axis(args[1])?, angle(0)?)
                }
            }
            ("rotate3d", 4) => Rotate(
                [
                    number(args[0], ctx)?,
                    number(args[1], ctx)?,
                    number(args[2], ctx)?,
                ],
                angle(3)?,
            ),
            ("skew" | "skewx", 1) => Skew(angle(0)?, 0.),
            ("skew", 2) => Skew(angle(0)?, angle(1)?),
            ("skewy", 1) => Skew(0., angle(0)?),
            ("matrix", 6) | ("matrix3d", 16) => {
                let v = args
                    .iter()
                    .map(|s| number(s, ctx))
                    .collect::<Option<Vec<_>>>()?;
                Matrix(Box::new(matrix::Matrix::from_slice(&v)?))
            }
            ("perspective", 1) => {
                let d = distance(args[0], ctx)?;
                if d < 0. {
                    return None;
                }
                let mut m = matrix::Matrix::default();
                m.is_2d = false;
                m.m[11] = -1. / d.max(1.);
                Matrix(Box::new(m))
            }
            _ => return None,
        };
        Some(op)
    }
    fn resolve(&self, w: f32, h: f32) -> Matrix {
        match self {
            Self::Translate(x, y, z) => {
                Matrix::translation(x.resolve_or(w, 0.) as f64, y.resolve_or(h, 0.) as f64, *z)
            }
            Self::Scale([x, y, z]) => Matrix::scale(*x, *y, *z),
            Self::Rotate([x, y, z], a) => Matrix::rotate(*x, *y, *z, *a),
            Self::Skew(x, y) => Matrix::skew(*x, *y),
            Self::Matrix(m) => **m,
            Self::Blended(data) => {
                let (mut m, v) = **data;
                m.m[12] += v[0] * w as f64 + v[1] * h as f64;
                m.m[13] += v[2] * w as f64 + v[3] * h as f64;
                m
            }
        }
    }
    fn neutral(&self) -> Self {
        match self {
            Self::Translate(..) => Self::Translate(LengthVal::zero(), LengthVal::zero(), 0.),
            Self::Scale(_) => Self::Scale([1.; 3]),
            Self::Rotate(axis, _) => Self::Rotate(*axis, 0.),
            Self::Skew(..) => Self::Skew(0., 0.),
            Self::Matrix(_) | Self::Blended(_) => Self::Matrix(Box::default()),
        }
    }
    fn between(&self, other: &Self, p: f32) -> Option<Self> {
        use crate::motion::length;
        let mix = |x: f64, y: f64| x + (y - x) * p as f64;
        Some(match (self, other) {
            (Self::Translate(x, y, z), Self::Translate(u, v, w)) => Self::Translate(
                length(x.clone(), u.clone(), p),
                length(y.clone(), v.clone(), p),
                mix(*z, *w),
            ),
            (Self::Scale(a), Self::Scale(b)) => {
                Self::Scale(std::array::from_fn(|i| mix(a[i], b[i])))
            }
            (Self::Rotate(a, x), Self::Rotate(b, y)) if a == b => Self::Rotate(*a, mix(*x, *y)),
            (Self::Skew(a, b), Self::Skew(c, d)) => Self::Skew(mix(*a, *c), mix(*b, *d)),
            _ => return None,
        })
    }
}
impl List {
    fn ops(&self) -> &[Operation] {
        self.0.as_deref().unwrap_or_default()
    }
    pub(crate) fn parse(name: &str, value: &str, ctx: UnitContext) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        if lower == "none" {
            return Some(Self::default());
        }
        let mut rest = lower.as_str();
        let mut ops = Vec::new();
        if slot(name) < 3 {
            let mut args = split_top_level_spaces(rest);
            let f = match (name, args.len()) {
                ("translate", 3) => "translate3d",
                ("scale", 3) => "scale3d",
                ("rotate", 2) => "rotate-axis",
                ("rotate", 4) => {
                    if matrix::angle(args[0]).is_some() {
                        args.rotate_left(1);
                    }
                    "rotate3d"
                }
                _ => name,
            };
            ops.push(Operation::parse(f, &args, ctx)?);
        } else {
            while !rest.is_empty() {
                if ops.len() >= 256 {
                    return None;
                }
                let (f, after) = rest.split_once('(')?;
                if !f.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return None;
                }
                let mut depth = 1usize;
                let end = after.bytes().position(|b| {
                    match b {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })?;
                let body = after[..end].trim();
                if body.ends_with(',') {
                    return None;
                }
                let args = if body.contains(',') {
                    split_top_level_commas(body)
                } else {
                    split_top_level_spaces(body)
                };
                ops.push(Operation::parse(f, &args, ctx)?);
                rest = after[end + 1..].trim_start();
            }
        }
        (!ops.is_empty()).then(|| Self(Some(ops.into())))
    }
    pub(crate) fn interpolate(&self, other: &Self, p: f32) -> Self {
        let (a, b) = (self.ops(), other.ops());
        if self == other {
            return self.clone();
        }
        let mut result = Vec::with_capacity(a.len().max(b.len()));
        for i in 0..a.len().max(b.len()) {
            let next = match (a.get(i), b.get(i)) {
                (Some(x), Some(y)) => x.between(y, p),
                (Some(x), None) => x.between(&x.neutral(), p),
                (None, Some(y)) => y.neutral().between(y, p),
                _ => unreachable!(),
            };
            if let Some(op) = next {
                result.push(op);
            } else {
                let lhs = compose(a.iter().skip(i), 0., 0.);
                let rhs = compose(b.iter().skip(i), 0., 0.);
                let Some(m) = interpolate_2d(lhs, rhs, p as f64) else {
                    return if p < 0.5 { self } else { other }.clone();
                };
                // A suffix can contain percentages. Keep independent width
                // and height coefficients even when a rotation swaps axes.
                let mix = |w, h| {
                    let x = compose(a.iter().skip(i), w, h);
                    let y = compose(b.iter().skip(i), w, h);
                    [12usize, 13].map(|j| (x.m[j] + (y.m[j] - x.m[j]) * p as f64 - m.m[j]) / 100.)
                };
                let [xx, yx] = mix(100., 0.);
                let [xy, yy] = mix(0., 100.);
                result.push(Operation::Blended(Box::new((m, [xx, xy, yx, yy]))));
                break;
            }
        }
        Self(Some(result.into()))
    }
}

// CSS Transforms 1 §13.2. Normalize both columns independently. The
// residual shear is interpolated separately from angle and signed scale.
fn interpolate_2d(a: Matrix, b: Matrix, p: f64) -> Option<Matrix> {
    fn split(m: Matrix) -> Option<([f64; 2], f64, [f64; 4])> {
        let [a, b, c, d] = [m.m[0], m.m[1], m.m[4], m.m[5]];
        let (mut x, mut y) = (a.hypot(b), c.hypot(d));
        let det = a * d - b * c;
        if !m.is_2d || det == 0. || !det.is_finite() {
            return None;
        }
        if det < 0. {
            if a < d {
                x = -x;
            } else {
                y = -y;
            }
        }
        let (a, b, c, d) = (a / x, b / x, c / y, d / y);
        let rotation = b.atan2(a).to_degrees();
        Some((
            [x, y],
            rotation,
            [a * a - b * c, a * b - b * d, b * a + a * c, b * b + a * d],
        ))
    }
    let (mut sa, mut ra, ma) = split(a)?;
    let (sb, mut rb, mb) = split(b)?;
    if sa[0] < 0. && sb[1] < 0. || sa[1] < 0. && sb[0] < 0. {
        sa = sa.map(|v| -v);
        ra += if ra < 0. { 180. } else { -180. };
    }
    if ra == 0. {
        ra = 360.;
    }
    if rb == 0. {
        rb = 360.;
    }
    if ra - rb > 180. {
        ra -= 360.;
    }
    if rb - ra > 180. {
        rb -= 360.;
    }
    let mix = |a: f64, b: f64| a + p * (b - a);
    let mut m = Matrix::translation(mix(a.m[12], b.m[12]), mix(a.m[13], b.m[13]), 0.);
    for (i, slot) in [0, 1, 4, 5].iter().enumerate() {
        m.m[*slot] = mix(ma[i], mb[i]);
    }
    Some(
        m * Matrix::rotate(0., 0., 1., mix(ra, rb))
            * Matrix::scale(mix(sa[0], sb[0]), mix(sa[1], sb[1]), 1.),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parsed(v: &str) -> List {
        List::parse("transform", v, UnitContext::default()).unwrap()
    }
    fn resolve(l: List) -> Affine {
        let mut t = Transforms::default();
        t.set("transform", l);
        t.resolve(200., 48.)
    }
    #[test]
    fn order_and_box_relative_lengths() {
        let a = resolve(parsed("scale(2)translate(calc(50% - 5px),-25%)"));
        assert_eq!(a.point(1., 2.), (192., -20.));
        let b = resolve(parsed("translate(95px,-25%) scale(200%)"));
        assert_eq!(b.point(1., 2.), (97., -8.));
        assert_eq!(a.inverse().unwrap().point(192., -20.), (1., 2.));
        assert!(resolve(parsed("scaleY(0)")).inverse().is_none());
        assert!(List::parse("transform", "scale(5) nope()", UnitContext::default()).is_none());
    }
    #[test]
    fn individual_properties_precede_the_list() {
        let mut t = Transforms::default();
        for (f, v) in [
            ("transform", "translateX(2px)"),
            ("scale", "3 4"),
            ("rotate", "z 90deg"),
            ("translate", "20% -3px"),
        ] {
            t.set(f, List::parse(f, v, UnitContext::default()).unwrap());
        }
        assert_eq!(t.resolve(100., 100.).point(0., 0.), (20., 3.));
        t.set_origin("bottom left 4px", UnitContext::default());
        assert_eq!(t.pivot(30., 40.), (0., 40.));
        assert_eq!(t.css_transform(100., 100.), "matrix(1, 0, 0, 1, 2, 0)");
    }
    #[test]
    fn animation_preserves_turns_and_rotation_during_matrix_interpolation() {
        let a = parsed("none");
        let b = parsed("rotate(1turn) scale(3)");
        assert_eq!(resolve(a.interpolate(&b, 0.25)).point(4., 0.), (0., 6.));
        let c = parsed("matrix(-1,0,0,-1,12,10)");
        let p = resolve(a.interpolate(&c, 0.5));
        assert_eq!(p.point(0., 0.), (6., 5.));
        assert!(p.a.abs() < 0.00001 && (p.b.abs() - 1.).abs() < 0.00001);
        assert_eq!(
            resolve(parsed("translate(50%, 0px)").interpolate(&parsed("scale(2)"), 0.5))
                .point(0., 0.),
            (50., 0.)
        );
    }

    #[test]
    fn transforms_is_boxed_and_preserves_canonical_equality() {
        assert_eq!(
            std::mem::size_of::<Transforms>(),
            std::mem::size_of::<Option<Box<()>>>(),
            "Transforms should stay pointer-sized on StyleData"
        );
        let mut t = Transforms::default();
        assert_eq!(t, Transforms::default());
        assert!(t.0.is_none());

        t.set("transform", parsed("translateX(12px)"));
        assert!(t.0.is_some());
        assert_ne!(t, Transforms::default());
        t.set("transform", parsed("none"));
        assert!(t.0.is_none());
        assert_eq!(t, Transforms::default());

        t.set_origin("0px 0px", UnitContext::default());
        assert!(t.0.is_some());
        assert_ne!(t, Transforms::default());
        t.copy_origin_from(&Transforms::default());
        assert!(t.0.is_none());
        assert_eq!(t, Transforms::default());
    }
}
