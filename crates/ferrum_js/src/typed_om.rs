//! CSS Typed OM Level 1 and custom property registration (`CSS.registerProperty`).
//! Values are immutable snapshots backed by `ObjectKind::StyleValue`; style maps
//! read/write the element's live inline style or read the computed cascade.
use crate::value::{JsVal, NativeFn, ObjId, ObjectKind};
use crate::{JsRuntime, declarations, element_maps, web_apis};
use ferrum_css::matrix::Matrix;
use ferrum_html::{NodeId, RegisteredProperty};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub enum MathKind {
    Sum,
    Product,
    Min,
    Max,
    Negate,
    Invert,
}

impl MathKind {
    fn operator(&self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::Product => "product",
            Self::Min => "min",
            Self::Max => "max",
            Self::Negate => "negate",
            Self::Invert => "invert",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UnparsedItem {
    Str(String),
    Var {
        variable: String,
        fallback: Option<Vec<UnparsedItem>>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum StyleValue {
    Plain(String),
    Keyword(String),
    Unit { value: f64, unit: String },
    Math { kind: MathKind, values: Vec<StyleValue> },
    Variable { variable: String, fallback: Option<Vec<UnparsedItem>> },
    Unparsed(Vec<UnparsedItem>),
    Image(String),
    Position { x: Box<StyleValue>, y: Box<StyleValue> },
    TransformList(Vec<StyleValue>),
    Translate { x: Box<StyleValue>, y: Box<StyleValue>, z: Box<StyleValue> },
    Rotate { x: Box<StyleValue>, y: Box<StyleValue>, z: Box<StyleValue>, angle: Box<StyleValue> },
    Scale { x: Box<StyleValue>, y: Box<StyleValue>, z: Box<StyleValue> },
    Skew { ax: Box<StyleValue>, ay: Box<StyleValue> },
    Perspective { length: Box<StyleValue> },
    Matrix { m: [f64; 16], is_2d: bool },
}

const LENGTH_UNITS: &[&str] = &[
    "px", "cm", "mm", "q", "in", "pt", "pc", "em", "rem", "ex", "ch", "cap", "rch", "rcap", "rex",
    "ric", "ic", "lh", "rlh", "vw", "vh", "vmin", "vmax", "vb", "vi", "svw", "svh", "svmin",
    "svmax", "svb", "svi", "lvw", "lvh", "lvmin", "lvmax", "lvb", "lvi", "dvw", "dvh", "dvmin",
    "dvmax", "dvb", "dvi", "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax",
];

fn is_length_unit(u: &str) -> bool {
    LENGTH_UNITS.contains(&u)
}

fn is_angle_unit(u: &str) -> bool {
    matches!(u, "deg" | "grad" | "rad" | "turn")
}

const ALL_UNITS: &[&str] = &[
    "px", "cm", "mm", "q", "in", "pt", "pc", "em", "rem", "ex", "ch", "cap", "rch", "rcap", "rex",
    "ric", "ic", "lh", "rlh", "vw", "vh", "vmin", "vmax", "vb", "vi", "svw", "svh", "svmin",
    "svmax", "svb", "svi", "lvw", "lvh", "lvmin", "lvmax", "lvb", "lvi", "dvw", "dvh", "dvmin",
    "dvmax", "dvb", "dvi", "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "deg", "grad", "rad",
    "turn", "s", "ms", "hz", "khz", "dpi", "dpcm", "dppx", "fr", "percent", "number",
];

fn canonical_unit(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let unit = if lower == "%" { "percent" } else { lower.as_str() };
    ALL_UNITS.contains(&unit).then(|| unit.to_owned())
}

fn unit_value(value: f64, unit: &str) -> StyleValue {
    StyleValue::Unit { value, unit: unit.to_owned() }
}

fn unit_factor(unit: &str) -> Option<(&'static str, f64)> {
    Some(match unit {
        "number" => ("number", 1.0),
        "percent" => ("percent", 1.0),
        "px" => ("length", 1.0),
        "in" => ("length", 96.0),
        "cm" => ("length", 96.0 / 2.54),
        "mm" => ("length", 96.0 / 25.4),
        "q" => ("length", 96.0 / 101.6),
        "pt" => ("length", 96.0 / 72.0),
        "pc" => ("length", 16.0),
        "deg" => ("angle", 1.0),
        "grad" => ("angle", 0.9),
        "rad" => ("angle", 180.0 / std::f64::consts::PI),
        "turn" => ("angle", 360.0),
        "s" => ("time", 1.0),
        "ms" => ("time", 0.001),
        "hz" => ("frequency", 1.0),
        "khz" => ("frequency", 1000.0),
        "dppx" => ("resolution", 1.0),
        "dpi" => ("resolution", 1.0 / 96.0),
        "dpcm" => ("resolution", 2.54 / 96.0),
        "fr" => ("flex", 1.0),
        _ => return None,
    })
}

fn unit_group(unit: &str) -> Option<&'static str> {
    if is_length_unit(unit) {
        return Some("length");
    }
    unit_factor(unit).map(|(g, _)| g)
}

fn convert_unit(value: f64, from: &str, to: &str) -> Option<f64> {
    if from == to {
        return Some(value);
    }
    let (fg, ff) = unit_factor(from)?;
    let (tg, tf) = unit_factor(to)?;
    (fg == tg).then(|| value * ff / tf)
}

fn resolve_length_px(value: f64, unit: &str) -> Option<f64> {
    let (group, factor) = unit_factor(unit)?;
    (group == "length").then_some(value * factor)
}

fn format_number(value: f64) -> String {
    crate::vm::format_js_number(value)
}

fn serialize_keyword(keyword: &str) -> String {
    ferrum_css::values::serialize_css_ident(keyword)
}

fn serialize_math_operand(value: &StyleValue) -> String {
    match value {
        StyleValue::Math { kind, values } => match kind {
            MathKind::Sum | MathKind::Product | MathKind::Negate | MathKind::Invert => {
                format!("({})", math_expr(kind, values))
            }
            _ => serialize(value),
        },
        _ => serialize(value),
    }
}

fn math_expr(kind: &MathKind, values: &[StyleValue]) -> String {
    match kind {
        MathKind::Sum => {
            let mut out = String::new();
            for (i, value) in values.iter().enumerate() {
                if let StyleValue::Math { kind: MathKind::Negate, values: inner } = value
                    && inner.len() == 1
                {
                    let text = serialize_math_operand(&inner[0]);
                    if i == 0 {
                        out.push('-');
                        out.push_str(&text);
                    } else {
                        out.push_str(" - ");
                        out.push_str(&text);
                    }
                } else {
                    let text = serialize_math_operand(value);
                    if i > 0 {
                        out.push_str(" + ");
                    }
                    out.push_str(&text);
                }
            }
            out
        }
        MathKind::Product => {
            let mut out = String::new();
            for (i, value) in values.iter().enumerate() {
                if let StyleValue::Math { kind: MathKind::Invert, values: inner } = value
                    && inner.len() == 1
                {
                    if i == 0 {
                        out.push_str("1 / ");
                    } else {
                        out.push_str(" / ");
                    }
                    out.push_str(&serialize_math_operand(&inner[0]));
                } else {
                    if i > 0 {
                        out.push_str(" * ");
                    }
                    out.push_str(&serialize_math_operand(value));
                }
            }
            out
        }
        MathKind::Min => format!(
            "min({})",
            values.iter().map(serialize).collect::<Vec<_>>().join(", ")
        ),
        MathKind::Max => format!(
            "max({})",
            values.iter().map(serialize).collect::<Vec<_>>().join(", ")
        ),
        MathKind::Negate => values
            .first()
            .map(|v| format!("-{}", serialize_math_operand(v)))
            .unwrap_or_else(|| "-1".to_owned()),
        MathKind::Invert => values
            .first()
            .map(|v| format!("1 / {}", serialize_math_operand(v)))
            .unwrap_or_else(|| "1".to_owned()),
    }
}

fn unparsed_item_text(item: &UnparsedItem) -> String {
    match item {
        UnparsedItem::Str(s) => s.clone(),
        UnparsedItem::Var { variable, fallback } => {
            let fallback = fallback
                .as_ref()
                .map(|items| unparsed_items_text(items))
                .map(|text| format!(",{text}"))
                .unwrap_or_default();
            format!("var({variable}{fallback})")
        }
    }
}

fn unparsed_items_text(items: &[UnparsedItem]) -> String {
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        let text = unparsed_item_text(item);
        if i > 0
            && !out.is_empty()
            && !text.is_empty()
            && !out.ends_with(char::is_whitespace)
            && !text.starts_with(char::is_whitespace)
        {
            out.push_str("/**/");
        }
        out.push_str(&text);
    }
    out
}

fn serialize(value: &StyleValue) -> String {
    match value {
        StyleValue::Plain(s) => s.clone(),
        StyleValue::Keyword(k) => serialize_keyword(k),
        StyleValue::Unit { value, unit } => {
            let num = format_number(*value);
            if unit == "number" {
                num
            } else if unit == "percent" {
                format!("{num}%")
            } else {
                format!("{num}{unit}")
            }
        }
        StyleValue::Math { kind, values } => match kind {
            MathKind::Min | MathKind::Max => math_expr(kind, values),
            _ => format!("calc({})", math_expr(kind, values)),
        },
        StyleValue::Variable { variable, fallback } => unparsed_item_text(&UnparsedItem::Var {
            variable: variable.clone(),
            fallback: fallback.clone(),
        }),
        StyleValue::Unparsed(items) => unparsed_items_text(items),
        StyleValue::Image(url) => url.clone(),
        StyleValue::Position { x, y } => format!("{} {}", serialize(x), serialize(y)),
        StyleValue::TransformList(items) => items
            .iter()
            .map(serialize)
            .collect::<Vec<_>>()
            .join(" "),
        StyleValue::Translate { x, y, z } => {
            if is_zero_value(z) {
                format!("translate({}, {})", serialize(x), serialize(y))
            } else {
                format!(
                    "translate3d({}, {}, {})",
                    serialize(x),
                    serialize(y),
                    serialize(z)
                )
            }
        }
        StyleValue::Rotate { x, y, z, angle } => {
            let default_axis = is_number_value(x, 0.0) && is_number_value(y, 0.0) && is_number_value(z, 1.0);
            if default_axis {
                format!("rotate({})", serialize(angle))
            } else {
                format!(
                    "rotate3d({}, {}, {}, {})",
                    serialize(x),
                    serialize(y),
                    serialize(z),
                    serialize(angle)
                )
            }
        }
        StyleValue::Scale { x, y, z } => {
            if is_number_value(z, 1.0) {
                format!("scale({}, {})", serialize(x), serialize(y))
            } else {
                format!("scale3d({}, {}, {})", serialize(x), serialize(y), serialize(z))
            }
        }
        StyleValue::Skew { ax, ay } => format!("skew({}, {})", serialize(ax), serialize(ay)),
        StyleValue::Perspective { length } => format!("perspective({})", serialize(length)),
        StyleValue::Matrix { m, is_2d } => {
            let matrix = Matrix { m: *m, is_2d: *is_2d };
            matrix.css_text()
        }
    }
}

fn is_zero_value(value: &StyleValue) -> bool {
    matches!(value, StyleValue::Unit { value, .. } if *value == 0.0)
}

fn is_number_value(value: &StyleValue, expected: f64) -> bool {
    matches!(value, StyleValue::Unit { value, unit } if unit == "number" && *value == expected)
}

fn proto_name(value: &StyleValue) -> &'static str {
    match value {
        StyleValue::Plain(_) => "CSSStyleValue",
        StyleValue::Keyword(_) => "CSSKeywordValue",
        StyleValue::Unit { .. } => "CSSUnitValue",
        StyleValue::Math { kind, .. } => match kind {
            MathKind::Sum => "CSSMathSum",
            MathKind::Product => "CSSMathProduct",
            MathKind::Min => "CSSMathMin",
            MathKind::Max => "CSSMathMax",
            MathKind::Negate => "CSSMathNegate",
            MathKind::Invert => "CSSMathInvert",
        },
        StyleValue::Variable { .. } => "CSSVariableReferenceValue",
        StyleValue::Unparsed(_) => "CSSUnparsedValue",
        StyleValue::Image(_) => "CSSImageValue",
        StyleValue::Position { .. } => "CSSPositionValue",
        StyleValue::TransformList(_) => "CSSTransformValue",
        StyleValue::Translate { .. } => "CSSTranslate",
        StyleValue::Rotate { .. } => "CSSRotate",
        StyleValue::Scale { .. } => "CSSScale",
        StyleValue::Skew { .. } => "CSSSkew",
        StyleValue::Perspective { .. } => "CSSPerspective",
        StyleValue::Matrix { .. } => "CSSMatrixComponent",
    }
}

fn to_js(rt: &mut JsRuntime, value: StyleValue) -> JsVal {
    if let StyleValue::TransformList(items) = value {
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            if let JsVal::Object(cid) = to_js(rt, item) {
                ids.push(cid);
            }
        }
        let proto = rt
            .dom_interfaces
            .get("CSSTransformValue")
            .copied()
            .unwrap_or(rt.object_proto);
        return JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::TransformValue(ids)));
    }
    let proto = rt
        .dom_interfaces
        .get(proto_name(&value))
        .copied()
        .unwrap_or(rt.object_proto);
    JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::StyleValue(Box::new(value))))
}

pub(crate) fn transform_component_id(
    rt: &mut JsRuntime,
    value: &JsVal,
    err: &'static str,
) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = value
        && let ObjectKind::StyleValue(sv) = &rt.heap[id.0].kind
        && transform_component_kind(sv)
    {
        return Ok(*id);
    }
    Err(rt.throw_str(err))
}

fn component_slot_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "x" => "%css_x%",
        "y" => "%css_y%",
        "z" => "%css_z%",
        "angle" => "%css_angle%",
        "ax" => "%css_ax%",
        "ay" => "%css_ay%",
        "length" => "%css_length%",
        _ => return None,
    })
}

fn bind_component_slot(rt: &mut JsRuntime, obj: ObjId, key: &str, num_id: ObjId) {
    if let Some(hkey) = component_slot_key(key) {
        rt.set_hidden(obj, hkey, JsVal::Object(num_id));
    }
}

fn slot_style_value(rt: &JsRuntime, id: ObjId, key: &str, fallback: &StyleValue) -> StyleValue {
    if let Some(hkey) = component_slot_key(key)
        && let Some(JsVal::Object(num_id)) = rt.get_hidden(id, hkey)
        && let ObjectKind::StyleValue(sv) = &rt.heap[num_id.0].kind
        && is_numeric(sv)
    {
        return (**sv).clone();
    }
    fallback.clone()
}

