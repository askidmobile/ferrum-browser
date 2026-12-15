//! Numeric functions. All operands are converted in order even when an
//! early NaN or infinity already determines the result.
use super::*;
use crate::value::float16;
use std::f64::consts;

fn arg(rt: &mut JsRuntime, args: &[JsVal], i: usize) -> Result<f64, JsVal> {
    rt.number_checked(args.get(i).unwrap_or(&JsVal::Undefined))
}

fn extrema(rt: &mut JsRuntime, args: &[JsVal], max: bool) -> Result<JsVal, JsVal> {
    let mut best = if max {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    for value in args {
        let x = rt.number_checked(value)?;
        if x.is_nan()
            || (if max { x > best } else { x < best })
            || x == 0.0 && best == 0.0 && x.is_sign_positive() == max
        {
            best = x;
        }
    }
    Ok(JsVal::Number(best))
}

fn round(n: f64) -> f64 {
    if !n.is_finite() || n == 0.0 {
        return n;
    }
    let i = n.trunc();
    let f = n - i;
    if f >= 0.5 {
        i + 1.0
    } else if f < -0.5 {
        i - 1.0
    } else {
        i
    }
}

fn hypot(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let mut scale = 0.0f64;
    let mut sum = 0.;
    let mut error = 0.;
    let mut nan = false;
    for v in args {
        let x = rt.number_checked(v)?.abs();
        if x.is_nan() {
            nan = true;
            continue;
        }
        if x == 0. || scale.is_infinite() {
            continue;
        }
        if x > scale {
            let ratio = scale / x;
            sum *= ratio * ratio;
            error *= ratio * ratio;
            scale = x;
        }
        let normalized = x / scale;
        let term = normalized * normalized - error;
        let next = sum + term;
        error = (next - sum) - term;
        sum = next;
    }
    Ok(JsVal::Number(if scale.is_infinite() {
        scale
    } else if nan {
        f64::NAN
    } else {
        sum.sqrt() * scale
    }))
}

// Exact units of 2^-1074. 2098 magnitude bits plus 53 for the maximum
// iterator count fit in 34 words. Separate the two signs to keep insertion
// constant cost in the usual case, and round only after cancellation.
#[derive(Default)]
struct Sum {
    pos: Magnitude,
    neg: Magnitude,
    seen_other_than_negative_zero: bool,
    special: f64,
}
struct Magnitude([u64; 34]);
impl Default for Magnitude {
    fn default() -> Self {
        Self([0; 34])
    }
}
impl Magnitude {
    fn add(&mut self, mut at: usize, mut v: u64) {
        while v != 0 {
            let (n, carry) = self.0[at].overflowing_add(v);
            self.0[at] = n;
            v = carry as u64;
            at += 1;
        }
    }
    fn diff(&self, other: &Self, negative: bool) -> f64 {
        let mut words = [0u64; 34];
        let mut borrow = false;
        for (i, w) in words.iter_mut().enumerate() {
            let (d, b) = self.0[i].overflowing_sub(other.0[i]);
            let (d, c) = d.overflowing_sub(borrow as u64);
            *w = d;
            borrow = b || c;
        }
        let Some(hi) = words.iter().rposition(|v| *v != 0) else {
            return 0.;
        };
        let len = (hi + 1) * 64 - words[hi].leading_zeros() as usize;
        let raw = if len <= 53 {
            words[0]
        } else if len > 2098 {
            f64::INFINITY.to_bits()
        } else {
            let cut = len - 53;
            let (i, n) = (cut / 64, cut % 64);
            let mut sig = words[i] >> n;
            if n > 11 {
                sig |= words[i + 1] << (64 - n);
            }
            let (q, b) = ((cut - 1) / 64, (cut - 1) % 64);
            let half = 1u64 << b;
            if words[q] & half != 0
                && (sig & 1 != 0
                    || words[q] & (half - 1) != 0
                    || words[..q].iter().any(|x| *x != 0))
            {
                sig += 1;
            }
            ((cut as u64) << 52) + sig
        };
        f64::from_bits(raw | ((negative as u64) << 63))
    }
}

impl Sum {
    fn push(&mut self, x: f64) {
        if x.to_bits() == (-0.0f64).to_bits() {
            return;
        }
        self.seen_other_than_negative_zero = true;
        if !x.is_finite() {
            self.special += x;
            return;
        }
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 2047) as usize;
        let mantissa = (bits & ((1 << 52) - 1)) | ((exponent != 0) as u64) << 52;
        let shift = exponent.saturating_sub(1);
        let target = if x.is_sign_negative() {
            &mut self.neg
        } else {
            &mut self.pos
        };
        target.add(shift / 64, mantissa << (shift % 64));
        if shift % 64 > 11 {
            target.add(shift / 64 + 1, mantissa >> (64 - shift % 64));
        }
    }
    fn result(self) -> f64 {
        if !self.special.is_finite() {
            return self.special;
        }
        if !self.seen_other_than_negative_zero {
            return -0.0;
        }
        if self.neg.0.iter().rev().cmp(self.pos.0.iter().rev()).is_gt() {
            self.neg.diff(&self.pos, true)
        } else {
            self.pos.diff(&self.neg, false)
        }
    }
}

