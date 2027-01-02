//! The DOM geometry objects expose live aliases such as m41/e, not unrelated
//! copies. All arithmetic is done in f64, independent of screen scale.
use crate::{
    JsRuntime, JsVal, ObjId, events::prototype, value::ObjectKind, web_apis::throw_dom_exception,
};
use ferrum_css::matrix::{Matrix, TWO_D};

const MATRIX: [&str; 16] = [
    "m11", "m12", "m13", "m14", "m21", "m22", "m23", "m24", "m31", "m32", "m33", "m34", "m41",
    "m42", "m43", "m44",
];
const ALIAS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const POINT: [&str; 4] = ["x", "y", "z", "w"];
const RECT: [&str; 4] = ["x", "y", "width", "height"];
type ResultVal = Result<JsVal, JsVal>;

#[derive(Debug, Clone)]
pub enum Value {
    Matrix(Matrix),
    Rect([f64; 4]),
    Point([f64; 4]),
}
#[derive(Debug, Clone)]
pub struct Geometry {
    readonly: bool,
    value: Value,
}
// The wire representation has fixed dimensions. A received graph cannot
// select an arbitrary prototype, array length or renderer heap object.
impl ferrum_platform::ipc::Wire for Geometry {
    fn write(&self, out: &mut ferrum_platform::ipc::Encoder) -> ferrum_platform::ipc::Result<()> {
        self.readonly.write(out)?;
        let (tag, data): (u8, &[f64]) = match &self.value {
            Value::Matrix(m) => (u8::from(!m.is_2d), &m.m),
            Value::Rect(v) => (2, v),
            Value::Point(v) => (3, v),
        };
        tag.write(out)?;
        for n in data {
            n.write(out)?;
        }
        Ok(())
    }
    fn read(input: &mut ferrum_platform::ipc::Decoder<'_>) -> ferrum_platform::ipc::Result<Self> {
        let readonly = input.read()?;
        let tag: u8 = input.read()?;
        let value = match tag {
            0 | 1 => {
                let mut matrix = Matrix::default();
                for n in &mut matrix.m {
                    *n = input.read()?;
                }
                matrix.is_2d = tag == 0;
                if matrix.is_2d
                    && matrix
                        .m
                        .iter()
                        .zip(Matrix::default().m)
                        .enumerate()
                        .any(|(i, (n, def))| !TWO_D.contains(&i) && *n != def)
                {
                    return Err(ferrum_platform::ipc::invalid());
                }
                Value::Matrix(matrix)
            }
            2 | 3 => {
                let v = [input.read()?, input.read()?, input.read()?, input.read()?];
                if tag == 2 {
                    Value::Rect(v)
                } else {
                    Value::Point(v)
                }
            }
            _ => return Err(ferrum_platform::ipc::invalid()),
        };
        Ok(Self { readonly, value })
    }
}
impl Geometry {
    pub(crate) fn is_writable_point(&self) -> bool {
        !self.readonly && matches!(self.value, Value::Point(_))
    }
    pub(crate) fn restore(&self, rt: &mut JsRuntime) -> ObjId {
        let JsVal::Object(id) = alloc(rt, self.value.clone(), self.readonly) else {
            unreachable!()
        };
        id
    }
}
fn idx(key: &str) -> Option<usize> {
    if key.len() == 1 {
        ALIAS.iter().position(|&n| n == key).map(|i| TWO_D[i])
    } else {
        MATRIX.iter().position(|&n| n == key)
    }
}