fn live_component_value(rt: &JsRuntime, id: ObjId, base: &StyleValue) -> StyleValue {
    match base {
        StyleValue::Translate { x, y, z } => StyleValue::Translate {
            x: Box::new(slot_style_value(rt, id, "x", x)),
            y: Box::new(slot_style_value(rt, id, "y", y)),
            z: Box::new(slot_style_value(rt, id, "z", z)),
        },
        StyleValue::Rotate { x, y, z, angle } => StyleValue::Rotate {
            x: Box::new(slot_style_value(rt, id, "x", x)),
            y: Box::new(slot_style_value(rt, id, "y", y)),
            z: Box::new(slot_style_value(rt, id, "z", z)),
            angle: Box::new(slot_style_value(rt, id, "angle", angle)),
        },
        StyleValue::Scale { x, y, z } => StyleValue::Scale {
            x: Box::new(slot_style_value(rt, id, "x", x)),
            y: Box::new(slot_style_value(rt, id, "y", y)),
            z: Box::new(slot_style_value(rt, id, "z", z)),
        },
        StyleValue::Skew { ax, ay } => StyleValue::Skew {
            ax: Box::new(slot_style_value(rt, id, "ax", ax)),
            ay: Box::new(slot_style_value(rt, id, "ay", ay)),
        },
        StyleValue::Perspective { length } => StyleValue::Perspective {
            length: Box::new(slot_style_value(rt, id, "length", length)),
        },
        _ => base.clone(),
    }
}

fn alloc_numeric_obj(rt: &mut JsRuntime, value: StyleValue) -> (ObjId, StyleValue) {
    let proto = rt
        .dom_interfaces
        .get(proto_name(&value))
        .copied()
        .unwrap_or(rt.object_proto);
    let id = rt.alloc_obj(Some(proto), ObjectKind::StyleValue(Box::new(value.clone())));
    (id, value)
}

fn ensure_numeric_obj(
    rt: &mut JsRuntime,
    arg: Option<&JsVal>,
    default: StyleValue,
    strict: bool,
) -> Result<(ObjId, StyleValue), JsVal> {
    match arg {
        None | Some(JsVal::Undefined) => Ok(alloc_numeric_obj(rt, default)),
        Some(value) => {
            if let JsVal::Object(id) = value
                && let Some(sv) = value_clone(rt, value)
                && is_numeric(&sv)
            {
                return Ok((*id, sv));
            }
            if let Some(sv) = value_clone(rt, value) {
                if !is_numeric(&sv) {
                    return Err(rt.throw_str("TypeError: CSSNumericValue required"));
                }
            }
            if strict {
                return Err(rt.throw_str("TypeError: CSSNumericValue required"));
            }
            let n = rt.number_checked(value)?;
            if !n.is_finite() {
                return Err(rt.throw_str("TypeError: The provided double value is non-finite."));
            }
            Ok(alloc_numeric_obj(rt, unit_value(n, "number")))
        }
    }
}

fn value_clone(rt: &JsRuntime, this: &JsVal) -> Option<StyleValue> {
    let JsVal::Object(id) = this else {
        return None;
    };
    match &rt.heap[id.0].kind {
        ObjectKind::StyleValue(value) => Some(live_component_value(rt, *id, value)),
        ObjectKind::TransformValue(ids) => {
            let mut items = Vec::with_capacity(ids.len());
            for &cid in ids {
                if let ObjectKind::StyleValue(v) = &rt.heap[cid.0].kind {
                    items.push(live_component_value(rt, cid, v));
                }
            }
            Some(StyleValue::TransformList(items))
        }
        _ => None,
    }
}

fn take_value(rt: &mut JsRuntime, this: &JsVal) -> Result<StyleValue, JsVal> {
    value_clone(rt, this).ok_or_else(|| rt.throw_str("TypeError: Illegal invocation"))
}

fn set_value_slot(rt: &mut JsRuntime, this: &JsVal, next: StyleValue) -> Result<(), JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::StyleValue(slot) = &mut rt.heap[id.0].kind
    {
        **slot = next;
        return Ok(());
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn is_numeric(value: &StyleValue) -> bool {
    matches!(value, StyleValue::Unit { .. } | StyleValue::Math { .. })
}

fn numeric_from_js(rt: &mut JsRuntime, value: &JsVal) -> Result<StyleValue, JsVal> {
    if let Some(v) = value_clone(rt, value) {
        if is_numeric(&v) {
            return Ok(v);
        }
        return Err(rt.throw_str("TypeError: CSSNumericValue required"));
    }
    let n = rt.number_checked(value)?;
    if !n.is_finite() {
        return Err(rt.throw_str("TypeError: The provided double value is non-finite."));
    }
    Ok(unit_value(n, "number"))
}

fn strict_numeric_from_js(rt: &mut JsRuntime, value: &JsVal) -> Result<StyleValue, JsVal> {
    if let Some(v) = value_clone(rt, value)
        && is_numeric(&v)
    {
        return Ok(v);
    }
    Err(rt.throw_str("TypeError: CSSNumericValue required"))
}

fn require_new(rt: &mut JsRuntime, what: &str) -> Result<(), JsVal> {
    if rt.active_calls.last().is_some_and(|call| call.is_constructor) {
        Ok(())
    } else {
        Err(rt.throw_str(format!(
            "TypeError: Failed to construct '{what}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
        )))
    }
}

fn dom_error(rt: &mut JsRuntime, name: &str, message: &str) -> JsVal {
    crate::errors::dom(rt, name, message, None)
}

// ---------------------------------------------------------------------------
// Numeric values and parsing
// ---------------------------------------------------------------------------

fn split_number_unit(raw: &str) -> Option<(f64, String)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    let digit_start = i;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if i == digit_start {
        return None;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let save = i;
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let number: f64 = s[..i].parse().ok()?;
    if !number.is_finite() {
        return None;
    }
    let unit_raw = &s[i..];
    if unit_raw.is_empty() {
        return Some((number, "number".to_owned()));
    }
    let unit = canonical_unit(unit_raw)?;
    Some((number, unit))
}

fn single_ident(text: &str) -> Option<&str> {
    let t = text.trim();
    let mut chars = t.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '-' || first == '_') {
        return None;
    }
    if chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        Some(t)
    } else {
        None
    }
}

fn math_add_value(a: &StyleValue, b: &StyleValue) -> StyleValue {
    if let (StyleValue::Unit { value: x, unit: ux }, StyleValue::Unit { value: y, unit: uy }) =
        (a, b)
        && ux == uy
    {
        return unit_value(x + y, ux);
    }
    StyleValue::Math { kind: MathKind::Sum, values: vec![a.clone(), b.clone()] }
}

fn math_sub_value(a: &StyleValue, b: &StyleValue) -> StyleValue {
    if let (StyleValue::Unit { value: x, unit: ux }, StyleValue::Unit { value: y, unit: uy }) =
        (a, b)
        && ux == uy
    {
        return unit_value(x - y, ux);
    }
    StyleValue::Math {
        kind: MathKind::Sum,
        values: vec![
            a.clone(),
            StyleValue::Math { kind: MathKind::Negate, values: vec![b.clone()] },
        ],
    }
}

fn math_mul_value(a: &StyleValue, b: &StyleValue) -> StyleValue {
    if let (StyleValue::Unit { value: x, unit: ux }, StyleValue::Unit { value: y, unit: uy }) =
        (a, b)
    {
        if uy == "number" {
            return unit_value(x * y, ux);
        }
        if ux == "number" {
            return unit_value(x * y, uy);
        }
        if ux == "number" && uy == "number" {
            return unit_value(x * y, "number");
        }
    }
    StyleValue::Math { kind: MathKind::Product, values: vec![a.clone(), b.clone()] }
}

fn math_div_value(a: &StyleValue, b: &StyleValue) -> StyleValue {
    if let (StyleValue::Unit { value: x, unit: ux }, StyleValue::Unit { value: y, unit: uy }) =
        (a, b)
    {
        if uy == "number" {
            return unit_value(x / y, ux);
        }
        if ux == "number" && uy == "number" {
            return unit_value(x / y, "number");
        }
    }
    StyleValue::Math {
        kind: MathKind::Product,
        values: vec![
            a.clone(),
            StyleValue::Math { kind: MathKind::Invert, values: vec![b.clone()] },
        ],
    }
}

fn math_minmax_value(kind: MathKind, values: Vec<StyleValue>) -> StyleValue {
    if let Some(StyleValue::Unit { unit, .. }) = values.first()
        && values.iter().all(
            |v| matches!(v, StyleValue::Unit { unit: u, .. } if u == unit),
        )
    {
        let mut best = None;
        for value in &values {
            if let StyleValue::Unit { value: n, .. } = value {
                let put = match best {
                    None => true,
                    Some(prev) => match kind {
                        MathKind::Min => *n < prev,
                        _ => *n > prev,
                    },
                };
                if put {
                    best = Some(*n);
                }
            }
        }
        if let Some(n) = best {
            return unit_value(n, unit);
        }
    }
    StyleValue::Math { kind, values }
}

/// Recursive parser for `<number>`, `<dimension>`, `<percentage>` and `calc()`/
/// `min()`/`max()`/`clamp()` expressions.
fn parse_numeric_string(text: &str) -> Option<StyleValue> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let value = parse_num_primary(s, bytes, &mut i)?;
    skip_num_ws(s, &mut i);
    (i == s.len()).then_some(value)
}