fn precise(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Result<JsVal, JsVal> {
    let mut record = iteration::Record::get(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    let mut sum = Sum::default();
    while let Some(value) = record.step(rt, true)? {
        let JsVal::Number(x) = value else {
            let e = rt.throw_str("TypeError: Math.sumPrecise requires numbers");
            return record.finish(rt, Err(e));
        };
        sum.push(x);
    }
    Ok(JsVal::Number(sum.result()))
}

pub(super) fn install(rt: &mut JsRuntime) {
    let id = rt.alloc_plain_obj();
    for (name, value) in [
        ("E", consts::E),
        ("PI", consts::PI),
        ("TAU", consts::TAU),
        ("SQRT2", consts::SQRT_2),
        ("SQRT1_2", consts::FRAC_1_SQRT_2),
        ("LN2", consts::LN_2),
        ("LN10", consts::LN_10),
        ("LOG2E", consts::LOG2_E),
        ("LOG10E", consts::LOG10_E),
    ] {
        rt.set_hidden(id, name, JsVal::Number(value));
    }
    macro_rules! unary{
        ($($name:literal => $f:expr),+$(,)?)=>{$(
            rt.set_native_method(id,$name,|rt,_,args| Ok(JsVal::Number(($f)(arg(rt,args,0)?))));
        )+};
    }
    unary!(
        "abs"=>f64::abs,"acos"=>f64::acos,"acosh"=>f64::acosh,
        "asin"=>f64::asin,"asinh"=>f64::asinh,"atan"=>f64::atan,
        "atanh"=>f64::atanh,"cbrt"=>f64::cbrt,"ceil"=>f64::ceil,
        "clz32"=>|n| integer_bits(n).leading_zeros() as f64,
        "cos"=>f64::cos,"cosh"=>f64::cosh,"exp"=>f64::exp,
        "expm1"=>f64::exp_m1,"f16round"=>|n|float16::number(float16::bits(n)),
        "floor"=>f64::floor,"fround"=>|n|n as f32 as f64,"log"=>f64::ln,
        "log1p"=>f64::ln_1p,"log2"=>f64::log2,"log10"=>f64::log10,"round"=>round,
        "sign"=>|n:f64| if n==0.||n.is_nan(){n}else{n.signum()},
        "sin"=>f64::sin,"sinh"=>f64::sinh,"sqrt"=>f64::sqrt,
        "tan"=>f64::tan,"tanh"=>f64::tanh,"trunc"=>f64::trunc
    );
    rt.set_native_method(id, "pow", |rt, _, a| {
        Ok(JsVal::Number(bigints::pow(arg(rt, a, 0)?, arg(rt, a, 1)?)))
    });
    rt.set_native_method(id, "atan2", |rt, _, a| {
        Ok(JsVal::Number(arg(rt, a, 0)?.atan2(arg(rt, a, 1)?)))
    });
    rt.set_native_method(id, "imul", |rt, _, a| {
        let x = integer_bits(arg(rt, a, 0)?);
        let y = integer_bits(arg(rt, a, 1)?);
        Ok(JsVal::Number(x.wrapping_mul(y) as i32 as f64))
    });
    rt.set_native_method(id, "min", |rt, _, a| extrema(rt, a, false));
    rt.set_native_method(id, "max", |rt, _, a| extrema(rt, a, true));
    rt.set_native_method(id, "hypot", hypot);
    rt.set_native_method(id, "sumPrecise", precise);
    rt.set_native_method(id, "random", |rt, _, _| Ok(JsVal::Number(rt.next_random())));
    rt.set_hidden(id, "@@toStringTag", JsVal::str("Math"));
    rt.set_global("Math", JsVal::Object(id));
}