impl Geometry {
    pub(crate) fn get(&self, k: &str) -> Option<JsVal> {
        let num = match self.value {
            Value::Matrix(m) => match k {
                "is2D" => return Some(JsVal::Bool(m.is_2d)),
                "isIdentity" => return Some(JsVal::Bool(m.m == Matrix::default().m)),
                _ => m.m[idx(k)?],
            },
            Value::Point(p) => p[POINT.iter().position(|&s| s == k)?],
            Value::Rect(r) => {
                let [x, y, w, h] = r;
                match k {
                    "top" => y.min(y + h),
                    "left" => x.min(x + w),
                    "right" => x.max(x + w),
                    "bottom" => y.max(y + h),
                    _ => r[RECT.iter().position(|&s| s == k)?],
                }
            }
        };
        Some(JsVal::Number(num))
    }
    pub(crate) fn set(&mut self, k: &str, v: &JsVal) -> bool {
        if self.get(k).is_none() {
            return false;
        }
        if self.readonly {
            return true;
        }
        let x = v.to_number();
        match &mut self.value {
            Value::Matrix(m) => {
                if let Some(i) = idx(k) {
                    m.m[i] = x;
                    if !TWO_D.contains(&i) && x != Matrix::default().m[i] {
                        m.is_2d = false;
                    }
                }
            }
            Value::Point(p) => {
                if let Some(i) = POINT.iter().position(|&s| s == k) {
                    p[i] = x
                }
            }
            Value::Rect(r) => {
                if let Some(i) = RECT.iter().position(|&s| s == k) {
                    r[i] = x
                }
            }
        }
        true
    }
    pub(crate) fn text(&self) -> String {
        match self.value {
            Value::Matrix(m) => m.css_text(),
            Value::Point(_) => "[object DOMPoint]".into(),
            Value::Rect(_) => "[object DOMRect]".into(),
        }
    }
}

fn alloc(rt: &mut JsRuntime, value: Value, readonly: bool) -> JsVal {
    let ty = match (&value, readonly) {
        (Value::Matrix(_), false) => "DOMMatrix",
        (Value::Matrix(_), true) => "DOMMatrixReadOnly",
        (Value::Rect(_), false) => "DOMRect",
        (Value::Rect(_), true) => "DOMRectReadOnly",
        (Value::Point(_), false) => "DOMPoint",
        (Value::Point(_), true) => "DOMPointReadOnly",
    };
    JsVal::Object(rt.alloc_obj(
        prototype(rt, ty),
        ObjectKind::Geometry(Box::new(Geometry { readonly, value })),
    ))
}
pub(crate) fn matrix_obj(rt: &mut JsRuntime, m: Matrix, readonly: bool) -> JsVal {
    alloc(rt, Value::Matrix(m), readonly)
}

pub(crate) fn matrix_value(rt: &JsRuntime, v: &JsVal) -> Option<Matrix> {
    if let JsVal::Object(id) = v
        && let ObjectKind::Geometry(g) = &rt.heap[id.0].kind
        && let Value::Matrix(m) = &g.value
    {
        return Some(*m);
    }
    None
}