fn skip_num_ws(s: &str, i: &mut usize) {
    let bytes = s.as_bytes();
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn parse_num_sum(s: &str, b: &[u8], i: &mut usize) -> Option<StyleValue> {
    let mut left = parse_num_product(s, b, i)?;
    loop {
        skip_num_ws(s, i);
        if *i >= b.len() {
            break;
        }
        if b[*i] != b'+' && b[*i] != b'-' {
            break;
        }
        // A sign followed immediately by a digit at the very start was handled
        // by the primary parser; inside an expression it is a binary operator.
        let op = b[*i];
        *i += 1;
        skip_num_ws(s, i);
        let right = parse_num_product(s, b, i)?;
        left = if op == b'+' {
            math_add_value(&left, &right)
        } else {
            math_sub_value(&left, &right)
        };
    }
    Some(left)
}

fn parse_num_product(s: &str, b: &[u8], i: &mut usize) -> Option<StyleValue> {
    let mut left = parse_num_primary(s, b, i)?;
    loop {
        skip_num_ws(s, i);
        if *i >= b.len() || (b[*i] != b'*' && b[*i] != b'/') {
            break;
        }
        let op = b[*i];
        *i += 1;
        skip_num_ws(s, i);
        let right = parse_num_primary(s, b, i)?;
        left = if op == b'*' {
            math_mul_value(&left, &right)
        } else {
            math_div_value(&left, &right)
        };
    }
    Some(left)
}

fn parse_num_primary(s: &str, b: &[u8], i: &mut usize) -> Option<StyleValue> {
    skip_num_ws(s, i);
    if *i >= b.len() {
        return None;
    }
    if b[*i] == b'(' {
        *i += 1;
        let value = parse_num_sum(s, b, i)?;
        skip_num_ws(s, i);
        if b.get(*i) != Some(&b')') {
            return None;
        }
        *i += 1;
        return Some(value);
    }
    if b[*i].is_ascii_alphabetic() {
        let start = *i;
        while *i < b.len()
            && (b[*i].is_ascii_alphanumeric() || b[*i] == b'-' || b[*i] == b'_')
        {
            *i += 1;
        }
        // Keep the full function name (e.g. translate3d) before checking '('.
        let name = s[start..*i].to_ascii_lowercase();
        skip_num_ws(s, i);
        if b.get(*i) != Some(&b'(') {
            return None;
        }
        *i += 1;
        let close = matching_paren(s, *i - 1)?;
        let inner = &s[*i..close];
        *i = close + 1;
        return match name.as_str() {
            "calc" => {
                let mut j = 0usize;
                let ib = inner.as_bytes();
                let value = parse_num_sum(inner, ib, &mut j)?;
                skip_num_ws(inner, &mut j);
                if j != inner.len() {
                    return None;
                }
                if matches!(&value, StyleValue::Unit { .. }) {
                    Some(StyleValue::Math {
                        kind: MathKind::Sum,
                        values: vec![value],
                    })
                } else {
                    Some(value)
                }
            }
            "min" | "max" => {
                let mut args = Vec::new();
                for part in ferrum_css::values::split_top_level_commas(inner) {
                    let value = parse_numeric_string(part)?;
                    args.push(value);
                }
                if args.is_empty() {
                    return None;
                }
                let kind = if name == "min" { MathKind::Min } else { MathKind::Max };
                Some(math_minmax_value(kind, args))
            }
            "clamp" => {
                let parts = ferrum_css::values::split_top_level_commas(inner);
                if parts.len() != 3 {
                    return None;
                }
                let lo = parse_numeric_string(parts[0])?;
                let mid = parse_numeric_string(parts[1])?;
                let hi = parse_numeric_string(parts[2])?;
                if let (
                    StyleValue::Unit { unit, .. },
                    StyleValue::Unit { unit: um, .. },
                    StyleValue::Unit { unit: uh, .. },
                ) = (&lo, &mid, &hi)
                    && unit == um
                    && um == uh
                {
                    let val = |v: &StyleValue| match v {
                        StyleValue::Unit { value, .. } => *value,
                        _ => 0.0,
                    };
                    let (a, b, c) = (val(&lo), val(&mid), val(&hi));
                    return Some(unit_value(a.max(b.min(c)), unit));
                }
                Some(math_minmax_value(
                    MathKind::Max,
                    vec![lo, math_minmax_value(MathKind::Min, vec![mid, hi])],
                ))
            }
            _ => None,
        };
    }
    parse_num_token(s, b, i)
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_num_token(s: &str, b: &[u8], i: &mut usize) -> Option<StyleValue> {
    let start = *i;
    if *i < b.len() && (b[*i] == b'+' || b[*i] == b'-') {
        *i += 1;
    }
    let digits = *i;
    while *i < b.len() && b[*i].is_ascii_digit() {
        *i += 1;
    }
    if *i < b.len() && b[*i] == b'.' {
        *i += 1;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
    }
    if *i == digits {
        *i = start;
        return None;
    }
    if *i < b.len() && (b[*i] == b'e' || b[*i] == b'E') {
        let save = *i;
        *i += 1;
        if *i < b.len() && (b[*i] == b'+' || b[*i] == b'-') {
            *i += 1;
        }
        let exp_start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == exp_start {
            *i = save;
        }
    }
    let number: f64 = s[start..*i].parse().ok()?;
    if !number.is_finite() {
        return None;
    }
    let unit_start = *i;
    while *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == b'%') {
        *i += 1;
    }
    if *i == unit_start {
        return Some(unit_value(number, "number"));
    }
    let unit = canonical_unit(&s[unit_start..*i])?;
    Some(unit_value(number, &unit))
}

// ---------------------------------------------------------------------------
// Transform parsing and matrices
// ---------------------------------------------------------------------------

fn parse_transform_length(tok: &str) -> Option<StyleValue> {
    let s = tok.trim();
    if s == "0" {
        return Some(unit_value(0.0, "px"));
    }
    let (value, unit) = split_number_unit(s)?;
    if unit == "percent" || is_length_unit(&unit) {
        Some(unit_value(value, &unit))
    } else {
        None
    }
}

fn parse_transform_number(tok: &str) -> Option<StyleValue> {
    let (value, unit) = split_number_unit(tok)?;
    if unit == "number" || unit == "percent" {
        Some(unit_value(value, &unit))
    } else {
        None
    }
}

fn parse_transform_angle(tok: &str) -> Option<StyleValue> {
    let s = tok.trim();
    if s == "0" {
        return Some(unit_value(0.0, "deg"));
    }
    let (value, unit) = split_number_unit(s)?;
    if is_angle_unit(&unit) {
        Some(unit_value(value, &unit))
    } else {
        None
    }
}

fn parse_matrix_args(args: &[&str], expected: usize) -> Option<StyleValue> {
    if args.len() != expected {
        return None;
    }
    let mut numbers = Vec::with_capacity(expected);
    for arg in args {
        let (value, unit) = split_number_unit(arg)?;
        if unit != "number" {
            return None;
        }
        numbers.push(value);
    }
    let matrix = Matrix::from_slice(&numbers)?;
    Some(StyleValue::Matrix { m: matrix.m, is_2d: matrix.is_2d })
}

fn transform_component(name: &str, args: &[&str]) -> Option<StyleValue> {
    let args_len = args.len();
    let arg = |i: usize| args.get(i).copied().unwrap_or("");
    Some(match name {
        "translate" if args_len == 1 || args_len == 2 => StyleValue::Translate {
            x: Box::new(parse_transform_length(arg(0))?),
            y: Box::new(if args_len == 2 { parse_transform_length(arg(1))? } else { unit_value(0.0, "px") }),
            z: Box::new(unit_value(0.0, "px")),
        },
        "translatex" if args_len == 1 => StyleValue::Translate {
            x: Box::new(parse_transform_length(arg(0))?),
            y: Box::new(unit_value(0.0, "px")),
            z: Box::new(unit_value(0.0, "px")),
        },
        "translatey" if args_len == 1 => StyleValue::Translate {
            x: Box::new(unit_value(0.0, "px")),
            y: Box::new(parse_transform_length(arg(0))?),
            z: Box::new(unit_value(0.0, "px")),
        },
        "translatez" if args_len == 1 => StyleValue::Translate {
            x: Box::new(unit_value(0.0, "px")),
            y: Box::new(unit_value(0.0, "px")),
            z: Box::new(parse_transform_length(arg(0))?),
        },
        "translate3d" if args_len == 3 => StyleValue::Translate {
            x: Box::new(parse_transform_length(arg(0))?),
            y: Box::new(parse_transform_length(arg(1))?),
            z: Box::new(parse_transform_length(arg(2))?),
        },
        "scale" if args_len == 1 || args_len == 2 => {
            let x = parse_transform_number(arg(0))?;
            let y = if args_len == 2 { parse_transform_number(arg(1))? } else { x.clone() };
            StyleValue::Scale {
                x: Box::new(x),
                y: Box::new(y),
                z: Box::new(unit_value(1.0, "number")),
            }
        }
        "scalex" if args_len == 1 => StyleValue::Scale {
            x: Box::new(parse_transform_number(arg(0))?),
            y: Box::new(unit_value(1.0, "number")),
            z: Box::new(unit_value(1.0, "number")),
        },
        "scaley" if args_len == 1 => StyleValue::Scale {
            x: Box::new(unit_value(1.0, "number")),
            y: Box::new(parse_transform_number(arg(0))?),
            z: Box::new(unit_value(1.0, "number")),
        },
        "scalez" if args_len == 1 => StyleValue::Scale {
            x: Box::new(unit_value(1.0, "number")),
            y: Box::new(unit_value(1.0, "number")),
            z: Box::new(parse_transform_number(arg(0))?),
        },
        "scale3d" if args_len == 3 => StyleValue::Scale {
            x: Box::new(parse_transform_number(arg(0))?),
            y: Box::new(parse_transform_number(arg(1))?),
            z: Box::new(parse_transform_number(arg(2))?),
        },
        "rotate" | "rotatez" if args_len == 1 => StyleValue::Rotate {
            x: Box::new(unit_value(0.0, "number")),
            y: Box::new(unit_value(0.0, "number")),
            z: Box::new(unit_value(1.0, "number")),
            angle: Box::new(parse_transform_angle(arg(0))?),
        },
        "rotatex" if args_len == 1 => StyleValue::Rotate {
            x: Box::new(unit_value(1.0, "number")),
            y: Box::new(unit_value(0.0, "number")),
            z: Box::new(unit_value(0.0, "number")),
            angle: Box::new(parse_transform_angle(arg(0))?),
        },
        "rotatey" if args_len == 1 => StyleValue::Rotate {
            x: Box::new(unit_value(0.0, "number")),
            y: Box::new(unit_value(1.0, "number")),
            z: Box::new(unit_value(0.0, "number")),
            angle: Box::new(parse_transform_angle(arg(0))?),
        },
        "rotate3d" if args_len == 4 => {
            let mut nums = [0.0; 3];
            for (idx, slot) in nums.iter_mut().enumerate() {
                let (value, unit) = split_number_unit(arg(idx))?;
                if unit != "number" {
                    return None;
                }
                *slot = value;
            }
            StyleValue::Rotate {
                x: Box::new(unit_value(nums[0], "number")),
                y: Box::new(unit_value(nums[1], "number")),
                z: Box::new(unit_value(nums[2], "number")),
                angle: Box::new(parse_transform_angle(arg(3))?),
            }
        }
        "skew" if args_len == 1 || args_len == 2 => StyleValue::Skew {
            ax: Box::new(parse_transform_angle(arg(0))?),
            ay: Box::new(if args_len == 2 { parse_transform_angle(arg(1))? } else { unit_value(0.0, "deg") }),
        },
        "skewx" if args_len == 1 => StyleValue::Skew {
            ax: Box::new(parse_transform_angle(arg(0))?),
            ay: Box::new(unit_value(0.0, "deg")),
        },
        "skewy" if args_len == 1 => StyleValue::Skew {
            ax: Box::new(unit_value(0.0, "deg")),
            ay: Box::new(parse_transform_angle(arg(0))?),
        },
        "perspective" if args_len == 1 => {
            let len = parse_transform_length(arg(0))?;
            if let StyleValue::Unit { value, .. } = &len && *value < 0.0 {
                return None;
            }
            StyleValue::Perspective { length: Box::new(len) }
        }
        "matrix" => parse_matrix_args(args, 6)?,
        "matrix3d" => parse_matrix_args(args, 16)?,
        _ => return None,
    })
}

fn parse_transform_list(text: &str) -> Option<StyleValue> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut items = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        if i == start || bytes.get(i) != Some(&b'(') {
            return None;
        }
        let name = s[start..i].to_ascii_lowercase();
        let close = matching_paren(s, i)?;
        let inner = &s[i + 1..close];
        let args = ferrum_css::values::split_top_level_commas(inner);
        let args: Vec<&str> = if inner.trim().is_empty() { Vec::new() } else { args };
        let arg_refs: Vec<&str> = args.iter().map(|a| a.trim()).collect();
        items.push(transform_component(&name, &arg_refs)?);
        i = close + 1;
    }
    if items.is_empty() {
        return None;
    }
    Some(StyleValue::TransformList(items))
}

fn numeric_plain_number(value: &StyleValue) -> Option<f64> {
    match value {
        StyleValue::Unit { value, unit } if unit == "number" || unit == "percent" => {
            if unit == "percent" { Some(*value / 100.0) } else { Some(*value) }
        }
        _ => None,
    }
}

fn numeric_angle_deg(value: &StyleValue) -> Option<f64> {
    if let StyleValue::Unit { value: v, unit } = value {
        if unit == "number" && *v == 0.0 {
            return Some(0.0);
        }
        let (group, factor) = unit_factor(unit)?;
        if group == "angle" {
            return Some(*v * factor);
        }
    }
    None
}

fn numeric_length_px(value: &StyleValue) -> Option<f64> {
    if let StyleValue::Unit { value: v, unit } = value {
        if unit == "percent" {
            return None;
        }
        return resolve_length_px(*v, unit);
    }
    None
}

fn component_is_2d(value: &StyleValue) -> bool {
    match value {
        StyleValue::Translate { z, .. } => is_zero_value(z),
        StyleValue::Rotate { x, y, .. } => is_zero_value(x) && is_zero_value(y),
        StyleValue::Scale { z, .. } => is_number_value(z, 1.0),
        StyleValue::Skew { .. } => true,
        StyleValue::Perspective { .. } => false,
        StyleValue::Matrix { is_2d, .. } => *is_2d,
        _ => true,
    }
}

fn component_matrix(value: &StyleValue) -> Option<Matrix> {
    match value {
        StyleValue::Translate { x, y, z } => Some(Matrix::translation(
            numeric_length_px(x)?,
            numeric_length_px(y)?,
            numeric_length_px(z)?,
        )),
        StyleValue::Rotate { x, y, z, angle } => Some(Matrix::rotate(
            numeric_plain_number(x)?,
            numeric_plain_number(y)?,
            numeric_plain_number(z)?,
            numeric_angle_deg(angle)?,
        )),
        StyleValue::Scale { x, y, z } => Some(Matrix::scale(
            numeric_plain_number(x)?,
            numeric_plain_number(y)?,
            numeric_plain_number(z)?,
        )),
        StyleValue::Skew { ax, ay } => {
            Some(Matrix::skew(numeric_angle_deg(ax)?, numeric_angle_deg(ay)?))
        }
        StyleValue::Perspective { length } => {
            let d = numeric_length_px(length)?;
            let mut m = Matrix::default();
            m.m[11] = if d == 0.0 { -1.0 } else { -1.0 / d };
            m.is_2d = false;
            Some(m)
        }
        StyleValue::Matrix { m, is_2d } => Some(Matrix { m: *m, is_2d: *is_2d }),
        _ => None,
    }
}

fn transform_matrix(value: &StyleValue) -> Option<Matrix> {
    match value {
        StyleValue::TransformList(items) => {
            let mut out = Matrix::default();
            for item in items {
                out = out * component_matrix(item)?;
            }
            Some(out)
        }
        other => component_matrix(other),
    }
}

// ---------------------------------------------------------------------------
// Properties and style values
// ---------------------------------------------------------------------------

fn is_length_property(prop: &str) -> bool {
    matches!(
        prop,
        "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset-block-start"
            | "inset-block-end"
            | "inset-inline-start"
            | "inset-inline-end"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-left-radius"
            | "border-bottom-right-radius"
            | "border-radius"
            | "outline-width"
            | "outline-offset"
            | "column-width"
            | "column-gap"
            | "row-gap"
            | "gap"
            | "flex-basis"
            | "font-size"
            | "letter-spacing"
            | "word-spacing"
            | "stroke-width"
            | "stroke-dashoffset"
            | "perspective"
            | "vertical-align"
    )
}

fn is_number_property(prop: &str) -> bool {
    matches!(
        prop,
        "opacity"
            | "z-index"
            | "order"
            | "flex-grow"
            | "flex-shrink"
            | "font-weight"
            | "column-count"
            | "fill-opacity"
            | "stroke-opacity"
            | "line-height"
    )
}

fn is_keyword_property(prop: &str) -> bool {
    matches!(
        prop,
        "display"
            | "position"
            | "float"
            | "clear"
            | "visibility"
            | "text-align"
            | "text-transform"
            | "white-space"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "box-sizing"
            | "direction"
            | "unicode-bidi"
            | "object-fit"
            | "pointer-events"
            | "font-style"
            | "flex-direction"
            | "flex-wrap"
            | "justify-content"
            | "align-content"
            | "align-items"
            | "align-self"
            | "justify-items"
            | "justify-self"
            | "text-overflow"
            | "scrollbar-width"
            | "reading-flow"
            | "background-repeat"
            | "background-attachment"
            | "background-origin"
            | "background-clip"
            | "max-width"
            | "max-height"
            | "min-width"
            | "min-height"
            | "max-inline-size"
            | "max-block-size"
            | "min-inline-size"
            | "min-block-size"
            | "width"
            | "height"
            | "flex-basis"
            | "line-height"
            | "z-index"
            | "font-weight"
            | "transform"
            | "-webkit-transform"
            | "background-image"
            | "-webkit-background-image"
            | "mask-image"
            | "-webkit-mask-image"
            | "outline-style"
            | "border-style"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "cursor"
    )
}

fn numeric_property_valid(prop: &str, text: &str) -> Option<bool> {
    match prop {
        "opacity" | "fill-opacity" | "stroke-opacity" => Some(
            parse_numeric_string(text).is_some_and(|value| {
                matches!(value, StyleValue::Unit { unit, .. } if unit == "number" || unit == "percent")
            }),
        ),
        "z-index" => Some(
            text.eq_ignore_ascii_case("auto")
                || parse_numeric_string(text).is_some_and(|value| {
                    matches!(value, StyleValue::Unit { unit, .. } if unit == "number")
                }),
        ),
        _ => None,
    }
}

fn parse_numeric_for_property(prop: &str, text: &str) -> Option<StyleValue> {
    let value = parse_numeric_string(text)?;
    if let StyleValue::Unit { value: n, unit } = &value {
        if unit == "number" && is_length_property(prop) {
            return (*n == 0.0).then(|| unit_value(0.0, "px"));
        }
        if unit == "percent" && is_number_property(prop) && prop != "line-height" {
            // Percentages are not accepted by number-only properties; the
            // property validator above normally rejects them.
        }
    }
    Some(value)
}

fn parse_typed_value(prop: &str, text: &str) -> Result<StyleValue, String> {
    let text = text.trim();
    if prop.starts_with("--") {
        if !ferrum_css::validate::has_balanced_delimiters(text) {
            return Err(format!("The value provided ('{text}') could not be parsed as a '{prop}'"));
        }
        return Ok(StyleValue::Unparsed(vec![UnparsedItem::Str(text.to_owned())]));
    }
    match prop {
        "transform" | "-webkit-transform" => {
            if text.eq_ignore_ascii_case("none") {
                return Ok(StyleValue::Keyword("none".to_owned()));
            }
            return parse_transform_list(text)
                .ok_or_else(|| format!("The value provided ('{text}') could not be parsed as a '{prop}'"));
        }
        "background-image" | "-webkit-background-image" | "mask-image" | "-webkit-mask-image" => {
            if text.eq_ignore_ascii_case("none") {
                return Ok(StyleValue::Keyword("none".to_owned()));
            }
            if let Some(url) = ferrum_css::registered::extract_url(text) {
                return Ok(StyleValue::Image(ferrum_css::registered::format_url(&url)));
            }
        }
        _ => {}
    }
    let typed_prop = is_length_property(prop) || is_number_property(prop) || is_keyword_property(prop);
    let canonical = ferrum_css::validate_property_value(prop, text);
    if typed_prop {
        let Some(canonical) = canonical.clone() else {
            return Err(format!("The value provided ('{text}') could not be parsed as a '{prop}'"));
        };
        if let Some(valid) = numeric_property_valid(prop, &canonical) {
            if !valid {
                return Err(format!("The value provided ('{text}') could not be parsed as a '{prop}'"));
            }
            if prop == "z-index" && canonical.eq_ignore_ascii_case("auto") {
                return Ok(StyleValue::Keyword("auto".to_owned()));
            }
            if let Some(value) = parse_numeric_for_property(prop, &canonical) {
                return Ok(value);
            }
            return Ok(StyleValue::Plain(canonical));
        }
        if let Some(value) = parse_numeric_for_property(prop, &canonical) {
            return Ok(value);
        }
        if let Some(keyword) = single_ident(&canonical) {
            return Ok(StyleValue::Keyword(keyword.to_ascii_lowercase()));
        }
        return Ok(StyleValue::Plain(canonical));
    }
    match canonical {
        None => Err(format!("The value provided ('{text}') could not be parsed as a '{prop}'")),
        Some(_) => Ok(StyleValue::Plain(text.to_owned())),
    }
}

