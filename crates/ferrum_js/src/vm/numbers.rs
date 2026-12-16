//! Decimal formatting for the Number methods. ECMA-262 rounds the exact
//! binary64 value, with halfway cases going towards the greater magnitude.
//! Intl uses the shortest decimal representation as its input instead.
use super::*;
type Value = Result<JsVal, JsVal>;

#[derive(Clone, Debug)]
pub(crate) struct Decimal {
    // Significant ASCII digits. 'exponent' is the position of the first
    // digit relative to the units place. Zero has one digit and exponent 0.
    pub(crate) digits: Vec<u8>,
    pub(crate) exponent: i32,
}
impl Decimal {
    pub(crate) fn raw(s: &str) -> Self {
        let (coefficient, scale) = s
            .split_once(['e', 'E'])
            .map_or((s, 0), |(a, b)| (a, b.parse::<i32>().unwrap_or(0)));
        let point = coefficient.find('.').unwrap_or(coefficient.len());
        let mut digits: Vec<_> = coefficient.bytes().filter(|b| b.is_ascii_digit()).collect();
        let Some(start) = digits.iter().position(|&b| b != b'0') else {
            return Self {
                digits: vec![b'0'],
                exponent: 0,
            };
        };
        let exponent = (point as i32 - start as i32 - 1).saturating_add(scale);
        digits.drain(..start);
        while digits.last() == Some(&b'0') {
            digits.pop();
        }
        Self { digits, exponent }
    }
    fn exact(n: f64) -> Self {
        if n == 0.0 {
            return Self::raw("0");
        }
        let bits = n.abs().to_bits();
        let exp = (bits >> 52) as i32;
        let mantissa = (bits & ((1 << 52) - 1)) | (u64::from(exp != 0) << 52);
        // The reduced denominator is 2^k. At most k decimal places are
        // needed to express the value exactly, even for subnormals.
        let places = (1075 - exp.max(1) - mantissa.trailing_zeros() as i32).max(0) as usize;
        let x = n.abs();
        Self::raw(&format!("{x:.places$}"))
    }
    pub(crate) fn zero(&self) -> bool {
        self.digits == b"0"
    }
    pub(crate) fn round(&mut self, keep: i32, up: bool) {
        if keep >= self.digits.len() as i32 || self.zero() {
            return;
        }
        if keep <= 0 {
            self.exponent = if up { self.exponent - keep + 1 } else { 0 };
            self.digits.clear();
            self.digits.push(if up { b'1' } else { b'0' });
            return;
        }
        self.digits.truncate(keep as usize);
        if up {
            if let Some(last) = self.digits.iter().rposition(|&d| d != b'9') {
                self.digits[last] += 1;
                self.digits.truncate(last + 1);
            } else {
                self.digits.truncate(1);
                self.digits[0] = b'1';
                self.exponent += 1;
            }
        }
        while self.digits.len() > 1 && self.digits.last() == Some(&b'0') {
            self.digits.pop();
        }
        if self.zero() {
            self.exponent = 0;
        }
    }
    fn half_expand(&mut self, keep: i32) {
        let up = keep >= 0 && self.digits.get(keep as usize).is_some_and(|b| *b >= b'5');
        self.round(keep, up);
    }
    pub(crate) fn fixed(&self, places: usize) -> String {
        let count = (self.exponent + 1).max(1) as usize;
        let mut value = String::with_capacity(count + places + 1);
        for i in 0..count + places {
            if i == count {
                value.push('.')
            }
            let index = i as i32 + self.exponent + 1 - count as i32;
            value.push(self.digits.get(index as usize).copied().unwrap_or(b'0') as char);
        }
        value
    }
    fn exponential(&self, places: usize) -> String {
        let mut value = String::with_capacity(places + 10);
        value.push(self.digits[0] as char);
        if places > 0 {
            value.push('.')
        }
        for i in 1..=places {
            value.push(self.digits.get(i).copied().unwrap_or(b'0') as char)
        }
        value.push('e');
        if self.exponent >= 0 {
            value.push('+')
        }
        value.push_str(&self.exponent.to_string());
        value
    }
}
fn integer(rt: &mut JsRuntime, v: Option<&JsVal>) -> Result<i32, JsVal> {
    Ok(rt.number_checked(v.unwrap_or(&JsVal::Undefined))?.trunc() as i32)
}
fn signed(x: f64, mut result: String) -> Value {
    if x < 0.0 {
        result.insert(0, '-');
    }
    Ok(JsVal::str(result))
}
fn fixed(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    let x = primitives::number(rt, this)?;
    let digits = integer(rt, args.first())?;
    if !(0..=100).contains(&digits) {
        return Err(rt.throw_str("RangeError: invalid fraction digits"));
    }
    if !x.is_finite() || x.abs() >= 1e21 {
        return Ok(JsVal::str(format_js_number(x)));
    }
    let mut decimal = Decimal::exact(x);
    decimal.half_expand(decimal.exponent + 1 + digits);
    signed(x, decimal.fixed(digits as usize))
}
fn exponential(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    let x = primitives::number(rt, this)?;
    let digits = integer(rt, args.first())?;
    if !x.is_finite() {
        return Ok(JsVal::str(format_js_number(x)));
    }
    if !(0..=100).contains(&digits) {
        return Err(rt.throw_str("RangeError: invalid fraction digits"));
    }
    if matches!(args.first(), None | Some(JsVal::Undefined)) {
        let decimal = Decimal::raw(&format!("{:e}", x.abs()));
        return signed(x, decimal.exponential(decimal.digits.len() - 1));
    }
    let mut decimal = Decimal::exact(x);
    decimal.half_expand(digits + 1);
    signed(x, decimal.exponential(digits as usize))
}
fn precision(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> Value {
    let x = primitives::number(rt, this)?;
    if matches!(args.first(), None | Some(JsVal::Undefined)) {
        return Ok(JsVal::str(format_js_number(x)));
    }
    let p = integer(rt, args.first())?;
    if !x.is_finite() {
        return Ok(JsVal::str(format_js_number(x)));
    }
    if !(1..=100).contains(&p) {
        return Err(rt.throw_str("RangeError: invalid precision"));
    }
    let mut decimal = Decimal::exact(x);
    decimal.half_expand(p);
    let result = if decimal.exponent < -6 || decimal.exponent >= p {
        decimal.exponential((p - 1) as usize)
    } else {
        decimal.fixed((p - decimal.exponent - 1) as usize)
    };
    signed(x, result)
}
pub(super) fn install(rt: &mut JsRuntime, proto: ObjId) {
    rt.set_native_method(proto, "toFixed", fixed);
    rt.set_native_method(proto, "toExponential", exponential);
    rt.set_native_method(proto, "toPrecision", precision);
    rt.set_native_method(proto, "toString", |rt, t, args| {
        let x = primitives::number(rt, t)?;
        let radix = if matches!(args.first(), None | Some(JsVal::Undefined)) {
            10
        } else {
            integer(rt, args.first())?
        };
        if !(2..=36).contains(&radix) {
            return Err(rt.throw_str("RangeError: toString() radix argument must be between 2 and 36"));
        }
        Ok(JsVal::str(format_with_radix(x, radix as u32)))
    });
    rt.set_native_method(proto, "toLocaleString", |rt, t, args| {
        let x = primitives::number(rt, t)?;
        crate::intl::number(rt, JsVal::Number(x), args)
    });
}