pub(crate) fn readonly_rect(rt: &mut JsRuntime, r: [f64; 4]) -> JsVal {
    alloc(rt, Value::Rect(r), true)
}
pub(crate) fn rect(rt: &mut JsRuntime, r: [f64; 4]) -> JsVal {
    alloc(rt, Value::Rect(r), false)
}
pub(crate) fn point(rt: &mut JsRuntime, x: f64, y: f64) -> JsVal {
    alloc(rt, Value::Point([x, y, 0.0, 1.0]), false)
}
fn number(args: &[JsVal], i: usize, fallback: f64) -> f64 {
    args.get(i)
        .filter(|v| !matches!(v, JsVal::Undefined))
        .map(JsVal::to_number)
        .unwrap_or(fallback)
}
fn vector(args: &[JsVal], point: bool) -> [f64; 4] {
    std::array::from_fn(|i| number(args, i, if point && i == 3 { 1. } else { 0. }))
}
fn dict(rt: &mut JsRuntime, v: Option<&JsVal>, point: bool) -> Result<[f64; 4], JsVal> {
    let mut out = vector(&[], point);
    if let Some(value @ JsVal::Object(_)) = v {
        let keys = if point { POINT } else { RECT };
        for (i, k) in keys.into_iter().enumerate() {
            let x = rt.get_prop(value, k)?;
            if !matches!(x, JsVal::Undefined) {
                out[i] = x.to_number();
            }
        }
    }
    Ok(out)
}
fn matrix(rt: &mut JsRuntime, v: Option<&JsVal>) -> Result<Matrix, JsVal> {
    let mut m = Matrix::default();
    let Some(v) = v.filter(|v| !v.is_nullish()) else {
        return Ok(m);
    };
    if let JsVal::Object(o) = v {
        match &rt.heap[o.0].kind {
            ObjectKind::Geometry(g) if matches!(g.value, Value::Matrix(_)) => {
                if let Value::Matrix(value) = g.value {
                    return Ok(value);
                }
            }
            ObjectKind::Array(_) | ObjectKind::TypedArray { .. } => {
                let numbers = rt
                    .iterable_to_vec(v)?
                    .iter()
                    .map(JsVal::to_number)
                    .collect::<Vec<_>>();
                return Matrix::from_slice(&numbers)
                    .ok_or_else(|| rt.throw_str("TypeError: Expected six or sixteen coordinates"));
            }
            _ => {}
        }
        for (i, key) in MATRIX.iter().enumerate() {
            let value = rt.get_prop(v, key)?;
            let present = !matches!(value, JsVal::Undefined);
            if present {
                m.m[i] = value.to_number();
            }
            if let Some(j) = TWO_D.iter().position(|&j| j == i) {
                let alias = rt.get_prop(v, ALIAS[j])?;
                if !matches!(alias, JsVal::Undefined) {
                    let x = alias.to_number();
                    if present && m.m[i] != x && !(m.m[i].is_nan() && x.is_nan()) {
                        return Err(rt.throw_str("TypeError: Conflicting matrix aliases"));
                    }
                    m.m[i] = x;
                }
            } else if m.m[i] != Matrix::default().m[i] {
                m.is_2d = false;
            }
        }
        let dim = rt.get_prop(v, "is2D")?;
        if !matches!(dim, JsVal::Undefined) {
            if !m.is_2d && dim.to_bool() {
                return Err(rt.throw_str("TypeError: Incompatible matrix dimensions"));
            }
            m.is_2d = dim.to_bool();
        }
        return Ok(m);
    }
    let text = rt.val_to_string(v);
    Matrix::parse(&text).ok_or_else(|| throw_dom_exception(rt, 12, "SyntaxError"))
}