fn property_name(rt: &mut JsRuntime, value: &JsVal) -> Result<String, JsVal> {
    let name = rt.checked_text(value)?.to_string();
    if name.starts_with("--") {
        if ferrum_css::registered::valid_custom_property_name(&name) {
            return Ok(name);
        }
    } else if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && web_apis::is_supported_css_prop(&name)
    {
        return Ok(name);
    }
    Err(rt.throw_str(format!("TypeError: Invalid propertyName: {name}")))
}

fn transform_component_kind(value: &StyleValue) -> bool {
    matches!(
        value,
        StyleValue::Translate { .. }
            | StyleValue::Rotate { .. }
            | StyleValue::Scale { .. }
            | StyleValue::Skew { .. }
            | StyleValue::Perspective { .. }
            | StyleValue::Matrix { .. }
    )
}

fn is_image_property(prop: &str) -> bool {
    matches!(
        prop,
        "background-image"
            | "-webkit-background-image"
            | "mask-image"
            | "-webkit-mask-image"
            | "list-style-image"
            | "border-image-source"
    )
}

fn is_position_property(prop: &str) -> bool {
    matches!(
        prop,
        "object-position" | "background-position" | "transform-origin" | "-webkit-transform-origin"
    )
}

fn style_value_allowed_for_property(prop: &str, value: &StyleValue) -> bool {
    if prop.starts_with("--") {
        return matches!(value, StyleValue::Unparsed(_) | StyleValue::Plain(_));
    }
    match value {
        StyleValue::Plain(_) => true,
        StyleValue::Keyword(_) => true,
        StyleValue::Unit { .. } | StyleValue::Math { .. } => {
            is_length_property(prop) || is_number_property(prop) || matches!(prop, "line-height" | "flex")
        }
        StyleValue::TransformList(_) => matches!(prop, "transform" | "-webkit-transform"),
        StyleValue::Image(_) => is_image_property(prop),
        StyleValue::Position { .. } => is_position_property(prop),
        StyleValue::Variable { .. } => false,
        StyleValue::Translate { .. }
        | StyleValue::Rotate { .. }
        | StyleValue::Scale { .. }
        | StyleValue::Skew { .. }
        | StyleValue::Perspective { .. }
        | StyleValue::Matrix { .. }
        | StyleValue::Unparsed(_) => false,
    }
}

fn background_image_valid(text: &str) -> bool {
    let text = text.trim();
    if text.eq_ignore_ascii_case("none") {
        return true;
    }
    if ferrum_css::registered::extract_url(text).is_some() {
        return true;
    }
    let mut parts = ferrum_css::values::split_top_level_commas(text);
    if parts.len() == 1 {
        parts = ferrum_css::values::split_top_level_spaces(text);
    }
    !parts.is_empty()
        && parts.iter().all(|part| {
            let part = part.trim();
            ferrum_css::registered::extract_url(part).is_some() || part.contains("gradient(")
        })
}

fn validate_typed_property_text(prop: &str, text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    if prop.starts_with("--") {
        return ferrum_css::validate::has_balanced_delimiters(text);
    }
    if let Some(valid) = numeric_property_valid(prop, text) {
        return valid;
    }
    match prop {
        "transform" | "-webkit-transform" => {
            text.eq_ignore_ascii_case("none") || parse_transform_list(text).is_some()
        }
        "background-image" | "-webkit-background-image" | "mask-image" | "-webkit-mask-image" => {
            background_image_valid(text)
        }
        _ => ferrum_css::validate_property_value(prop, text).is_some(),
    }
}

fn convert_style_value_arg(
    rt: &mut JsRuntime,
    prop: &str,
    value: &JsVal,
) -> Result<String, JsVal> {
    if let JsVal::Str(s) = value {
        let mut text = s.to_string();
        if !prop.starts_with("--") && is_image_property(prop) {
            if let Some(url) = ferrum_css::registered::extract_url(&text) {
                text = ferrum_css::registered::format_url(&url);
            }
        }
        if !validate_typed_property_text(prop, &text) {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'set' on 'StylePropertyMap': Invalid type for property",
            ));
        }
        return Ok(text.trim().to_owned());
    }
    let Some(sv) = value_clone(rt, value) else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'set' on 'StylePropertyMap': Invalid type for property",
        ));
    };
    if !style_value_allowed_for_property(prop, &sv) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'set' on 'StylePropertyMap': Invalid type for property",
        ));
    }
    let text = serialize(&sv);
    if !validate_typed_property_text(prop, &text) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'set' on 'StylePropertyMap': Invalid type for property",
        ));
    }
    Ok(text)
}

fn is_list_property(prop: &str) -> bool {
    matches!(
        prop,
        "background-image"
            | "-webkit-background-image"
            | "mask-image"
            | "-webkit-mask-image"
            | "background-position"
            | "background-size"
            | "background-repeat"
            | "background-attachment"
            | "background-origin"
            | "background-clip"
            | "box-shadow"
            | "text-shadow"
            | "font-family"
            | "transition-property"
            | "transition-duration"
            | "transition-delay"
            | "transition-timing-function"
            | "animation-name"
            | "animation-duration"
            | "animation-delay"
            | "animation-timing-function"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "filter"
    )
}

fn is_appendable_property(prop: &str) -> bool {
    is_list_property(prop) || matches!(prop, "transform" | "-webkit-transform")
}

fn append_separator(prop: &str) -> &'static str {
    if is_list_property(prop) && prop != "filter" {
        ", "
    } else {
        " "
    }
}

fn split_list_values<'a>(prop: &str, text: &'a str) -> Vec<&'a str> {
    if !is_list_property(prop) {
        return vec![text];
    }
    if prop == "filter" {
        let spaces = ferrum_css::values::split_top_level_spaces(text);
        return if spaces.is_empty() { vec![text] } else { spaces };
    }
    let commas = ferrum_css::values::split_top_level_commas(text);
    if commas.is_empty() { vec![text] } else { commas }
}

fn computed_registered_value(reg: &RegisteredProperty, text: &str) -> StyleValue {
    let syntax = reg.syntax.trim();
    if syntax == "*" {
        return StyleValue::Unparsed(vec![UnparsedItem::Str(text.to_owned())]);
    }
    if single_ident(text).is_some() {
        return StyleValue::Keyword(text.trim().to_ascii_lowercase());
    }
    if let Some((number, unit)) = split_number_unit(text) {
        let accepts = if is_length_unit(&unit) {
            syntax.contains("<length") || syntax.contains("<length-percentage")
        } else if is_angle_unit(&unit) {
            syntax.contains("<angle")
        } else if unit == "percent" {
            syntax.contains("<percentage") || syntax.contains("<length-percentage")
        } else if unit == "number" {
            syntax.contains("<number") || syntax.contains("<integer")
        } else if unit == "s" || unit == "ms" {
            syntax.contains("<time")
        } else {
            false
        };
        if accepts {
            return unit_value(number, &unit);
        }
    }
    StyleValue::Plain(text.to_owned())
}

fn registered_for(rt: &mut JsRuntime, prop: &str) -> Option<RegisteredProperty> {
    let doc_root = rt.current_doc_root();
    if let Some(reg) = rt
        .doc
        .css_property_registry
        .get(&doc_root)
        .and_then(|map| map.get(prop))
    {
        return Some(reg.clone());
    }
    rt.view.cascade.registered_property(prop)
}

fn value_to_js_for_property(
    rt: &mut JsRuntime,
    prop: &str,
    text: &str,
    computed: bool,
) -> JsVal {
    let text = text.trim();
    if prop.starts_with("--") {
        if computed {
            if let Some(reg) = registered_for(rt, prop) {
                return to_js(rt, computed_registered_value(&reg, text));
            }
        }
        return to_js(rt, StyleValue::Unparsed(vec![UnparsedItem::Str(text.to_owned())]));
    }
    let value = parse_typed_value(prop, text).unwrap_or_else(|_| StyleValue::Plain(text.to_owned()));
    to_js(rt, value)
}

// ---------------------------------------------------------------------------
// Indexed access for CSSUnparsedValue / CSSTransformValue
// ---------------------------------------------------------------------------

pub(crate) fn indexed_get(rt: &mut JsRuntime, value: &StyleValue, index: usize) -> Option<JsVal> {
    match value {
        StyleValue::Unparsed(items) => Some(if let Some(item) = items.get(index) {
            match item {
                UnparsedItem::Str(s) => JsVal::str(s),
                UnparsedItem::Var { variable, fallback } => to_js(
                    rt,
                    StyleValue::Variable {
                        variable: variable.clone(),
                        fallback: fallback.clone(),
                    },
                ),
            }
        } else {
            JsVal::Undefined
        }),
        _ => None,
    }
}

pub(crate) fn set_index(
    rt: &mut JsRuntime,
    value: &StyleValue,
    index: usize,
    val: &JsVal,
) -> Result<Option<StyleValue>, JsVal> {
    match value {
        StyleValue::Unparsed(items) => {
            if index >= items.len() {
                return Ok(Some(value.clone()));
            }
            let converted = value_clone(rt, val);
            let next = if let Some(sv) = converted {
                if let StyleValue::Variable { variable, fallback } = sv {
                    UnparsedItem::Var { variable, fallback }
                } else {
                    return Err(rt.throw_str(
                        "TypeError: CSSUnparsedValue item must be a string or CSSVariableReferenceValue",
                    ));
                }
            } else {
                UnparsedItem::Str(rt.checked_text(val)?.to_string())
            };
            let mut next_items = items.clone();
            next_items[index] = next;
            Ok(Some(StyleValue::Unparsed(next_items)))
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// StylePropertyMap helpers
// ---------------------------------------------------------------------------

fn map_receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<(NodeId, bool), JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::StyleMap { node, computed } = &rt.heap[id.0].kind
    {
        return Ok((*node, *computed));
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn inline_map_receiver(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    let (node, computed) = map_receiver(rt, this)?;
    if computed {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    Ok(node)
}

fn map_entries(rt: &mut JsRuntime, node: NodeId, computed: bool) -> Vec<(String, String)> {
    if computed {
        let mut names: Vec<String> = declarations::resolved_property_names()
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        names.extend(declarations::computed_custom_property_names(rt, node));
        names.sort();
        names.dedup();
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let value = declarations::computed_value(rt, node, &name);
            if !value.is_empty() {
                out.push((name, value));
            }
        }
        out
    } else {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for name in declarations::inline_property_names(rt, node) {
            if !seen.insert(name.clone()) {
                continue;
            }
            let value = declarations::inline_value(rt, node, &name);
            if !value.is_empty() {
                out.push((name, value));
            }
        }
        out
    }
}

fn map_entry_values(
    rt: &mut JsRuntime,
    _node: NodeId,
    prop: &str,
    text: &str,
    computed: bool,
) -> Vec<JsVal> {
    split_list_values(prop, text)
        .into_iter()
        .map(|part| value_to_js_for_property(rt, prop, part, computed))
        .collect()
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

fn illegal_ctor(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}

fn css_keyword_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSKeywordValue")?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let value = rt.checked_text(raw)?.to_string();
    if value.is_empty() {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSKeywordValue': CSSKeywordValue does not support empty strings",
        ));
    }
    Ok(to_js(rt, StyleValue::Keyword(value)))
}

fn css_unit_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSUnitValue")?;
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 1 present."));
    }
    let value = rt.number_checked(&args[0])?;
    if !value.is_finite() {
        return Err(rt.throw_str("TypeError: The provided double value is non-finite."));
    }
    let raw_unit = rt.checked_text(&args[1])?.to_string();
    let Some(unit) = canonical_unit(&raw_unit) else {
        return Err(rt.throw_str(format!("TypeError: Invalid unit: {raw_unit}")));
    };
    Ok(to_js(rt, unit_value(value, &unit)))
}

fn math_collect_args(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Vec<StyleValue>, JsVal> {
    if args.is_empty() {
        return Err(dom_error(rt, "SyntaxError", "Arguments can't be empty"));
    }
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        values.push(numeric_from_js(rt, arg)?);
    }
    Ok(values)
}

fn css_math_sum_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSMathSum")?;
    let values = math_collect_args(rt, args)?;
    Ok(to_js(rt, StyleValue::Math { kind: MathKind::Sum, values }))
}

fn css_math_product_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSMathProduct")?;
    let values = math_collect_args(rt, args)?;
    Ok(to_js(rt, StyleValue::Math { kind: MathKind::Product, values }))
}

fn css_math_min_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSMathMin")?;
    let values = math_collect_args(rt, args)?;
    Ok(to_js(rt, StyleValue::Math { kind: MathKind::Min, values }))
}

fn css_math_max_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSMathMax")?;
    let values = math_collect_args(rt, args)?;
    Ok(to_js(rt, StyleValue::Math { kind: MathKind::Max, values }))
}

fn math_unary_ctor(
    rt: &mut JsRuntime,
    args: &[JsVal],
    name: &'static str,
    kind: MathKind,
) -> Result<JsVal, JsVal> {
    require_new(rt, name)?;
    let Some(arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let value = numeric_from_js(rt, arg)?;
    Ok(to_js(rt, StyleValue::Math { kind, values: vec![value] }))
}

fn css_math_negate_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    math_unary_ctor(rt, args, "CSSMathNegate", MathKind::Negate)
}

fn css_math_invert_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    math_unary_ctor(rt, args, "CSSMathInvert", MathKind::Invert)
}

fn item_from_js(rt: &mut JsRuntime, item: &JsVal) -> Result<UnparsedItem, JsVal> {
    if let Some(sv) = value_clone(rt, item) {
        if let StyleValue::Variable { variable, fallback } = sv {
            return Ok(UnparsedItem::Var { variable, fallback });
        }
    }
    Ok(UnparsedItem::Str(rt.checked_text(item)?.to_string()))
}

fn css_unparsed_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSUnparsedValue")?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSUnparsedValue': 1 argument required, but only 0 present.",
        ));
    };
    let items = rt.iterable_to_vec(raw)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(item_from_js(rt, &item)?);
    }
    Ok(to_js(rt, StyleValue::Unparsed(out)))
}

fn css_variable_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSVariableReferenceValue")?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSVariableReferenceValue': 1 argument required, but only 0 present.",
        ));
    };
    let variable = rt.checked_text(raw)?.to_string();
    if !ferrum_css::registered::valid_custom_property_name(&variable) {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSVariableReferenceValue': Invalid custom property name",
        ));
    }
    let fallback = match args.get(1) {
        None | Some(JsVal::Undefined) => None,
        Some(value) => match value_clone(rt, value) {
            Some(StyleValue::Unparsed(items)) => Some(items),
            _ => {
                return Err(rt.throw_str(
                    "TypeError: Failed to construct 'CSSVariableReferenceValue': parameter 2 is not of type 'CSSUnparsedValue'.",
                ));
            }
        },
    };
    Ok(to_js(rt, StyleValue::Variable { variable, fallback }))
}

fn css_position_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSPositionValue")?;
    let Some(x) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    let Some(y) = args.get(1) else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 1 present."));
    };
    let x = strict_numeric_from_js(rt, x)?;
    let y = strict_numeric_from_js(rt, y)?;
    Ok(to_js(rt, StyleValue::Position { x: Box::new(x), y: Box::new(y) }))
}

