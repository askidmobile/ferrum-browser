//! Typed CSS math. Fold absolute units at computed-value time. Keep
//! percentages relative to the actual containing block until layout.
//! https://www.w3.org/TR/css-values-4/#calc-syntax
use super::{LengthVal, UnitContext, parse_single_dim};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq)]
pub enum Expression {
    Sum(Vec<(f32, LengthVal)>),
    Extremum {
        maximum: bool,
        values: Vec<LengthVal>,
    },
    Absolute(LengthVal),
}

impl Expression {
    pub(super) fn resolve(&self, base: f32) -> Option<f32> {
        let result = match self {
            Self::Sum(items) => items
                .iter()
                .try_fold(0., |sum, (k, item)| Some(sum + item.resolve(base)? * k))?,
            Self::Extremum { maximum, values } => {
                let mut a = values.first()?.resolve(base)?;
                for item in &values[1..] {
                    let b = item.resolve(base)?;
                    a = if *maximum { a.max(b) } else { a.min(b) };
                }
                a
            }
            Self::Absolute(a) => a.resolve(base)?.abs(),
        };
        result.is_finite().then_some(result)
    }
    pub fn css_text(&self) -> String {
        let show = |v: &LengthVal| match v {
            LengthVal::Px(p) => format!("{p}px"),
            LengthVal::Percent(n) => format!("{n}%"),
            LengthVal::Calc { px, percent } => {
                if *px >= 0.0 {
                    format!("calc({percent}% + {px}px)")
                } else {
                    format!("calc({percent}% - {}px)", -*px)
                }
            }
            LengthVal::Math(m) => m.css_text(),
            _ => String::new(),
        };
        match self {
            Self::Extremum { maximum, values } => format!(
                "{}({})",
                if *maximum { "max" } else { "min" },
                values.iter().map(show).collect::<Vec<_>>().join(", ")
            ),
            Self::Sum(items) => format!(
                "calc({})",
                items
                    .iter()
                    .map(|(k, v)| format!("{k} * {}", show(v)))
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            Self::Absolute(v) => format!("abs({})", show(v)),
        }
    }
}

#[derive(Debug)]
enum Value {
    Number(f32),
    Dim(LengthVal),
}
impl Value {
    fn scalar(n: f32) -> Option<Self> {
        n.is_finite().then_some(Self::Number(n))
    }
    fn parts(px: f32, percent: f32, has_percentage: bool) -> Option<Self> {
        if !px.is_finite() || !percent.is_finite() {
            return None;
        }
        // A zero percentage in a mixed expression still needs a basis
        // during cyclic intrinsic sizing (e.g. max-width:calc(40px + 0%)).
        Some(Self::Dim(if !has_percentage {
            LengthVal::Px(px)
        } else if px == 0. {
            LengthVal::Percent(percent)
        } else {
            LengthVal::Calc { px, percent }
        }))
    }
    fn math(v: Expression) -> Option<Self> {
        Some(Self::Dim(LengthVal::Math(Arc::new(v))))
    }
    fn scale(self, k: f32) -> Option<Self> {
        if !k.is_finite() {
            return None;
        }
        match self {
            Self::Number(x) => Self::scalar(x * k),
            Self::Dim(v) => match v {
                LengthVal::Px(x) => Self::parts(x * k, 0., false),
                LengthVal::Percent(x) => Self::parts(0., x * k, true),
                LengthVal::Calc { px, percent } => Self::parts(px * k, percent * k, true),
                LengthVal::Math(m) => {
                    if k == 1. {
                        return Some(Self::Dim(LengthVal::Math(m)));
                    }
                    if let Expression::Sum(items) = m.as_ref() {
                        let mut terms = items.clone();
                        for (s, _) in &mut terms {
                            *s *= k;
                            if !s.is_finite() {
                                return None;
                            }
                        }
                        Self::math(Expression::Sum(terms))
                    } else {
                        Self::math(Expression::Sum(vec![(k, LengthVal::Math(m))]))
                    }
                }
                _ => None,
            },
        }
    }
    fn product(self, other: Self, divide: bool) -> Option<Self> {
        match (self, other, divide) {
            (_, Self::Number(0.), true) => None,
            (v, Self::Number(n), _) => v.scale(if divide { 1. / n } else { n }),
            (Self::Number(n), v, false) => v.scale(n),
            (Self::Dim(LengthVal::Px(x)), Self::Dim(LengthVal::Px(y)), true) if y != 0. => {
                Self::scalar(x / y)
            }
            (Self::Dim(LengthVal::Percent(x)), Self::Dim(LengthVal::Percent(y)), true)
                if y != 0. =>
            {
                Self::scalar(x / y)
            }
            _ => None,
        }
    }
    fn add(self, other: Self, sign: f32) -> Option<Self> {
        let (a, b) = match (self, other) {
            (Self::Number(a), Self::Number(b)) => return Self::scalar(a + sign * b),
            (Self::Dim(a), Self::Dim(b)) => (a, b),
            _ => return None,
        };
        let line = |v: &LengthVal| match *v {
            LengthVal::Px(n) => Some((n, 0.)),
            LengthVal::Percent(n) => Some((0., n)),
            LengthVal::Calc { px, percent } => Some((px, percent)),
            _ => None,
        };
        if let (Some((x, y)), Some((u, v))) = (line(&a), line(&b)) {
            let relative = !matches!((&a, &b), (LengthVal::Px(_), LengthVal::Px(_)));
            return Self::parts(x + sign * u, y + sign * v, relative);
        }
        let mut terms = match a {
            LengthVal::Math(m) if matches!(*m, Expression::Sum(_)) => {
                let Expression::Sum(terms) = Arc::unwrap_or_clone(m) else {
                    unreachable!()
                };
                terms
            }
            _ => vec![(1., a)],
        };
        terms.push((sign, b));
        Self::math(Expression::Sum(terms))
    }
    fn extremum(values: Vec<Self>, maximum: bool) -> Option<Self> {
        let choose = if maximum { f32::max } else { f32::min };
        let numeric = matches!(values.first()?, Self::Number(_));
        if numeric {
            let mut nums = values.into_iter().map(|n| {
                if let Self::Number(n) = n {
                    Some(n)
                } else {
                    None
                }
            });
            let first = nums.next()??;
            return Self::scalar(nums.try_fold(first, |best, n| Some(choose(best, n?)))?);
        }
        let dims = values
            .into_iter()
            .map(|v| match v {
                Self::Dim(v) => Some(v),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        if dims.iter().all(|v| matches!(v, LengthVal::Px(_))) {
            return Some(Self::Dim(LengthVal::Px(
                dims.iter().filter_map(|v| v.resolve(0.)).reduce(choose)?,
            )));
        }
        Self::math(Expression::Extremum {
            maximum,
            values: dims,
        })
    }
}

struct Math<'a> {
    rest: &'a str,
    ctx: UnitContext,
    sibling_index: i32,
    allow_huge_numbers: bool,
    budget: usize,
}
impl Math<'_> {
    fn space(&mut self) -> bool {
        let old = self.rest.len();
        self.rest = self.rest.trim_start();
        self.rest.len() < old
    }
    fn take(&mut self, c: char) -> bool {
        if let Some(next) = self.rest.strip_prefix(c) {
            self.rest = next;
            true
        } else {
            false
        }
    }
    fn sum(&mut self, depth: u8) -> Option<Value> {
        let mut value = self.product(depth)?;
        loop {
            let before = self.rest;
            let space = self.space();
            let sign = if self.take('+') {
                1.
            } else if self.take('-') {
                -1.
            } else {
                self.rest = before;
                break;
            };
            if !space || !self.space() {
                return None;
            }
            value = value.add(self.product(depth)?, sign)?;
        }
        Some(value)
    }
    fn product(&mut self, depth: u8) -> Option<Value> {
        let mut value = self.atom(depth)?;
        loop {
            let old = self.rest;
            self.space();
            let divide = if self.take('*') {
                false
            } else if self.take('/') {
                true
            } else {
                self.rest = old;
                break;
            };
            value = value.product(self.atom(depth)?, divide)?;
        }
        Some(value)
    }
    fn atom(&mut self, depth: u8) -> Option<Value> {
        if depth >= 40 || self.budget == 0 {
            return None;
        }
        self.budget -= 1;
        self.space();
        let s = self.rest;
        let func_end = s
            .as_bytes()
            .iter()
            .enumerate()
            .take_while(|&(idx, &b)| {
                b.is_ascii_alphabetic() || (idx > 0 && (b == b'-' || b.is_ascii_digit()))
            })
            .count();
        let func = if func_end > 0 && s.as_bytes().get(func_end) == Some(&b'(') {
            self.rest = &s[func_end..];
            &s[..func_end]
        } else if func_end > 0 && !s[..func_end].contains('-') {
            self.rest = &s[func_end..];
            &s[..func_end]
        } else {
            ""
        };
        if self.take('(') {
            if func.is_empty() || func == "calc" {
                let result = self.sum(depth + 1)?;
                self.space();
                return self.take(')').then_some(result);
            }
            self.space();
            if func == "sibling-index" && self.take(')') {
                return Value::scalar(self.sibling_index.max(1) as f32);
            }
            let mut values = vec![];
            loop {
                values.push(self.sum(depth + 1)?);
                self.space();
                if self.take(')') {
                    break;
                }
                if !self.take(',') {
                    return None;
                }
            }
            return match (func, values.len()) {
                ("min" | "max", _) => Value::extremum(values, func == "max"),
                ("clamp", 3) => {
                    let low = values.remove(0);
                    Value::extremum(vec![low, Value::extremum(values, false)?], true)
                }
                ("abs", 1) => match values.pop()? {
                    Value::Number(n) => Value::scalar(n.abs()),
                    Value::Dim(LengthVal::Px(n)) => Value::parts(n.abs(), 0., false),
                    Value::Dim(v) => Value::math(Expression::Absolute(v)),
                },
                ("sign", 1) => match values.pop()? {
                    Value::Number(n) => Value::scalar(if n == 0. { 0. } else { n.signum() }),
                    Value::Dim(LengthVal::Px(n) | LengthVal::Percent(n)) => {
                        Value::scalar(if n == 0. { 0. } else { n.signum() })
                    }
                    _ => None,
                },
                ("sqrt" | "exp" | "log" | "sin" | "cos" | "tan", 1) => {
                    let Value::Number(n) = values.pop()? else {
                        return None;
                    };
                    Value::scalar(match func {
                        "sqrt" => n.sqrt(),
                        "exp" => n.exp(),
                        "log" => n.ln(),
                        "sin" => n.sin(),
                        "cos" => n.cos(),
                        _ => n.tan(),
                    })
                }
                ("pow" | "log" | "mod" | "rem", 2) => {
                    let Value::Number(b) = values.pop()? else {
                        return None;
                    };
                    let Value::Number(a) = values.pop()? else {
                        return None;
                    };
                    Value::scalar(match func {
                        "pow" => a.powf(b),
                        "log" => a.log(b),
                        "mod" => a - (a / b).floor() * b,
                        _ => a % b,
                    })
                }
                _ => None,
            };
        }
        if !func.is_empty() {
            return match func {
                "pi" => Value::scalar(std::f32::consts::PI),
                "e" => Value::scalar(std::f32::consts::E),
                _ => None,
            };
        }
        let bytes = s.as_bytes();
        let mut i = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
        let first = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1
        }
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1
            }
        }
        if i == first {
            return None;
        }
        if bytes.get(i) == Some(&b'e') {
            let mut j = i + 1;
            j += usize::from(matches!(bytes.get(j), Some(b'+' | b'-')));
            if bytes.get(j).is_some_and(u8::is_ascii_digit) {
                i = j + 1;
                while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1
                }
            }
        }
        let end = i;
        if bytes.get(i) == Some(&b'%') {
            i += 1
        } else {
            while bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                i += 1
            }
        }
        self.rest = &s[i..];
        if end == i {
            if let Ok(n) = s[..i].parse::<f32>() {
                if n.is_finite() {
                    return Value::scalar(n);
                }
            }
            if self.allow_huge_numbers {
                if let Ok(big) = s[..i].parse::<f64>() {
                    let clamped = big.clamp(-1.0e30, 1.0e30) as f32;
                    return Value::scalar(clamped);
                }
            }
            None
        } else {
            Some(Value::Dim(parse_single_dim(&s[..i], self.ctx)?))
        }
    }
}
fn parse(s: &str, ctx: UnitContext) -> Option<Value> {
    parse_ext(s, ctx, 1, false)
}