#[derive(Clone, Copy)]
enum Op {
    Translate,
    Scale,
    Scale3d,
    Rotate,
    RotateVector,
    Axis,
    SkewX,
    SkewY,
    FlipX,
    FlipY,
    Multiply,
    PreMultiply,
    Invert,
    Set,
}
fn apply(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], op: Op, mutate: bool) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(rt.throw_str("TypeError: Expected DOMMatrix"));
    };
    let (m, readonly) = match &rt.heap[id.0].kind {
        ObjectKind::Geometry(g) => {
            if let Value::Matrix(m) = g.value {
                (m, g.readonly)
            } else {
                return Err(rt.throw_str("TypeError: Expected DOMMatrix"));
            }
        }
        _ => return Err(rt.throw_str("TypeError: Expected DOMMatrix")),
    };
    if mutate && readonly {
        return Err(rt.throw_str("TypeError: Readonly matrix"));
    }
    let n = |i| number(args, i, 0.);
    let out = match op {
        Op::Translate => m * Matrix::translation(n(0), n(1), n(2)),
        Op::Scale | Op::Scale3d => {
            let x = number(args, 0, 1.);
            let (y, z, origin) = if matches!(op, Op::Scale) {
                (number(args, 1, x), number(args, 2, 1.), 3)
            } else {
                (x, x, 1)
            };
            let (a, b, c) = (n(origin), n(origin + 1), n(origin + 2));
            m * Matrix::translation(a, b, c)
                * Matrix::scale(x, y, z)
                * Matrix::translation(-a, -b, -c)
        }
        Op::Rotate => {
            if args.len() < 2 {
                m * Matrix::rotate(0., 0., 1., n(0))
            } else {
                m * Matrix::rotate(0., 0., 1., n(2))
                    * Matrix::rotate(0., 1., 0., n(1))
                    * Matrix::rotate(1., 0., 0., n(0))
            }
        }
        Op::RotateVector => m * Matrix::rotate(0., 0., 1., n(1).atan2(n(0)).to_degrees()),
        Op::Axis => m * Matrix::rotate(n(0), n(1), n(2), n(3)),
        Op::SkewX => m * Matrix::skew(n(0), 0.),
        Op::SkewY => m * Matrix::skew(0., n(0)),
        Op::FlipX => m * Matrix::scale(-1., 1., 1.),
        Op::FlipY => m * Matrix::scale(1., -1., 1.),
        Op::Multiply => m * matrix(rt, args.first())?,
        Op::PreMultiply => matrix(rt, args.first())? * m,
        Op::Invert => m.inverse(),
        Op::Set => matrix(rt, args.first())?,
    };
    if mutate {
        if let ObjectKind::Geometry(g) = &mut rt.heap[id.0].kind {
            g.value = Value::Matrix(out);
        }
        Ok(this)
    } else {
        Ok(alloc(rt, Value::Matrix(out), false))
    }
}

fn typed(rt: &mut JsRuntime, this: JsVal, name: &str) -> ResultVal {
    let m = matrix(rt, Some(&this))?;
    let v = rt.alloc_array(m.m.iter().map(|&x| JsVal::Number(x)).collect());
    if let JsVal::Object(ctor) = rt.get_prop(&JsVal::Object(rt.global_obj), name)? {
        return rt.construct_object(ctor, &[JsVal::Object(v)]);
    }
    Err(rt.throw_str("TypeError: Expected typed array constructor"))
}
const QUAD: [&str; 4] = ["p1", "p2", "p3", "p4"];