fn css_translate_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSTranslate")?;
    let Some(x_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    let (x_id, x) = ensure_numeric_obj(rt, Some(x_arg), unit_value(0.0, "px"), false)?;
    let (y_id, y) = ensure_numeric_obj(rt, args.get(1), unit_value(0.0, "px"), false)?;
    let (z_id, z) = ensure_numeric_obj(rt, args.get(2), unit_value(0.0, "px"), false)?;
    let js = to_js(
        rt,
        StyleValue::Translate {
            x: Box::new(x),
            y: Box::new(y),
            z: Box::new(z),
        },
    );
    if let JsVal::Object(obj_id) = js {
        bind_component_slot(rt, obj_id, "x", x_id);
        bind_component_slot(rt, obj_id, "y", y_id);
        bind_component_slot(rt, obj_id, "z", z_id);
    }
    Ok(js)
}

fn css_rotate_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSRotate")?;
    if args.len() == 1 {
        let (angle_id, angle) =
            ensure_numeric_obj(rt, args.first(), unit_value(0.0, "deg"), true)?;
        let (x_id, x) = alloc_numeric_obj(rt, unit_value(0.0, "number"));
        let (y_id, y) = alloc_numeric_obj(rt, unit_value(0.0, "number"));
        let (z_id, z) = alloc_numeric_obj(rt, unit_value(1.0, "number"));
        let js = to_js(
            rt,
            StyleValue::Rotate {
                x: Box::new(x),
                y: Box::new(y),
                z: Box::new(z),
                angle: Box::new(angle),
            },
        );
        if let JsVal::Object(obj_id) = js {
            bind_component_slot(rt, obj_id, "x", x_id);
            bind_component_slot(rt, obj_id, "y", y_id);
            bind_component_slot(rt, obj_id, "z", z_id);
            bind_component_slot(rt, obj_id, "angle", angle_id);
        }
        return Ok(js);
    }
    if args.len() >= 4 {
        let (x_id, x) = ensure_numeric_obj(rt, args.first(), unit_value(0.0, "number"), false)?;
        let (y_id, y) = ensure_numeric_obj(rt, args.get(1), unit_value(0.0, "number"), false)?;
        let (z_id, z) = ensure_numeric_obj(rt, args.get(2), unit_value(1.0, "number"), false)?;
        let (angle_id, angle) =
            ensure_numeric_obj(rt, args.get(3), unit_value(0.0, "deg"), true)?;
        let js = to_js(
            rt,
            StyleValue::Rotate {
                x: Box::new(x),
                y: Box::new(y),
                z: Box::new(z),
                angle: Box::new(angle),
            },
        );
        if let JsVal::Object(obj_id) = js {
            bind_component_slot(rt, obj_id, "x", x_id);
            bind_component_slot(rt, obj_id, "y", y_id);
            bind_component_slot(rt, obj_id, "z", z_id);
            bind_component_slot(rt, obj_id, "angle", angle_id);
        }
        return Ok(js);
    }
    Err(rt.throw_str(
        "TypeError: Failed to construct 'CSSRotate': Overload resolution failed.",
    ))
}

fn css_scale_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSScale")?;
    let Some(x_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    let (x_id, x) = ensure_numeric_obj(rt, Some(x_arg), unit_value(1.0, "number"), false)?;
    let (y_id, y) = match args.get(1) {
        None | Some(JsVal::Undefined) => alloc_numeric_obj(rt, x.clone()),
        Some(value) => ensure_numeric_obj(rt, Some(value), x.clone(), false)?,
    };
    let (z_id, z) = ensure_numeric_obj(rt, args.get(2), unit_value(1.0, "number"), false)?;
    let js = to_js(
        rt,
        StyleValue::Scale { x: Box::new(x), y: Box::new(y), z: Box::new(z) },
    );
    if let JsVal::Object(obj_id) = js {
        bind_component_slot(rt, obj_id, "x", x_id);
        bind_component_slot(rt, obj_id, "y", y_id);
        bind_component_slot(rt, obj_id, "z", z_id);
    }
    Ok(js)
}

fn css_skew_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSSkew")?;
    let Some(ax_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    let (ax_id, ax) = ensure_numeric_obj(rt, Some(ax_arg), unit_value(0.0, "deg"), false)?;
    let (ay_id, ay) = ensure_numeric_obj(rt, args.get(1), unit_value(0.0, "deg"), false)?;
    let js = to_js(
        rt,
        StyleValue::Skew { ax: Box::new(ax), ay: Box::new(ay) },
    );
    if let JsVal::Object(obj_id) = js {
        bind_component_slot(rt, obj_id, "ax", ax_id);
        bind_component_slot(rt, obj_id, "ay", ay_id);
    }
    Ok(js)
}

fn css_perspective_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSPerspective")?;
    let Some(length_arg) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let (length_id, length) =
        ensure_numeric_obj(rt, Some(length_arg), unit_value(0.0, "px"), false)?;
    let js = to_js(
        rt,
        StyleValue::Perspective { length: Box::new(length) },
    );
    if let JsVal::Object(obj_id) = js {
        bind_component_slot(rt, obj_id, "length", length_id);
    }
    Ok(js)
}

fn geometry_matrix_arg(rt: &mut JsRuntime, value: &JsVal) -> Result<Matrix, JsVal> {
    crate::geometry::matrix_value(rt, value).ok_or_else(|| {
        rt.throw_str(
            "TypeError: Failed to convert value to 'DOMMatrixReadOnly'",
        )
    })
}

fn css_matrix_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSMatrixComponent")?;
    let Some(matrix) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let matrix = geometry_matrix_arg(rt, matrix)?;
    Ok(to_js(
        rt,
        StyleValue::Matrix { m: matrix.m, is_2d: matrix.is_2d },
    ))
}

fn transform_value_ctor(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    require_new(rt, "CSSTransformValue")?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSTransformValue': 1 argument required, but only 0 present.",
        ));
    };
    let items = rt.iterable_to_vec(raw)?;
    if items.is_empty() {
        return Err(rt.throw_str(
            "TypeError: Failed to construct 'CSSTransformValue': CSSTransformValue must have at least one component",
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let cid = transform_component_id(
            rt,
            &item,
            "TypeError: Failed to construct 'CSSTransformValue': Failed to convert value to 'CSSTransformComponent'.",
        )?;
        out.push(cid);
    }
    let proto = rt
        .dom_interfaces
        .get("CSSTransformValue")
        .copied()
        .unwrap_or(rt.object_proto);
    Ok(JsVal::Object(rt.alloc_obj(Some(proto), ObjectKind::TransformValue(out))))
}

// ---------------------------------------------------------------------------
// Methods and accessors
// ---------------------------------------------------------------------------

fn style_value_to_string(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    Ok(JsVal::str(serialize(&value)))
}

fn style_value_parse_static(rt: &mut JsRuntime, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'parse' on 'CSSStyleValue': 2 arguments required",
        ));
    }
    let prop = property_name(rt, &args[0])?;
    let text = rt.checked_text(&args[1])?.to_string();
    match parse_typed_value(&prop, &text) {
        Ok(value) => Ok(to_js(rt, value)),
        Err(message) => Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'parse' on 'CSSStyleValue': {message}"
        ))),
    }
}

fn css_style_value_parse(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    style_value_parse_static(rt, args)
}

fn css_style_value_parse_all(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    if args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'parseAll' on 'CSSStyleValue': 2 arguments required",
        ));
    }
    let prop = property_name(rt, &args[0])?;
    let text = rt.checked_text(&args[1])?.to_string();
    match parse_typed_value(&prop, &text) {
        Ok(value) => {
            let item = to_js(rt, value);
            Ok(JsVal::Object(rt.alloc_array(vec![item])))
        }
        Err(message) => Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'parseAll' on 'CSSStyleValue': {message}"
        ))),
    }
}

fn css_numeric_parse(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'parse' on 'CSSNumericValue': 1 argument required",
        ));
    };
    let text = rt.checked_text(raw)?.to_string();
    match parse_numeric_string(&text) {
        Some(value) => Ok(to_js(rt, value)),
        None => Err(dom_error(
            rt,
            "SyntaxError",
            "Failed to parse CSS numeric value",
        )),
    }
}

fn css_parse_alias(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    style_value_parse_static(rt, args)
}

fn keyword_get_value(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Keyword(value) => Ok(JsVal::str(value)),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn keyword_set_value(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let value = rt.checked_text(raw)?.to_string();
    if value.is_empty() {
        return Err(rt.throw_str(
            "TypeError: Failed to set the 'value' property on 'CSSKeywordValue': CSSKeywordValue does not support empty strings",
        ));
    }
    if !matches!(value_clone(rt, &this), Some(StyleValue::Keyword(_))) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    set_value_slot(rt, &this, StyleValue::Keyword(value))?;
    Ok(JsVal::Undefined)
}

fn unit_get_value(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Unit { value, .. } => Ok(JsVal::Number(value)),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn unit_set_value(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let value = rt.number_checked(raw)?;
    if !value.is_finite() {
        return Err(rt.throw_str("TypeError: The provided double value is non-finite."));
    }
    let current = take_value(rt, &this)?;
    let StyleValue::Unit { unit, .. } = current else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    set_value_slot(rt, &this, unit_value(value, &unit))?;
    Ok(JsVal::Undefined)
}

fn unit_get_unit(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Unit { unit, .. } => Ok(JsVal::str(unit)),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn numeric_dimensions(value: &StyleValue) -> HashMap<String, i32> {
    let mut map = HashMap::new();
    add_value_type(&mut map, value, 1);
    map
}

fn add_sub_compatible(a: &StyleValue, b: &StyleValue) -> bool {
    let da = numeric_dimensions(a);
    let db = numeric_dimensions(b);
    if da == db {
        return true;
    }
    let single = |map: &HashMap<String, i32>, key: &str| {
        map.len() == 1 && map.get(key) == Some(&1)
    };
    (single(&da, "length") && single(&db, "percent"))
        || (single(&da, "percent") && single(&db, "length"))
}

fn numeric_binary(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    name: &'static str,
    op: u8,
) -> Result<JsVal, JsVal> {
    let mut acc = take_numeric(rt, &this)?;
    for raw in args {
        let right = numeric_from_js(rt, raw)?;
        if op < 2 && !add_sub_compatible(&acc, &right) {
            return Err(rt.throw_str(format!(
                "TypeError: Failed to execute '{name}' on 'CSSNumericValue': Incompatible types"
            )));
        }
        acc = match op {
            0 => math_add_value(&acc, &right),
            1 => math_sub_value(&acc, &right),
            2 => math_mul_value(&acc, &right),
            _ => math_div_value(&acc, &right),
        };
    }
    Ok(to_js(rt, acc))
}

fn take_numeric(rt: &mut JsRuntime, this: &JsVal) -> Result<StyleValue, JsVal> {
    let value = take_value(rt, this)?;
    if is_numeric(&value) {
        Ok(value)
    } else {
        Err(rt.throw_str("TypeError: Illegal invocation"))
    }
}

fn numeric_add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_binary(rt, this, args, "add", 0)
}

fn numeric_sub(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_binary(rt, this, args, "sub", 1)
}

fn numeric_mul(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_binary(rt, this, args, "mul", 2)
}

fn numeric_div(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_binary(rt, this, args, "div", 3)
}

fn numeric_equals(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let left = take_numeric(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: Failed to execute 'equals': 1 argument required"));
    };
    let right = numeric_from_js(rt, raw)?;
    let equal = match (&left, &right) {
        (StyleValue::Unit { value: a, unit: ua }, StyleValue::Unit { value: b, unit: ub }) => {
            convert_unit(*a, ua, ub).is_some_and(|converted| (converted - b).abs() < 1e-9)
        }
        _ => serialize(&left) == serialize(&right),
    };
    Ok(JsVal::Bool(equal))
}

fn reduce_to_unit(value: &StyleValue, target: &str) -> Option<f64> {
    match value {
        StyleValue::Unit { value: n, unit } => convert_unit(*n, unit, target),
        StyleValue::Math { kind, values } => match kind {
            MathKind::Sum => {
                let mut acc = 0.0;
                for v in values {
                    acc += reduce_to_unit(v, target)?;
                }
                Some(acc)
            }
            MathKind::Negate => {
                let [inner] = values.as_slice() else {
                    return None;
                };
                Some(-reduce_to_unit(inner, target)?)
            }
            MathKind::Min => {
                let mut iter = values.iter();
                let mut acc = reduce_to_unit(iter.next()?, target)?;
                for v in iter {
                    acc = acc.min(reduce_to_unit(v, target)?);
                }
                Some(acc)
            }
            MathKind::Max => {
                let mut iter = values.iter();
                let mut acc = reduce_to_unit(iter.next()?, target)?;
                for v in iter {
                    acc = acc.max(reduce_to_unit(v, target)?);
                }
                Some(acc)
            }
            MathKind::Product => {
                let mut scaled = None;
                let mut scalar = 1.0;
                for v in values {
                    if let Some(n) = reduce_to_unit(v, "number") {
                        scalar *= n;
                    } else if scaled.is_none() {
                        scaled = Some(reduce_to_unit(v, target)?);
                    } else {
                        return None;
                    }
                }
                if target == "number" {
                    Some(scalar)
                } else {
                    scaled.map(|base| base * scalar)
                }
            }
            MathKind::Invert => {
                let [inner] = values.as_slice() else {
                    return None;
                };
                if target == "number" {
                    let n = reduce_to_unit(inner, "number")?;
                    (n != 0.0 && n.is_finite()).then_some(1.0 / n)
                } else {
                    None
                }
            }
        },
        _ => None,
    }
}

fn numeric_to(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_numeric(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: Failed to execute 'to': 1 argument required"));
    };
    let unit_name = rt.checked_text(raw)?.to_string();
    let Some(target) = canonical_unit(&unit_name) else {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'to' on 'CSSNumericValue': Cannot convert to {unit_name}"
        )));
    };
    let Some(converted) = reduce_to_unit(&value, &target).filter(|n| n.is_finite()) else {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute 'to' on 'CSSNumericValue': Cannot convert to {target}"
        )));
    };
    Ok(to_js(rt, unit_value(converted, &target)))
}

fn canonical_sum_unit(unit: &str) -> (String, f64) {
    match unit_factor(unit) {
        Some(("length", factor)) => ("px".to_owned(), factor),
        Some(("angle", factor)) => ("deg".to_owned(), factor),
        Some(("time", factor)) => ("s".to_owned(), factor),
        Some(("frequency", factor)) => ("hz".to_owned(), factor),
        Some(("resolution", factor)) => ("dppx".to_owned(), factor),
        Some((_, factor)) => (unit.to_owned(), factor),
        None => (unit.to_owned(), 1.0),
    }
}

