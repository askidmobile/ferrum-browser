use super::*;
use std::cmp::Ordering;

pub(in crate::intl) enum Input {
    Nan,
    Infinite(bool),
    Real(bool, Decimal),
}
impl Input {
    pub(in crate::intl) fn of(x: f64) -> Self {
        if x.is_nan() {
            return Self::Nan;
        }
        if !x.is_finite() {
            return Self::Infinite(x.is_sign_negative());
        }
        Self::Real(
            x.is_sign_negative(),
            Decimal::raw(&format!("{:e}", x.abs())),
        )
    }
    pub(in crate::intl) fn read(rt: &mut JsRuntime, value: &JsVal) -> Result<Self, JsVal> {
        let v = rt.primitive(value, "number")?;
        if let JsVal::BigInt(b) = &v {
            let words = b.bits().div_ceil(32);
            rt.step_budget = rt.step_budget.saturating_sub(words * words / 8);
            if words > 8192 {
                return Err(rt.throw_str("RangeError: number is too large to format"));
            }
            let raw = b.radix(10);
            return Ok(Self::Real(
                raw.starts_with('-'),
                Decimal::raw(raw.trim_start_matches('-')),
            ));
        }
        let n = rt.number_checked(&v)?;
        if let JsVal::Str(text) = &v
            && n.is_finite()
            && n != 0.
        {
            let raw = text.trim_matches(crate::value::js_space);
            let s = raw.trim_start_matches(['-', '+']);
            if s.len() <= 100_000
                && s.bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                return Ok(Self::Real(n.is_sign_negative(), Decimal::raw(s)));
            }
        }
        Ok(Self::of(n))
    }
}
fn half(d: &Decimal, keep: i32) -> Ordering {
    if keep < 0 {
        return Ordering::Less;
    }
    let Some(&digit) = d.digits.get(keep as usize) else {
        return Ordering::Less;
    };
    if digit == b'5' && d.digits.len() > keep as usize + 1 {
        Ordering::Greater
    } else {
        digit.cmp(&b'5')
    }
}
fn increase(mode: &str, negative: bool, comparison: Ordering, odd: bool) -> bool {
    match mode {
        "ceil" => !negative,
        "floor" => negative,
        "expand" => true,
        "trunc" => false,
        _ if comparison != Ordering::Equal => comparison == Ordering::Greater,
        "halfCeil" => !negative,
        "halfFloor" => negative,
        "halfEven" => odd,
        "halfTrunc" => false,
        _ => true,
    }
}
fn increment(d: &mut Decimal, keep: i32, step: usize, mode: &str, negative: bool) {
    if step == 1 {
        let odd = keep > 0
            && d.digits
                .get((keep - 1) as usize)
                .is_some_and(|v| v % 2 == 1);
        d.round(keep, increase(mode, negative, half(d, keep), odd));
        return;
    }
    let places = keep - d.exponent - 1;
    let n = keep.max(0) as usize;
    let mut scaled = vec![b'0'; n + 5];
    let len = n.min(d.digits.len());
    scaled[5..5 + len].copy_from_slice(&d.digits[..len]);
    // Keep one extra quotient bit to decide halfway-to-even exactly.
    let residual = scaled
        .iter()
        .fold(0, |a, b| (a * 10 + (b - b'0') as usize) % (2 * step));
    let rem = residual % step;
    let tail = keep < d.digits.len() as i32 && !d.zero();
    if rem == 0 && !tail {
        return;
    }
    let comparison = if rem * 2 == step && tail {
        Ordering::Greater
    } else if rem * 2 + 1 == step {
        half(d, keep)
    } else {
        (rem * 2).cmp(&step)
    };
    let up = increase(mode, negative, comparison, residual >= step);
    let mut delta = if up {
        step as i32 - rem as i32
    } else {
        -(rem as i32)
    };
    for byte in scaled.iter_mut().rev() {
        if delta == 0 {
            break;
        }
        let value = (*byte - b'0') as i32 + delta;
        *byte = b'0' + value.rem_euclid(10) as u8;
        delta = value.div_euclid(10);
    }
    *d = Decimal::raw(std::str::from_utf8(&scaled).unwrap());
    if !d.zero() {
        d.exponent -= places
    }
}

impl Format {
    pub(in crate::intl) fn rounded(&self, mut d: Decimal, negative: bool) -> (String, Decimal) {
        let fixed = self
            .fraction
            .map(|(min, max)| (d.exponent + 1 + max as i32, min, false));
        let significant = self.precision.map(|(low, high)| (high as i32, low, true));
        let (keep, minimum, sig) = match (fixed, significant) {
            (Some(f), Some(s)) => {
                if (s.0 >= f.0) == (self.priority == "morePrecision") {
                    s
                } else {
                    f
                }
            }
            (Some(f), _) => f,
            (_, Some(s)) => s,
            _ => unreachable!(),
        };
        increment(&mut d, keep, self.increment, self.rounding, negative);
        let needed = (d.digits.len() as i32 - d.exponent - 1).max(0) as usize;
        let min = if sig {
            (minimum as i32 - 1 - d.exponent).max(0) as usize
        } else {
            minimum
        };
        let places = if self.strip && needed == 0 {
            0
        } else {
            needed.max(min)
        };
        (d.fixed(places), d)
    }
    pub(in crate::intl) fn category(&self, n: f64) -> &'static str {
        let Input::Real(negative, d) = Input::of(n) else {
            return "other";
        };
        let (s, _, shift, _) = self.scaled(d, negative);
        plural::select(self.settings.locale, self.kind, &s, shift)
    }
}