fn illegal(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: Illegal invocation")
}
fn matrix_to_json(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(illegal(rt));
    };
    let geom = match &rt.heap[id.0].kind {
        ObjectKind::Geometry(g) if matches!(g.value, Value::Matrix(_)) => g.clone(),
        _ => return Err(illegal(rt)),
    };
    let obj = rt.alloc_plain_obj();
    for k in ALIAS
        .iter()
        .chain(MATRIX.iter())
        .chain(["is2D", "isIdentity"].iter())
    {
        if let Some(v) = geom.get(k) {
            rt.set_prop_raw(obj, k, v);
        }
    }
    Ok(JsVal::Object(obj))
}
fn point_to_json(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(illegal(rt));
    };
    let geom = match &rt.heap[id.0].kind {
        ObjectKind::Geometry(g) if matches!(g.value, Value::Point(_)) => g.clone(),
        _ => return Err(illegal(rt)),
    };
    let obj = rt.alloc_plain_obj();
    for k in POINT {
        if let Some(v) = geom.get(k) {
            rt.set_prop_raw(obj, k, v);
        }
    }
    Ok(JsVal::Object(obj))
}
fn rect_to_json(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let JsVal::Object(id) = this else {
        return Err(illegal(rt));
    };
    let geom = match &rt.heap[id.0].kind {
        ObjectKind::Geometry(g) if matches!(g.value, Value::Rect(_)) => g.clone(),
        _ => return Err(illegal(rt)),
    };
    let obj = rt.alloc_plain_obj();
    for k in ["x", "y", "width", "height", "top", "right", "bottom", "left"] {
        if let Some(v) = geom.get(k) {
            rt.set_prop_raw(obj, k, v);
        }
    }
    Ok(JsVal::Object(obj))
}
pub(crate) fn alloc_quad_shell(rt: &mut JsRuntime) -> ObjId {
    rt.alloc_obj(prototype(rt, "DOMQuad"), ObjectKind::DomQuad)
}
pub(crate) fn init_quad(rt: &mut JsRuntime, quad: ObjId, pts: [ObjId; 4]) {
    for (key, pid) in QUAD.into_iter().zip(pts) {
        let mut slot = crate::value::PropSlot::data(JsVal::Object(pid));
        slot.writable = false;
        slot.configurable = false;
        rt.heap[quad.0].put(key, slot);
    }
}
fn alloc_quad(rt: &mut JsRuntime, points: [[f64; 4]; 4]) -> JsVal {
    let quad = alloc_quad_shell(rt);
    let pts = points.map(|coords| {
        let JsVal::Object(pid) = alloc(rt, Value::Point(coords), false) else {
            unreachable!()
        };
        pid
    });
    init_quad(rt, quad, pts);
    JsVal::Object(quad)
}
pub(crate) fn quad_points(rt: &JsRuntime, this: &JsVal) -> Option<[ObjId; 4]> {
    let JsVal::Object(id) = *this else {
        return None;
    };
    if !matches!(rt.heap[id.0].kind, ObjectKind::DomQuad) {
        return None;
    }
    let mut out = [ObjId::new(0); 4];
    for (i, key) in QUAD.into_iter().enumerate() {
        let JsVal::Object(pid) = rt.heap[id.0].props.get(key)?.value else {
            return None;
        };
        out[i] = pid;
    }
    Some(out)
}
fn nan_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}
fn nan_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}
fn quad_bounds(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(pts) = quad_points(rt, &this) else {
        return Err(illegal(rt));
    };
    let mut coords = [[0.0; 2]; 4];
    for (i, pid) in pts.into_iter().enumerate() {
        let ObjectKind::Geometry(g) = &rt.heap[pid.0].kind else {
            return Err(illegal(rt));
        };
        let Value::Point(p) = g.value else {
            return Err(illegal(rt));
        };
        coords[i] = [p[0], p[1]];
    }
    let left = coords.iter().map(|c| c[0]).reduce(nan_min).unwrap_or(0.);
    let top = coords.iter().map(|c| c[1]).reduce(nan_min).unwrap_or(0.);
    let right = coords.iter().map(|c| c[0]).reduce(nan_max).unwrap_or(0.);
    let bottom = coords.iter().map(|c| c[1]).reduce(nan_max).unwrap_or(0.);
    Ok(rect(rt, [left, top, right - left, bottom - top]))
}
fn quad_to_json(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ResultVal {
    let Some(pts) = quad_points(rt, &this) else {
        return Err(illegal(rt));
    };
    let obj = rt.alloc_plain_obj();
    for (key, pid) in QUAD.into_iter().zip(pts) {
        rt.set_prop_raw(obj, key, JsVal::Object(pid));
    }
    Ok(JsVal::Object(obj))
}
fn interface(
    rt: &mut JsRuntime,
    name: &'static str,
    base: ObjId,
    ctor: crate::value::NativeFn,
) -> (ObjId, ObjId) {
    let p = rt.alloc_obj(Some(base), ObjectKind::Ordinary);
    let f = rt.alloc_native_fn(name, ctor);
    rt.set_prop_raw(f, "prototype", JsVal::Object(p));
    rt.set_hidden(p, "constructor", JsVal::Object(f));
    rt.set_hidden(p, "@@toStringTag", JsVal::str(name));
    rt.set_global(name, JsVal::Object(f));
    rt.dom_interfaces.insert(name, p);
    (f, p)
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let (ro, p) = interface(rt, "DOMMatrixReadOnly", rt.object_proto, |rt, _, args| {
        let m = matrix(rt, args.first())?;
        Ok(alloc(rt, Value::Matrix(m), true))
    });
    let (rw, q) = interface(rt, "DOMMatrix", p, |rt, _, args| {
        let m = matrix(rt, args.first())?;
        Ok(alloc(rt, Value::Matrix(m), false))
    });
    macro_rules! method {
        ($target:expr,$key:literal,$op:ident,$mutate:expr) => {
            rt.set_native_method($target, $key, |rt, t, a| apply(rt, t, a, Op::$op, $mutate))
        };
    }
    method!(p, "translate", Translate, false);
    method!(p, "scale", Scale, false);
    method!(p, "scale3d", Scale3d, false);
    method!(p, "rotate", Rotate, false);
    method!(p, "rotateFromVector", RotateVector, false);
    method!(p, "rotateAxisAngle", Axis, false);
    method!(p, "skewX", SkewX, false);
    method!(p, "skewY", SkewY, false);
    method!(p, "flipX", FlipX, false);
    method!(p, "flipY", FlipY, false);
    method!(p, "multiply", Multiply, false);
    method!(p, "inverse", Invert, false);
    method!(q, "translateSelf", Translate, true);
    method!(q, "scaleSelf", Scale, true);
    method!(q, "scale3dSelf", Scale3d, true);
    method!(q, "rotateSelf", Rotate, true);
    method!(q, "rotateFromVectorSelf", RotateVector, true);
    method!(q, "rotateAxisAngleSelf", Axis, true);
    method!(q, "skewXSelf", SkewX, true);
    method!(q, "skewYSelf", SkewY, true);
    method!(q, "multiplySelf", Multiply, true);
    method!(q, "preMultiplySelf", PreMultiply, true);
    method!(q, "invertSelf", Invert, true);
    method!(q, "setMatrixValue", Set, true);
    for key in ["fromMatrix", "fromFloat32Array", "fromFloat64Array"] {
        rt.set_native_method(rw, key, |rt, _, a| {
            let m = matrix(rt, a.first())?;
            Ok(alloc(rt, Value::Matrix(m), false))
        });
        rt.set_native_method(ro, key, |rt, _, a| {
            let m = matrix(rt, a.first())?;
            Ok(alloc(rt, Value::Matrix(m), true))
        });
    }
    rt.set_native_method(p, "transformPoint", |rt, t, a| {
        let m = matrix(rt, Some(&t))?;
        let pos = dict(rt, a.first(), true)?;
        Ok(alloc(rt, Value::Point(m.point(pos)), false))
    });
    rt.set_native_method(p, "toFloat32Array", |rt, t, _| typed(rt, t, "Float32Array"));
    rt.set_native_method(p, "toFloat64Array", |rt, t, _| typed(rt, t, "Float64Array"));
    rt.set_native_method(p, "toString", |rt, t, _| {
        let m = matrix(rt, Some(&t))?;
        if m.m.iter().any(|x| !x.is_finite()) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        Ok(JsVal::str(m.css_text()))
    });
    rt.set_native_method(p, "toJSON", matrix_to_json);
    crate::web_apis::idl::finish(
        rt,
        "DOMMatrixReadOnly",
        None,
        0,
        "fromFloat32Array fromFloat64Array",
        "",
    );
    crate::web_apis::idl::finish(
        rt,
        "DOMMatrix",
        Some("DOMMatrixReadOnly"),
        0,
        "fromFloat32Array fromFloat64Array",
        "",
    );
    let (ro, p) = interface(rt, "DOMPointReadOnly", rt.object_proto, |rt, _, a| {
        Ok(alloc(rt, Value::Point(vector(a, true)), true))
    });
    let (rw, _) = interface(rt, "DOMPoint", p, |rt, _, a| {
        Ok(alloc(rt, Value::Point(vector(a, true)), false))
    });
    rt.set_native_method(ro, "fromPoint", |rt, _, a| {
        let v = dict(rt, a.first(), true)?;
        Ok(alloc(rt, Value::Point(v), true))
    });
    rt.set_native_method(rw, "fromPoint", |rt, _, a| {
        let v = dict(rt, a.first(), true)?;
        Ok(alloc(rt, Value::Point(v), false))
    });
    rt.set_native_method(p, "matrixTransform", |rt, t, a| {
        let m = matrix(rt, a.first())?;
        let pos = dict(rt, Some(&t), true)?;
        Ok(alloc(rt, Value::Point(m.point(pos)), false))
    });
    rt.set_native_method(p, "toJSON", point_to_json);
    crate::web_apis::idl::finish(rt, "DOMPointReadOnly", None, 0, "", "");
    crate::web_apis::idl::finish(rt, "DOMPoint", Some("DOMPointReadOnly"), 0, "", "");
    let (ro, p) = interface(rt, "DOMRectReadOnly", rt.object_proto, |rt, _, a| {
        Ok(alloc(rt, Value::Rect(vector(a, false)), true))
    });
    let (rw, _) = interface(rt, "DOMRect", p, |rt, _, a| Ok(rect(rt, vector(a, false))));
    rt.set_native_method(ro, "fromRect", |rt, _, a| {
        let v = dict(rt, a.first(), false)?;
        Ok(alloc(rt, Value::Rect(v), true))
    });
    rt.set_native_method(rw, "fromRect", |rt, _, a| {
        let v = dict(rt, a.first(), false)?;
        Ok(rect(rt, v))
    });
    rt.set_native_method(p, "toJSON", rect_to_json);
    crate::web_apis::idl::finish(rt, "DOMRectReadOnly", None, 0, "", "");
    crate::web_apis::idl::finish(rt, "DOMRect", Some("DOMRectReadOnly"), 0, "", "");
    let (ctor, p) = interface(rt, "DOMQuad", rt.object_proto, |rt, this, a| {
        if !matches!(this, JsVal::Object(id) if id != rt.global_obj) {
            return Err(rt.throw_str("TypeError: DOMQuad requires new"));
        }
        let mut pts = [[0., 0., 0., 1.]; 4];
        for (i, slot) in pts.iter_mut().enumerate() {
            *slot = dict(rt, a.get(i), true)?;
        }
        Ok(alloc_quad(rt, pts))
    });
    rt.set_native_method(ctor, "fromRect", |rt, _, a| {
        let [x, y, w, h] = dict(rt, a.first(), false)?;
        Ok(alloc_quad(
            rt,
            [
                [x, y, 0., 1.],
                [x + w, y, 0., 1.],
                [x + w, y + h, 0., 1.],
                [x, y + h, 0., 1.],
            ],
        ))
    });
    rt.set_native_method(ctor, "fromQuad", |rt, _, a| {
        let mut pts = [[0., 0., 0., 1.]; 4];
        if let Some(val @ JsVal::Object(_)) = a.first() {
            for (i, key) in QUAD.into_iter().enumerate() {
                let prop = rt.get_prop(val, key)?;
                if !prop.is_nullish() {
                    pts[i] = dict(rt, Some(&prop), true)?;
                }
            }
        }
        Ok(alloc_quad(rt, pts))
    });
    macro_rules! quad_getter {
        ($proto:expr, $($idx:literal => $key:literal),+) => {$({
            let getter = rt.alloc_native_fn(concat!("get ", $key), |rt, this, _| {
                let Some(pts) = quad_points(rt, &this) else {
                    return Err(illegal(rt));
                };
                Ok(JsVal::Object(pts[$idx]))
            });
            rt.heap[getter.0].constructible = false;
            rt.heap[$proto.0].accessor($key, getter, true, true);
        })+};
    }
    quad_getter!(p, 0 => "p1", 1 => "p2", 2 => "p3", 3 => "p4");
    rt.set_native_method(p, "getBounds", quad_bounds);
    rt.set_native_method(p, "toJSON", quad_to_json);
    crate::web_apis::idl::finish(rt, "DOMQuad", None, 0, "", "");
}