fn collect_sum_terms(value: &StyleValue, out: &mut Vec<(String, f64)>) -> Option<()> {
    match value {
        StyleValue::Unit { value, unit } => {
            if !value.is_finite() {
                return None;
            }
            let (base_unit, factor) = canonical_sum_unit(unit);
            let scaled = value * factor;
            if !scaled.is_finite() {
                return None;
            }
            out.push((base_unit, scaled));
            Some(())
        }
        StyleValue::Math { kind, values } => match kind {
            MathKind::Sum => {
                if values.is_empty() {
                    return None;
                }
                for v in values {
                    collect_sum_terms(v, out)?;
                }
                Some(())
            }
            MathKind::Negate => {
                let [inner] = values.as_slice() else {
                    return None;
                };
                let start = out.len();
                collect_sum_terms(inner, out)?;
                for (_, amount) in &mut out[start..] {
                    *amount = -*amount;
                }
                Some(())
            }
            MathKind::Product => {
                let mut scalar = 1.0;
                let mut terms: Option<Vec<(String, f64)>> = None;
                for v in values {
                    if let Some(n) = reduce_to_unit(v, "number").filter(|n| n.is_finite()) {
                        scalar *= n;
                    } else if terms.is_none() {
                        let mut inner = Vec::new();
                        collect_sum_terms(v, &mut inner)?;
                        terms = Some(inner);
                    } else {
                        return None;
                    }
                }
                if !scalar.is_finite() {
                    return None;
                }
                if let Some(mut inner) = terms {
                    for (_, amount) in &mut inner {
                        *amount *= scalar;
                        if !amount.is_finite() {
                            return None;
                        }
                    }
                    out.extend(inner);
                } else {
                    out.push(("number".to_owned(), scalar));
                }
                Some(())
            }
            MathKind::Invert => {
                let [inner] = values.as_slice() else {
                    return None;
                };
                let n = reduce_to_unit(inner, "number")?;
                if n == 0.0 || !n.is_finite() {
                    return None;
                }
                out.push(("number".to_owned(), 1.0 / n));
                Some(())
            }
            MathKind::Min | MathKind::Max => None,
        },
        _ => None,
    }
}

fn numeric_to_sum(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_numeric(rt, &this)?;
    let mut targets = Vec::with_capacity(args.len());
    for arg in args {
        let text = rt.checked_text(arg)?.to_string();
        let Some(unit) = canonical_unit(&text) else {
            return Err(rt.throw_str(format!("TypeError: Invalid unit: {text}")));
        };
        targets.push(unit);
    }
    if targets.is_empty() {
        let mut raw_terms = Vec::new();
        if collect_sum_terms(&value, &mut raw_terms).is_none() {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'toSum' on 'CSSNumericValue': Cannot create a sum value",
            ));
        }
        let mut buckets: Vec<(String, f64)> = Vec::new();
        for (unit, amount) in raw_terms {
            if let Some((_, sum)) = buckets.iter_mut().find(|(u, _)| u == &unit) {
                *sum += amount;
                if !sum.is_finite() {
                    return Err(rt.throw_str(
                        "TypeError: Failed to execute 'toSum' on 'CSSNumericValue': Cannot create a sum value",
                    ));
                }
            } else {
                buckets.push((unit, amount));
            }
        }
        let terms: Vec<StyleValue> = buckets
            .into_iter()
            .map(|(u, n)| unit_value(n, &u))
            .collect();
        return Ok(to_js(rt, StyleValue::Math { kind: MathKind::Sum, values: terms }));
    }
    for target in &targets {
        if let Some(converted) = reduce_to_unit(&value, target).filter(|n| n.is_finite()) {
            return Ok(to_js(
                rt,
                StyleValue::Math {
                    kind: MathKind::Sum,
                    values: vec![unit_value(converted, target)],
                },
            ));
        }
    }
    if let StyleValue::Math { kind: MathKind::Sum, values } = value {
        let mut buckets: Vec<(String, f64)> = Vec::new();
        for term in &values {
            let mut matched = None;
            for target in &targets {
                if let Some(converted) = reduce_to_unit(term, target).filter(|n| n.is_finite()) {
                    matched = Some((target.clone(), converted));
                    break;
                }
            }
            let Some((unit, amount)) = matched else {
                return Err(rt.throw_str(
                    "TypeError: Failed to execute 'toSum' on 'CSSNumericValue': Cannot convert to any of the units",
                ));
            };
            if let Some((_, sum)) = buckets.iter_mut().find(|(u, _)| u == &unit) {
                *sum += amount;
            } else {
                buckets.push((unit, amount));
            }
        }
        let terms: Vec<StyleValue> = buckets
            .into_iter()
            .map(|(u, n)| unit_value(n, &u))
            .collect();
        return Ok(to_js(rt, StyleValue::Math { kind: MathKind::Sum, values: terms }));
    }
    Err(rt.throw_str(
        "TypeError: Failed to execute 'toSum' on 'CSSNumericValue': Cannot convert to any of the units",
    ))
}

fn numeric_minmax(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    kind: MathKind,
    name: &'static str,
) -> Result<JsVal, JsVal> {
    let first = take_numeric(rt, &this)?;
    if args.is_empty() {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to execute '{name}' on 'CSSNumericValue': 1 argument required"
        )));
    }
    let mut values = vec![first];
    for arg in args {
        values.push(numeric_from_js(rt, arg)?);
    }
    Ok(to_js(rt, math_minmax_value(kind, values)))
}

fn numeric_min(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_minmax(rt, this, args, MathKind::Min, "min")
}

fn numeric_max(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    numeric_minmax(rt, this, args, MathKind::Max, "max")
}

fn type_name_for_unit(unit: &str) -> Option<&'static str> {
    if unit == "number" {
        return None;
    }
    if unit == "percent" {
        return Some("percent");
    }
    Some(unit_group(unit).unwrap_or("number"))
}

fn add_value_type(map: &mut HashMap<String, i32>, value: &StyleValue, sign: i32) {
    match value {
        StyleValue::Unit { unit, .. } => {
            if let Some(name) = type_name_for_unit(unit) {
                *map.entry(name.to_owned()).or_default() += sign;
            }
        }
        StyleValue::Math { kind, values } => match kind {
            MathKind::Sum | MathKind::Min | MathKind::Max => {
                if let Some(first) = values.first() {
                    add_value_type(map, first, sign);
                }
            }
            MathKind::Product => {
                for item in values {
                    add_value_type(map, item, sign);
                }
            }
            MathKind::Negate => {
                if let Some(first) = values.first() {
                    add_value_type(map, first, sign);
                }
            }
            MathKind::Invert => {
                if let Some(first) = values.first() {
                    add_value_type(map, first, -sign);
                }
            }
        },
        _ => {}
    }
}

fn numeric_type(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_numeric(rt, &this)?;
    let mut map: HashMap<String, i32> = HashMap::new();
    add_value_type(&mut map, &value, 1);
    let obj = rt.alloc_plain_obj();
    for (name, exponent) in map {
        if exponent != 0 {
            rt.set_prop_raw(obj, &name, JsVal::Number(exponent as f64));
        }
    }
    Ok(JsVal::Object(obj))
}

fn math_get_operator(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Math { kind, .. } => Ok(JsVal::str(kind.operator())),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn math_get_values(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Math { values, .. } => {
            let items: Vec<JsVal> = values.into_iter().map(|v| to_js(rt, v)).collect();
            Ok(JsVal::Object(rt.alloc_array(items)))
        }
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn math_get_value(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Math { values, .. } => match values.into_iter().next() {
            Some(v) => Ok(to_js(rt, v)),
            None => Ok(JsVal::Undefined),
        },
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn unparsed_length(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Unparsed(items) => Ok(JsVal::Number(items.len() as f64)),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn transform_ids(rt: &mut JsRuntime, this: &JsVal) -> Result<Vec<ObjId>, JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::TransformValue(items) = &rt.heap[id.0].kind
    {
        return Ok(items.clone());
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn transform_length(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let items = transform_ids(rt, &this)?;
    Ok(JsVal::Number(items.len() as f64))
}

fn unparsed_iter(rt: &mut JsRuntime, this: JsVal, kind: &str) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    let StyleValue::Unparsed(items) = value else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let key = JsVal::Number(index as f64);
        match kind {
            "keys" => out.push(key),
            "entries" => {
                let value_js = match item {
                    UnparsedItem::Str(s) => JsVal::str(s),
                    UnparsedItem::Var { variable, fallback } => {
                        to_js(rt, StyleValue::Variable { variable, fallback })
                    }
                };
                let pair = rt.alloc_array(vec![key, value_js]);
                out.push(JsVal::Object(pair));
            }
            _ => {
                let value_js = match item {
                    UnparsedItem::Str(s) => JsVal::str(s),
                    UnparsedItem::Var { variable, fallback } => {
                        to_js(rt, StyleValue::Variable { variable, fallback })
                    }
                };
                out.push(value_js);
            }
        }
    }
    Ok(JsVal::Object(rt.alloc_iterator(out)))
}

fn transform_iter(rt: &mut JsRuntime, this: JsVal, kind: &str) -> Result<JsVal, JsVal> {
    let items = transform_ids(rt, &this)?;
    let mut out = Vec::with_capacity(items.len());
    for (index, cid) in items.into_iter().enumerate() {
        let key = JsVal::Number(index as f64);
        match kind {
            "keys" => out.push(key),
            "entries" => {
                let pair = rt.alloc_array(vec![key, JsVal::Object(cid)]);
                out.push(JsVal::Object(pair));
            }
            _ => out.push(JsVal::Object(cid)),
        }
    }
    Ok(JsVal::Object(rt.alloc_iterator(out)))
}

fn unparsed_entries(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    unparsed_iter(rt, this, "entries")
}
fn unparsed_keys(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    unparsed_iter(rt, this, "keys")
}
fn unparsed_values(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    unparsed_iter(rt, this, "values")
}
fn unparsed_for_each(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(&JsVal::Object(cb)) = args.first() else {
        return Err(rt.throw_str("TypeError: callback is not a function"));
    };
    let receiver = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let value = take_value(rt, &this)?;
    let StyleValue::Unparsed(items) = value else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    for (index, item) in items.into_iter().enumerate() {
        let item_js = match item {
            UnparsedItem::Str(s) => JsVal::str(s),
            UnparsedItem::Var { variable, fallback } => {
                to_js(rt, StyleValue::Variable { variable, fallback })
            }
        };
        rt.call_function(
            cb,
            receiver.clone(),
            &[item_js, JsVal::Number(index as f64), this.clone()],
        )?;
    }
    Ok(JsVal::Undefined)
}

fn transform_entries(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transform_iter(rt, this, "entries")
}
fn transform_keys(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transform_iter(rt, this, "keys")
}
fn transform_values(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    transform_iter(rt, this, "values")
}
fn transform_for_each(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(&JsVal::Object(cb)) = args.first() else {
        return Err(rt.throw_str("TypeError: callback is not a function"));
    };
    let receiver = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let items = transform_ids(rt, &this)?;
    for (index, cid) in items.into_iter().enumerate() {
        rt.call_function(
            cb,
            receiver.clone(),
            &[JsVal::Object(cid), JsVal::Number(index as f64), this.clone()],
        )?;
    }
    Ok(JsVal::Undefined)
}

fn position_get(rt: &mut JsRuntime, this: JsVal, key: &str) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Position { x, y } => {
            if key == "x" {
                Ok(to_js(rt, (*x).clone()))
            } else {
                Ok(to_js(rt, (*y).clone()))
            }
        }
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn position_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], key: &str) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let value = strict_numeric_from_js(rt, raw)?;
    let current = take_value(rt, &this)?;
    let StyleValue::Position { x, y } = current else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let next = if key == "x" {
        StyleValue::Position { x: Box::new(value), y }
    } else {
        StyleValue::Position { x, y: Box::new(value) }
    };
    set_value_slot(rt, &this, next)?;
    Ok(JsVal::Undefined)
}

fn position_get_x(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    position_get(rt, this, "x")
}
fn position_get_y(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    position_get(rt, this, "y")
}
fn position_set_x(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    position_set(rt, this, args, "x")
}
fn position_set_y(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    position_set(rt, this, args, "y")
}

fn component_property_get(rt: &mut JsRuntime, this: JsVal, key: &str) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    let out = match (value, key) {
        (StyleValue::Translate { x, .. }, "x") => (*x).clone(),
        (StyleValue::Translate { y, .. }, "y") => (*y).clone(),
        (StyleValue::Translate { z, .. }, "z") => (*z).clone(),
        (StyleValue::Rotate { x, .. }, "x") => (*x).clone(),
        (StyleValue::Rotate { y, .. }, "y") => (*y).clone(),
        (StyleValue::Rotate { z, .. }, "z") => (*z).clone(),
        (StyleValue::Rotate { angle, .. }, "angle") => (*angle).clone(),
        (StyleValue::Scale { x, .. }, "x") => (*x).clone(),
        (StyleValue::Scale { y, .. }, "y") => (*y).clone(),
        (StyleValue::Scale { z, .. }, "z") => (*z).clone(),
        (StyleValue::Skew { ax, .. }, "ax") => (*ax).clone(),
        (StyleValue::Skew { ay, .. }, "ay") => (*ay).clone(),
        (StyleValue::Perspective { length }, "length") => (*length).clone(),
        (StyleValue::Matrix { m, is_2d }, "matrix") => {
            return Ok(crate::geometry::matrix_obj(
                rt,
                Matrix { m, is_2d },
                false,
            ));
        }
        _ => return Err(rt.throw_str("TypeError: Illegal invocation")),
    };
    if let JsVal::Object(obj_id) = this {
        if let Some(hkey) = component_slot_key(key)
            && let Some(slot_val) = rt.get_hidden(obj_id, hkey)
        {
            return Ok(slot_val);
        }
        let js = to_js(rt, out);
        if let JsVal::Object(num_id) = js {
            bind_component_slot(rt, obj_id, key, num_id);
        }
        return Ok(js);
    }
    Ok(to_js(rt, out))
}

fn component_property_set(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    key: &str,
) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let current = take_value(rt, &this)?;
    if matches!(&current, StyleValue::Matrix { .. }) && key == "matrix" {
        let matrix = geometry_matrix_arg(rt, raw)?;
        set_value_slot(
            rt,
            &this,
            StyleValue::Matrix { m: matrix.m, is_2d: matrix.is_2d },
        )?;
        return Ok(JsVal::Undefined);
    }
    let (num_id, value) = ensure_numeric_obj(
        rt,
        Some(raw),
        unit_value(0.0, "number"),
        key == "angle",
    )?;
    let next = match (current, key) {
        (StyleValue::Translate { y, z, .. }, "x") => StyleValue::Translate { x: Box::new(value), y, z },
        (StyleValue::Translate { x, z, .. }, "y") => StyleValue::Translate { x, y: Box::new(value), z },
        (StyleValue::Translate { x, y, .. }, "z") => StyleValue::Translate { x, y, z: Box::new(value) },
        (StyleValue::Rotate { y, z, angle, .. }, "x") => StyleValue::Rotate { x: Box::new(value), y, z, angle },
        (StyleValue::Rotate { x, z, angle, .. }, "y") => StyleValue::Rotate { x, y: Box::new(value), z, angle },
        (StyleValue::Rotate { x, y, angle, .. }, "z") => StyleValue::Rotate { x, y, z: Box::new(value), angle },
        (StyleValue::Rotate { x, y, z, .. }, "angle") => StyleValue::Rotate { x, y, z, angle: Box::new(value) },
        (StyleValue::Scale { y, z, .. }, "x") => StyleValue::Scale { x: Box::new(value), y, z },
        (StyleValue::Scale { x, z, .. }, "y") => StyleValue::Scale { x, y: Box::new(value), z },
        (StyleValue::Scale { x, y, .. }, "z") => StyleValue::Scale { x, y, z: Box::new(value) },
        (StyleValue::Skew { ay, .. }, "ax") => StyleValue::Skew { ax: Box::new(value), ay },
        (StyleValue::Skew { ax, .. }, "ay") => StyleValue::Skew { ax, ay: Box::new(value) },
        (StyleValue::Perspective { .. }, "length") => StyleValue::Perspective { length: Box::new(value) },
        _ => return Err(rt.throw_str("TypeError: Illegal invocation")),
    };
    set_value_slot(rt, &this, next)?;
    if let JsVal::Object(obj_id) = this {
        bind_component_slot(rt, obj_id, key, num_id);
    }
    Ok(JsVal::Undefined)
}