fn parse_ext(
    s: &str,
    ctx: UnitContext,
    sibling_index: i32,
    allow_huge_numbers: bool,
) -> Option<Value> {
    let mut parser = Math {
        rest: s,
        ctx,
        sibling_index,
        allow_huge_numbers,
        budget: 1024,
    };
    let result = parser.sum(0)?;
    parser.rest.trim().is_empty().then_some(result)
}

pub(super) fn length(s: &str, ctx: UnitContext) -> Option<LengthVal> {
    match parse(s, ctx)? {
        Value::Dim(v) => Some(v),
        Value::Number(0.) => Some(LengthVal::zero()),
        _ => None,
    }
}
pub fn number(s: &str, ctx: UnitContext) -> Option<f32> {
    if let Ok(v) = s.trim().parse::<f32>() {
        return v.is_finite().then_some(v);
    }
    if !s.contains('(') {
        return None;
    }
    match parse(&s.trim().to_ascii_lowercase(), ctx)? {
        Value::Number(n) => Some(n),
        _ => None,
    }
}

/// Evaluates an integer-typed CSS math expression (CSS Values 4 §10.8), rounding half towards
/// `+∞` (`floor(v + 0.5)`) and clamping huge finite/overflowing scalars (e.g. `calc(1e100)`)
/// into `[min_val, max_val]`. Rejects dimensions/percentages and trailing junk.
pub fn integer_with_sibling(
    s: &str,
    ctx: UnitContext,
    sibling_index: i32,
    min_val: i32,
    max_val: i32,
) -> Option<i32> {
    let trimmed = s.trim();
    if let Ok(v) = trimmed.parse::<i32>() {
        return Some(v.clamp(min_val, max_val));
    }
    if !trimmed.contains('(') {
        return None;
    }
    match parse_ext(&trimmed.to_ascii_lowercase(), ctx, sibling_index, true)? {
        Value::Number(n) => {
            let rounded = (n as f64 + 0.5).floor();
            let clamped = rounded.clamp(min_val as f64, max_val as f64) as i32;
            Some(clamped)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn resolve(expr: &str, base: f32) -> Option<f32> {
        super::super::parse_length(expr, UnitContext::default())?.resolve(base)
    }
    #[test]
    fn ratios_and_precedence() {
        assert_eq!(resolve("calc(3 / 4 * 100%)", 840.), Some(630.));
        assert_eq!(resolve("calc(1/2/2*80px + 1em)", 100.), Some(36.));
        assert_eq!(resolve("calc((100% - 2rem) / (2 + 2))", 432.), Some(100.));
        assert_eq!(resolve("calc(-1.5e-1 * -1e3px)", 200.), Some(150.));
        assert_eq!(
            number("calc(36px / 1rem)", UnitContext::default()),
            Some(2.25)
        );
    }
    #[test]
    fn min_max_clamp_keep_their_reference_box() {
        let expr = super::super::parse_length(
            "calc(clamp(64px, 50% - 1em, 300px) + 2px)",
            UnitContext::default(),
        )
        .unwrap();
        assert_eq!(expr.resolve(100.), Some(66.));
        assert_eq!(expr.resolve(400.), Some(186.));
        assert_eq!(expr.resolve(880.), Some(302.));
        assert_eq!(resolve("clamp(100px, 10%, 50px)", 800.), Some(100.));
        assert_eq!(resolve("min(8rem, max(4px, 50%) * 3)", 50.), Some(75.));
    }
    #[test]
    fn reject_malformed_or_ill_typed_calculations() {
        for s in [
            "calc(2px + 3)",
            "calc(10px * 3px)",
            "calc(1rem / 0)",
            "calc(2px+2px)",
            "min(1px,auto)",
            "calc(1e48px)",
            "calc((1px)",
            "calc(2px)junk",
        ] {
            assert_eq!(resolve(s, 10.), None, "{s}");
        }
        assert!(
            resolve(
                &format!("{}1px{}", "calc(".repeat(2000), ")".repeat(2000)),
                42.
            )
            .is_none()
        );
    }
}