macro_rules! component_getters {
    ($($fname:ident => $key:literal),* $(,)?) => {
        $(fn $fname(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
            component_property_get(rt, this, $key)
        })*
    };
}
macro_rules! component_setters {
    ($($fname:ident => $key:literal),* $(,)?) => {
        $(fn $fname(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
            component_property_set(rt, this, args, $key)
        })*
    };
}
component_getters!(
    translate_get_x => "x",
    translate_get_y => "y",
    translate_get_z => "z",
    rotate_get_x => "x",
    rotate_get_y => "y",
    rotate_get_z => "z",
    rotate_get_angle => "angle",
    scale_get_x => "x",
    scale_get_y => "y",
    scale_get_z => "z",
    skew_get_ax => "ax",
    skew_get_ay => "ay",
    perspective_get_length => "length",
    matrix_get_matrix => "matrix",
);
component_setters!(
    translate_set_x => "x",
    translate_set_y => "y",
    translate_set_z => "z",
    rotate_set_x => "x",
    rotate_set_y => "y",
    rotate_set_z => "z",
    rotate_set_angle => "angle",
    scale_set_x => "x",
    scale_set_y => "y",
    scale_set_z => "z",
    skew_set_ax => "ax",
    skew_set_ay => "ay",
    perspective_set_length => "length",
);

fn matrix_set_matrix(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    component_property_set(rt, this, args, "matrix")
}

fn component_is_2d_get(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    Ok(JsVal::Bool(component_is_2d(&value)))
}

fn component_to_matrix(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    let matrix = transform_matrix(&value)
        .ok_or_else(|| rt.throw_str("TypeError: Cannot convert transform to matrix"))?;
    Ok(crate::geometry::matrix_obj(rt, matrix, false))
}

fn transform_get_is_2d(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    let StyleValue::TransformList(items) = value else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    Ok(JsVal::Bool(items.iter().all(component_is_2d)))
}

fn transform_to_matrix(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let value = take_value(rt, &this)?;
    let StyleValue::TransformList(items) = value else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    let mut matrix = Matrix::default();
    for item in &items {
        matrix = matrix
            * component_matrix(item)
                .ok_or_else(|| rt.throw_str("TypeError: Cannot convert transform to matrix"))?;
    }
    Ok(crate::geometry::matrix_obj(rt, matrix, false))
}

fn variable_get_variable(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Variable { variable, .. } => Ok(JsVal::str(variable)),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn variable_set_variable(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let variable = rt.checked_text(raw)?.to_string();
    if !ferrum_css::registered::valid_custom_property_name(&variable) {
        return Err(rt.throw_str("TypeError: Invalid custom property name"));
    }
    let current = take_value(rt, &this)?;
    let StyleValue::Variable { fallback, .. } = current else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    set_value_slot(rt, &this, StyleValue::Variable { variable, fallback })?;
    Ok(JsVal::Undefined)
}

fn variable_get_fallback(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    match take_value(rt, &this)? {
        StyleValue::Variable { fallback: Some(items), .. } => {
            Ok(to_js(rt, StyleValue::Unparsed(items)))
        }
        StyleValue::Variable { fallback: None, .. } => Ok(JsVal::Null),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

// ---------------------------------------------------------------------------
// StylePropertyMap
// ---------------------------------------------------------------------------

fn map_size(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let (node, computed) = map_receiver(rt, &this)?;
    Ok(JsVal::Number(map_entries(rt, node, computed).len() as f64))
}

fn map_get(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (node, computed) = map_receiver(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let prop = property_name(rt, raw)?;
    let text = if computed {
        declarations::computed_value(rt, node, &prop)
    } else {
        declarations::inline_value(rt, node, &prop)
    };
    if text.is_empty() {
        return Ok(JsVal::Undefined);
    }
    let first = split_list_values(&prop, &text)
        .into_iter()
        .next()
        .unwrap_or(&text);
    Ok(value_to_js_for_property(rt, &prop, first, computed))
}

fn map_get_all(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (node, computed) = map_receiver(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let prop = property_name(rt, raw)?;
    let text = if computed {
        declarations::computed_value(rt, node, &prop)
    } else {
        declarations::inline_value(rt, node, &prop)
    };
    let items: Vec<JsVal> = if text.is_empty() {
        Vec::new()
    } else {
        split_list_values(&prop, &text)
            .into_iter()
            .map(|part| value_to_js_for_property(rt, &prop, part, computed))
            .collect()
    };
    Ok(JsVal::Object(rt.alloc_array(items)))
}

fn map_has(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let (node, computed) = map_receiver(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let prop = property_name(rt, raw)?;
    let text = if computed {
        declarations::computed_value(rt, node, &prop)
    } else {
        declarations::inline_value(rt, node, &prop)
    };
    Ok(JsVal::Bool(!text.is_empty()))
}

fn map_sequence(rt: &mut JsRuntime, this: JsVal, kind: &str) -> Result<JsVal, JsVal> {
    let (node, computed) = map_receiver(rt, &this)?;
    let entries = map_entries(rt, node, computed);
    let mut out = Vec::with_capacity(entries.len());
    for (key, text) in entries {
        match kind {
            "keys" => out.push(JsVal::str(key)),
            "entries" => {
                let values = map_entry_values(rt, node, &key, &text, computed);
                let arr = rt.alloc_array(values);
                let pair = rt.alloc_array(vec![JsVal::str(key), JsVal::Object(arr)]);
                out.push(JsVal::Object(pair));
            }
            "values" => {
                let values = map_entry_values(rt, node, &key, &text, computed);
                out.push(JsVal::Object(rt.alloc_array(values)));
            }
            _ => unreachable!("unsupported StylePropertyMap sequence kind: {kind}"),
        }
    }
    Ok(JsVal::Object(rt.alloc_iterator(out)))
}

fn map_entries_js(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    map_sequence(rt, this, "entries")
}
fn map_keys_js(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    map_sequence(rt, this, "keys")
}
fn map_values_js(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    map_sequence(rt, this, "values")
}

fn map_for_each(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(&JsVal::Object(cb)) = args.first() else {
        return Err(rt.throw_str("TypeError: callback is not a function"));
    };
    let receiver = args.get(1).cloned().unwrap_or(JsVal::Undefined);
    let (node, computed) = map_receiver(rt, &this)?;
    let entries = map_entries(rt, node, computed);
    for (key, text) in entries {
        let values = map_entry_values(rt, node, &key, &text, computed);
        let values_arr = JsVal::Object(rt.alloc_array(values));
        rt.call_function(
            cb,
            receiver.clone(),
            &[values_arr, JsVal::str(key), this.clone()],
        )?;
    }
    Ok(JsVal::Undefined)
}

fn map_set(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = inline_map_receiver(rt, &this)?;
    let Some(prop_val) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 1 present."));
    }
    let prop = property_name(rt, prop_val)?;
    if args.len() > 2 && !is_appendable_property(&prop) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'set' on 'StylePropertyMap': Property does not support multiple values",
        ));
    }
    let mut parts = Vec::with_capacity(args.len() - 1);
    for value in &args[1..] {
        parts.push(convert_style_value_arg(rt, &prop, value)?);
    }
    let text = parts.join(append_separator(&prop));
    declarations::update(rt, node, &prop, &text, "");
    Ok(JsVal::Undefined)
}

fn map_append(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = inline_map_receiver(rt, &this)?;
    let Some(prop_val) = args.first() else {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 0 present."));
    };
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: 2 arguments required, but only 1 present."));
    }
    let prop = property_name(rt, prop_val)?;
    if !is_appendable_property(&prop) {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'append' on 'StylePropertyMap': Property does not support multiple values",
        ));
    }
    let mut parts = Vec::with_capacity(args.len() - 1);
    for value in &args[1..] {
        parts.push(convert_style_value_arg(rt, &prop, value)?);
    }
    let text = parts.join(append_separator(&prop));
    let existing = declarations::inline_value(rt, node, &prop);
    let combined = if existing.trim().is_empty() {
        text
    } else {
        format!("{}{}{}", existing.trim(), append_separator(&prop), text)
    };
    declarations::update(rt, node, &prop, &combined, "");
    Ok(JsVal::Undefined)
}

fn map_delete(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = inline_map_receiver(rt, &this)?;
    let Some(raw) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required, but only 0 present."));
    };
    let prop = property_name(rt, raw)?;
    declarations::update(rt, node, &prop, "", "");
    Ok(JsVal::Undefined)
}

fn map_clear(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let node = inline_map_receiver(rt, &this)?;
    declarations::set(rt, node, "cssText", &JsVal::str(""));
    Ok(JsVal::Undefined)
}

fn attribute_style_map(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(node) = web_apis::unwrap_dom_node(rt, &this)
        .filter(|&n| rt.doc.as_element(n).is_some())
    else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    Ok(element_maps::cached(rt, node, "StylePropertyMap"))
}

fn computed_style_map(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(node) = web_apis::unwrap_dom_node(rt, &this)
        .filter(|&n| rt.doc.as_element(n).is_some())
    else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    Ok(element_maps::cached(rt, node, "StylePropertyMapReadOnly"))
}

// ---------------------------------------------------------------------------
// CSS.registerProperty
// ---------------------------------------------------------------------------

fn register_property(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(desc) = args
        .first()
        .filter(|value| matches!(value, JsVal::Object(_)))
    else {
        return Err(rt.throw_str(
            "TypeError: Failed to execute 'registerProperty' on 'CSS': 1 argument required",
        ));
    };
    let name_val = rt.get_prop(desc, "name")?;
    let syntax_val = rt.get_prop(desc, "syntax")?;
    let inherits_val = rt.get_prop(desc, "inherits")?;
    if matches!(name_val, JsVal::Undefined) {
        return Err(rt.throw_str(
            "TypeError: Failed to read the 'name' property from 'PropertyDefinition': Required member is undefined.",
        ));
    }
    if matches!(syntax_val, JsVal::Undefined) {
        return Err(rt.throw_str(
            "TypeError: Failed to read the 'syntax' property from 'PropertyDefinition': Required member is undefined.",
        ));
    }
    if matches!(inherits_val, JsVal::Undefined) {
        return Err(rt.throw_str(
            "TypeError: Failed to read the 'inherits' property from 'PropertyDefinition': Required member is undefined.",
        ));
    }
    let name = rt.checked_text(&name_val)?.to_string();
    let syntax_raw = rt.checked_text(&syntax_val)?.to_string();
    let inherits = inherits_val.to_bool();
    let initial_val = rt.get_prop(desc, "initialValue")?;
    let initial = if matches!(initial_val, JsVal::Undefined) {
        None
    } else {
        Some(rt.checked_text(&initial_val)?.to_string())
    };
    if !ferrum_css::registered::valid_custom_property_name(&name) {
        return Err(dom_error(
            rt,
            "SyntaxError",
            "Custom property names must start with '--'.",
        ));
    }
    let Some(syntax) = ferrum_css::registered::canonical_syntax(&syntax_raw) else {
        return Err(dom_error(
            rt,
            "SyntaxError",
            "The syntax provided is not a valid custom property syntax.",
        ));
    };
    if initial.is_none() && syntax != "*" {
        return Err(dom_error(
            rt,
            "SyntaxError",
            "An initial value must be provided if the syntax is not '*'",
        ));
    }
    if let Some(value) = initial.as_deref()
        && (!ferrum_css::registered::is_computationally_independent(&syntax, value)
            || ferrum_css::registered::compute_value(
                &syntax,
                value,
                ferrum_css::UnitContext::default(),
            )
            .is_none())
    {
        return Err(dom_error(
            rt,
            "SyntaxError",
            "The initial value provided does not parse for the given syntax.",
        ));
    }
    let doc_root = rt.current_doc_root();
    if rt
        .doc
        .css_property_registry
        .get(&doc_root)
        .is_some_and(|map| map.contains_key(&name))
    {
        return Err(dom_error(
            rt,
            "InvalidModificationError",
            "The name provided has already been registered.",
        ));
    }
    rt.doc
        .css_property_registry
        .entry(doc_root)
        .or_default()
        .insert(
            name.clone(),
            RegisteredProperty { name, syntax, inherits, initial_value: initial },
        );
    rt.doc.mark_dirty();
    rt.view.cascade.invalidate_property_registry();
    rt.view.fallback_styles.clear();
    rt.view.fallback_key = None;
    rt.dom_mutated = true;
    Ok(JsVal::Undefined)
}

// ---------------------------------------------------------------------------
// Interface installation
// ---------------------------------------------------------------------------

fn new_interface(
    rt: &mut JsRuntime,
    name: &'static str,
    parent: Option<ObjId>,
    ctor: NativeFn,
) -> (ObjId, ObjId) {
    let proto = rt.alloc_obj(
        Some(parent.unwrap_or(rt.object_proto)),
        ObjectKind::Ordinary,
    );
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(name));
    let ctor_obj = rt.alloc_native_fn(name, ctor);
    rt.set_hidden(ctor_obj, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor_obj));
    rt.set_global(name, JsVal::Object(ctor_obj));
    rt.dom_interfaces.insert(name, proto);
    (ctor_obj, proto)
}

fn accessor_get(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    name: &'static str,
    f: NativeFn,
) {
    let getter = rt.alloc_native_fn(name, f);
    rt.heap[getter.0].constructible = false;
    rt.heap[proto.0].accessor(key, getter, true, true);
}

fn accessor_set(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    name: &'static str,
    f: NativeFn,
) {
    let setter = rt.alloc_native_fn(name, f);
    rt.heap[setter.0].constructible = false;
    rt.heap[proto.0].accessor(key, setter, false, true);
}

fn accessor(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &str,
    name: &'static str,
    f: NativeFn,
) {
    accessor_get(rt, proto, key, name, f);
}

fn set_css_fn(rt: &mut JsRuntime, css: ObjId, name: &'static str, f: NativeFn, arity: u8) {
    let id = rt.alloc_native_fn(name, f);
    rt.heap[id.0].constructible = false;
    rt.heap[id.0].native_length = arity;
    rt.set_prop_raw(css, name, JsVal::Object(id));
}

macro_rules! unit_factory {
    ($($fname:ident => ($jsname:literal, $unit:literal)),* $(,)?) => {
        $(fn $fname(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
            let raw = args.first().cloned().unwrap_or(JsVal::Undefined);
            let n = rt.number_checked(&raw)?;
            if !n.is_finite() {
                return Err(rt.throw_str("TypeError: The provided double value is non-finite."));
            }
            Ok(to_js(rt, unit_value(n, $unit)))
        })*
        fn install_unit_factories(rt: &mut JsRuntime, css: ObjId) {
            $(set_css_fn(rt, css, $jsname, $fname, 1);)*
        }
    };
}

unit_factory!(
    unit_px => ("px", "px"),
    unit_cm => ("cm", "cm"),
    unit_mm => ("mm", "mm"),
    unit_q => ("Q", "q"),
    unit_in => ("in", "in"),
    unit_pt => ("pt", "pt"),
    unit_pc => ("pc", "pc"),
    unit_em => ("em", "em"),
    unit_rem => ("rem", "rem"),
    unit_ex => ("ex", "ex"),
    unit_ch => ("ch", "ch"),
    unit_cap => ("cap", "cap"),
    unit_rcap => ("rcap", "rcap"),
    unit_rch => ("rch", "rch"),
    unit_rex => ("rex", "rex"),
    unit_ric => ("ric", "ric"),
    unit_ic => ("ic", "ic"),
    unit_lh => ("lh", "lh"),
    unit_rlh => ("rlh", "rlh"),
    unit_vw => ("vw", "vw"),
    unit_vh => ("vh", "vh"),
    unit_vmin => ("vmin", "vmin"),
    unit_vmax => ("vmax", "vmax"),
    unit_vb => ("vb", "vb"),
    unit_vi => ("vi", "vi"),
    unit_svw => ("svw", "svw"),
    unit_svh => ("svh", "svh"),
    unit_svmin => ("svmin", "svmin"),
    unit_svmax => ("svmax", "svmax"),
    unit_svb => ("svb", "svb"),
    unit_svi => ("svi", "svi"),
    unit_lvw => ("lvw", "lvw"),
    unit_lvh => ("lvh", "lvh"),
    unit_lvmin => ("lvmin", "lvmin"),
    unit_lvmax => ("lvmax", "lvmax"),
    unit_lvb => ("lvb", "lvb"),
    unit_lvi => ("lvi", "lvi"),
    unit_dvw => ("dvw", "dvw"),
    unit_dvh => ("dvh", "dvh"),
    unit_dvmin => ("dvmin", "dvmin"),
    unit_dvmax => ("dvmax", "dvmax"),
    unit_dvb => ("dvb", "dvb"),
    unit_dvi => ("dvi", "dvi"),
    unit_cqw => ("cqw", "cqw"),
    unit_cqh => ("cqh", "cqh"),
    unit_cqi => ("cqi", "cqi"),
    unit_cqb => ("cqb", "cqb"),
    unit_cqmin => ("cqmin", "cqmin"),
    unit_cqmax => ("cqmax", "cqmax"),
    unit_deg => ("deg", "deg"),
    unit_grad => ("grad", "grad"),
    unit_rad => ("rad", "rad"),
    unit_turn => ("turn", "turn"),
    unit_s => ("s", "s"),
    unit_ms => ("ms", "ms"),
    unit_hz => ("Hz", "hz"),
    unit_khz => ("kHz", "khz"),
    unit_dpi => ("dpi", "dpi"),
    unit_dpcm => ("dpcm", "dpcm"),
    unit_dppx => ("dppx", "dppx"),
    unit_fr => ("fr", "fr"),
    unit_number => ("number", "number"),
    unit_percent => ("percent", "percent"),
);

pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, style_value) = new_interface(rt, "CSSStyleValue", None, illegal_ctor);
    let (_, keyword) = new_interface(rt, "CSSKeywordValue", Some(style_value), css_keyword_ctor);
    let (_, numeric) = new_interface(rt, "CSSNumericValue", Some(style_value), illegal_ctor);
    let (_, unit) = new_interface(rt, "CSSUnitValue", Some(numeric), css_unit_ctor);
    let (_, math_value) = new_interface(rt, "CSSMathValue", Some(numeric), illegal_ctor);
    let (_, math_sum) = new_interface(rt, "CSSMathSum", Some(math_value), css_math_sum_ctor);
    let (_, math_product) =
        new_interface(rt, "CSSMathProduct", Some(math_value), css_math_product_ctor);
    let (_, math_min) = new_interface(rt, "CSSMathMin", Some(math_value), css_math_min_ctor);
    let (_, math_max) = new_interface(rt, "CSSMathMax", Some(math_value), css_math_max_ctor);
    let (_, math_negate) =
        new_interface(rt, "CSSMathNegate", Some(math_value), css_math_negate_ctor);
    let (_, math_invert) =
        new_interface(rt, "CSSMathInvert", Some(math_value), css_math_invert_ctor);
    let (_, var_ref) = new_interface(rt, "CSSVariableReferenceValue", None, css_variable_ctor);
    let (_, unparsed) =
        new_interface(rt, "CSSUnparsedValue", Some(style_value), css_unparsed_ctor);
    let (_, _image) = new_interface(rt, "CSSImageValue", Some(style_value), illegal_ctor);
    let (_, position) = new_interface(rt, "CSSPositionValue", Some(style_value), css_position_ctor);
    let (_, transform_value) =
        new_interface(rt, "CSSTransformValue", Some(style_value), transform_value_ctor);
    let (_, transform_component) =
        new_interface(rt, "CSSTransformComponent", None, illegal_ctor);
    let (_, translate) =
        new_interface(rt, "CSSTranslate", Some(transform_component), css_translate_ctor);
    let (_, rotate) = new_interface(rt, "CSSRotate", Some(transform_component), css_rotate_ctor);
    let (_, scale) = new_interface(rt, "CSSScale", Some(transform_component), css_scale_ctor);
    let (_, skew) = new_interface(rt, "CSSSkew", Some(transform_component), css_skew_ctor);
    let (_, perspective) =
        new_interface(rt, "CSSPerspective", Some(transform_component), css_perspective_ctor);
    let (_, matrix_component) =
        new_interface(rt, "CSSMatrixComponent", Some(transform_component), css_matrix_ctor);
    let (_, map_ro) = new_interface(rt, "StylePropertyMapReadOnly", None, illegal_ctor);
    let (_, map) = new_interface(rt, "StylePropertyMap", Some(map_ro), illegal_ctor);

    // CSSStyleValue
    rt.set_native_method(style_value, "toString", style_value_to_string);
    let ctor = rt.heap[style_value.0].props["constructor"].value.clone();
    if let JsVal::Object(ctor_id) = ctor {
        rt.set_native_method(ctor_id, "parse", css_style_value_parse);
        rt.set_native_method(ctor_id, "parseAll", css_style_value_parse_all);
    }

    // CSSKeywordValue
    accessor_get(rt, keyword, "value", "value", keyword_get_value);
    accessor_set(rt, keyword, "value", "set value", keyword_set_value);

    // CSSNumericValue
    let ctor = rt.heap[numeric.0].props["constructor"].value.clone();
    if let JsVal::Object(ctor_id) = ctor {
        rt.set_native_method(ctor_id, "parse", css_numeric_parse);
    }
    let numeric_methods: [(&'static str, NativeFn); 10] = [
        ("add", numeric_add),
        ("sub", numeric_sub),
        ("mul", numeric_mul),
        ("div", numeric_div),
        ("equals", numeric_equals),
        ("to", numeric_to),
        ("toSum", numeric_to_sum),
        ("min", numeric_min),
        ("max", numeric_max),
        ("type", numeric_type),
    ];
    for (name, func) in numeric_methods {
        rt.set_native_method(numeric, name, func);
    }

    // CSSUnitValue
    accessor(rt, unit, "value", "value", unit_get_value);
    accessor_set(rt, unit, "value", "set value", unit_set_value);
    accessor_get(rt, unit, "unit", "unit", unit_get_unit);

    // CSSMathValue
    accessor_get(rt, math_value, "operator", "operator", math_get_operator);
    for proto in [math_sum, math_product, math_min, math_max] {
        accessor_get(rt, proto, "values", "values", math_get_values);
    }
    for proto in [math_negate, math_invert] {
        accessor_get(rt, proto, "value", "value", math_get_value);
    }

    // CSSVariableReferenceValue
    accessor(rt, var_ref, "variable", "variable", variable_get_variable);
    accessor_set(rt, var_ref, "variable", "set variable", variable_set_variable);
    accessor_get(rt, var_ref, "fallback", "fallback", variable_get_fallback);

    // CSSUnparsedValue
    accessor_get(rt, unparsed, "length", "length", unparsed_length);
    rt.set_native_method(unparsed, "entries", unparsed_entries);
    rt.set_native_method(unparsed, "keys", unparsed_keys);
    rt.set_native_method(unparsed, "values", unparsed_values);
    rt.set_native_method(unparsed, "forEach", unparsed_for_each);
    rt.set_native_method(unparsed, "@@iterator", unparsed_values);

    // CSSPositionValue
    accessor(rt, position, "x", "x", position_get_x);
    accessor_set(rt, position, "x", "set x", position_set_x);
    accessor(rt, position, "y", "y", position_get_y);
    accessor_set(rt, position, "y", "set y", position_set_y);

    // CSSTransformComponent
    accessor_get(rt, transform_component, "is2D", "is2D", component_is_2d_get);
    rt.set_native_method(transform_component, "toMatrix", component_to_matrix);
    rt.set_native_method(transform_component, "toString", style_value_to_string);

    // Transform subclasses
    accessor(rt, translate, "x", "x", translate_get_x);
    accessor_set(rt, translate, "x", "set x", translate_set_x);
    accessor(rt, translate, "y", "y", translate_get_y);
    accessor_set(rt, translate, "y", "set y", translate_set_y);
    accessor(rt, translate, "z", "z", translate_get_z);
    accessor_set(rt, translate, "z", "set z", translate_set_z);
    accessor(rt, rotate, "x", "x", rotate_get_x);
    accessor_set(rt, rotate, "x", "set x", rotate_set_x);
    accessor(rt, rotate, "y", "y", rotate_get_y);
    accessor_set(rt, rotate, "y", "set y", rotate_set_y);
    accessor(rt, rotate, "z", "z", rotate_get_z);
    accessor_set(rt, rotate, "z", "set z", rotate_set_z);
    accessor(rt, rotate, "angle", "angle", rotate_get_angle);
    accessor_set(rt, rotate, "angle", "set angle", rotate_set_angle);
    accessor(rt, scale, "x", "x", scale_get_x);
    accessor_set(rt, scale, "x", "set x", scale_set_x);
    accessor(rt, scale, "y", "y", scale_get_y);
    accessor_set(rt, scale, "y", "set y", scale_set_y);
    accessor(rt, scale, "z", "z", scale_get_z);
    accessor_set(rt, scale, "z", "set z", scale_set_z);
    accessor(rt, skew, "ax", "ax", skew_get_ax);
    accessor_set(rt, skew, "ax", "set ax", skew_set_ax);
    accessor(rt, skew, "ay", "ay", skew_get_ay);
    accessor_set(rt, skew, "ay", "set ay", skew_set_ay);
    accessor(rt, perspective, "length", "length", perspective_get_length);
    accessor_set(rt, perspective, "length", "set length", perspective_set_length);
    accessor(rt, matrix_component, "matrix", "matrix", matrix_get_matrix);
    accessor_set(rt, matrix_component, "matrix", "set matrix", matrix_set_matrix);

    // CSSTransformValue
    accessor_get(rt, transform_value, "length", "length", transform_length);
    accessor_get(rt, transform_value, "is2D", "is2D", transform_get_is_2d);
    rt.set_native_method(transform_value, "toMatrix", transform_to_matrix);
    rt.set_native_method(transform_value, "entries", transform_entries);
    rt.set_native_method(transform_value, "keys", transform_keys);
    rt.set_native_method(transform_value, "values", transform_values);
    rt.set_native_method(transform_value, "forEach", transform_for_each);
    rt.set_native_method(transform_value, "@@iterator", transform_values);

    // StylePropertyMapReadOnly
    accessor_get(rt, map_ro, "size", "size", map_size);
    rt.set_native_method(map_ro, "get", map_get);
    rt.set_native_method(map_ro, "getAll", map_get_all);
    rt.set_native_method(map_ro, "has", map_has);
    rt.set_native_method(map_ro, "entries", map_entries_js);
    rt.set_native_method(map_ro, "keys", map_keys_js);
    rt.set_native_method(map_ro, "values", map_values_js);
    rt.set_native_method(map_ro, "forEach", map_for_each);
    rt.set_native_method(map_ro, "@@iterator", map_entries_js);

    // StylePropertyMap
    rt.set_native_method(map, "set", map_set);
    rt.set_native_method(map, "append", map_append);
    rt.set_native_method(map, "delete", map_delete);
    rt.set_native_method(map, "clear", map_clear);

    // Element style maps (HTMLElement, SVGElement, MathMLElement).
    for name in ["HTMLElement", "SVGElement", "MathMLElement"] {
        if let Some(&proto) = rt.dom_interfaces.get(name) {
            accessor_get(rt, proto, "attributeStyleMap", "attributeStyleMap", attribute_style_map);
            rt.set_native_method(proto, "computedStyleMap", computed_style_map);
        }
    }

    // CSS namespace functions.
    let css_ns = match rt.get_prop(&JsVal::Object(rt.global_obj), "CSS") {
        Ok(JsVal::Object(id)) => Some(id),
        _ => None,
    };
    if let Some(css) = css_ns {
        set_css_fn(rt, css, "registerProperty", register_property, 1);
        set_css_fn(rt, css, "parse", css_parse_alias, 2);
        install_unit_factories(rt, css);
    }

    // Web IDL descriptors and interface inheritance.
    crate::web_apis::idl::finish(rt, "CSSStyleValue", None, 0, "parse parseAll", "");
    crate::web_apis::idl::finish(rt, "CSSKeywordValue", Some("CSSStyleValue"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSNumericValue", Some("CSSStyleValue"), 0, "parse equals to toSum", "");
    crate::web_apis::idl::finish(rt, "CSSUnitValue", Some("CSSNumericValue"), 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathValue", Some("CSSNumericValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathSum", Some("CSSMathValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathProduct", Some("CSSMathValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathMin", Some("CSSMathValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathMax", Some("CSSMathValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathNegate", Some("CSSMathValue"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSMathInvert", Some("CSSMathValue"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSVariableReferenceValue", None, 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSUnparsedValue", Some("CSSStyleValue"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSImageValue", Some("CSSStyleValue"), 0, "", "");
    crate::web_apis::idl::finish(rt, "CSSPositionValue", Some("CSSStyleValue"), 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSTransformValue", Some("CSSStyleValue"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSTransformComponent", None, 0, "toMatrix", "");
    crate::web_apis::idl::finish(rt, "CSSTranslate", Some("CSSTransformComponent"), 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSRotate", Some("CSSTransformComponent"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSScale", Some("CSSTransformComponent"), 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSSkew", Some("CSSTransformComponent"), 2, "", "");
    crate::web_apis::idl::finish(rt, "CSSPerspective", Some("CSSTransformComponent"), 1, "", "");
    crate::web_apis::idl::finish(rt, "CSSMatrixComponent", Some("CSSTransformComponent"), 1, "", "");
    crate::web_apis::idl::finish(rt, "StylePropertyMapReadOnly", None, 0, "get getAll has", "");
    crate::web_apis::idl::finish(rt, "StylePropertyMap", Some("StylePropertyMapReadOnly"), 0, "set append delete", "");
}
