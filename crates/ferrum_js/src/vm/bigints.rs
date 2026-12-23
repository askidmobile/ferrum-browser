//! ECMAScript ToNumeric, exact mixed-type comparisons, and BigInt built-ins.
use super::*;
use std::cmp::Ordering;

type ResultVal = Result<JsVal, JsVal>;

impl JsRuntime {
    pub(crate) fn to_bigint(&mut self, value: &JsVal, allow_number: bool) -> Result<BigInt, JsVal> {
        let x = self.primitive(value, "number")?;
        let result = match x {
            JsVal::BigInt(i) => return Ok(i),
            JsVal::Bool(b) => return Ok(BigInt::unsigned(b as u64)),
            JsVal::Str(ref s) => BigInt::parse(s),
            JsVal::Number(v) if allow_number => BigInt::from_number(v),
            _ => Err("TypeError: Cannot convert value to a BigInt"),
        };
        result.map_err(|s| self.throw_str(s))
    }

    fn numeric_value(&mut self, value: &JsVal) -> ResultVal {
        match self.primitive(value, "number")? {
            v @ (JsVal::Number(_) | JsVal::BigInt(_)) => Ok(v),
            JsVal::Symbol(_) => {
                Err(self.throw_str("TypeError: Cannot convert a Symbol value to a number"))
            }
            v => Ok(JsVal::Number(v.to_number())),
        }
    }

    pub(crate) fn increment(&mut self, v: &JsVal, delta: f64) -> Result<(JsVal, JsVal), JsVal> {
        let old = self.numeric_value(v)?;
        let next = match &old {
            JsVal::BigInt(n) => JsVal::BigInt(
                n.add(&BigInt::signed(delta as i64))
                    .map_err(|s| self.throw_str(s))?,
            ),
            _ => JsVal::Number(old.to_number() + delta),
        };
        Ok((old, next))
    }
    pub(crate) fn numeric_unary(&mut self, op: JsUnaryOp, v: &JsVal) -> ResultVal {
        if op == JsUnaryOp::Plus {
            return Ok(JsVal::Number(self.number_checked(v)?));
        }
        let value = self.numeric_value(v)?;
        match value {
            JsVal::BigInt(n) if op == JsUnaryOp::Minus => Ok(JsVal::BigInt(n.negated())),
            JsVal::BigInt(n) => n
                .negated()
                .add(&BigInt::signed(-1))
                .map(JsVal::BigInt)
                .map_err(|s| self.throw_str(s)),
            _ if op == JsUnaryOp::Minus => Ok(JsVal::Number(-value.to_number())),
            _ => Ok(JsVal::Number((!value.to_i32()) as f64)),
        }
    }
    pub(super) fn arithmetic(&mut self, op: JsBinOp, l: JsVal, r: JsVal) -> ResultVal {
        use JsBinOp::*;
        if let (JsVal::Number(a), JsVal::Number(b)) = (&l, &r) {
            return Ok(JsVal::Number(numeric(op, *a, *b)));
        }
        let (a, b) = if op == Add {
            let a = self.primitive(&l, "default")?;
            let b = self.primitive(&r, "default")?;
            if matches!(a, JsVal::Str(_)) || matches!(b, JsVal::Str(_)) {
                return self.add_text(a, b, None);
            }
            (self.numeric_value(&a)?, self.numeric_value(&b)?)
        } else {
            (self.numeric_value(&l)?, self.numeric_value(&r)?)
        };
        let (a, b) = match (a, b) {
            (JsVal::Number(x), JsVal::Number(y)) => return Ok(JsVal::Number(numeric(op, x, y))),
            (JsVal::BigInt(x), JsVal::BigInt(y)) => (x, y),
            _ => return Err(self.throw_str("TypeError: Cannot mix BigInt and other types")),
        };
        // Expensive operations count against the script budget too. A
        // repeated multiplication of large user-supplied values isn't one step.
        let (x, y) = (a.bits().div_ceil(32), b.bits().div_ceil(32));
        let work = match op {
            Mul => x.saturating_mul(y),
            Div | Rem => x.saturating_sub(y).saturating_mul(y),
            _ => x + y,
        };
        if work > 256 {
            self.step_budget = self.step_budget.saturating_sub(work / 32);
        }
        match op {
            Add => a.add(&b),
            Sub => a.add(&b.negated()),
            Mul => a.mul(&b),
            Div => a.div_rem(&b).map(|p| p.0),
            Rem => a.div_rem(&b).map(|p| p.1),
            Pow => a.pow(&b),
            Shl | Shr => a.shift(&b, op == Shl),
            UShr => Err("TypeError: BigInt has no unsigned right shift"),
            BitAnd => a.binary(&b, |x, y| x & y),
            BitOr => a.binary(&b, |x, y| x | y),
            BitXor => a.binary(&b, |x, y| x ^ y),
            _ => unreachable!(),
        }
        .map(JsVal::BigInt)
        .map_err(|s| self.throw_str(s))
    }
    pub(super) fn relation(&mut self, op: JsBinOp, l: &JsVal, r: &JsVal) -> ResultVal {
        let order = if let (JsVal::Number(a), JsVal::Number(b)) = (l, r) {
            a.partial_cmp(b)
        } else {
            let left = self.primitive(l, "number")?;
            let right = self.primitive(r, "number")?;
            match (&left, &right) {
                (JsVal::Str(a), JsVal::Str(b)) => Some(a.cmp(b)),
                (JsVal::BigInt(x), JsVal::Str(s)) => BigInt::parse(s).ok().map(|y| x.cmp(&y)),
                (JsVal::Str(s), JsVal::BigInt(y)) => BigInt::parse(s).ok().map(|x| x.cmp(y)),
                (JsVal::BigInt(x), JsVal::BigInt(y)) => Some(x.cmp(y)),
                (JsVal::BigInt(x), v) => x.compare_number(self.number_checked(v)?),
                (v, JsVal::BigInt(y)) => y
                    .compare_number(self.number_checked(v)?)
                    .map(Ordering::reverse),
                (a, b) => self
                    .number_checked(a)?
                    .partial_cmp(&self.number_checked(b)?),
            }
        };
        Ok(JsVal::Bool(order.is_some_and(|cmp| match op {
            JsBinOp::Ge => cmp.is_ge(),
            JsBinOp::Gt => cmp.is_gt(),
            JsBinOp::Lt => cmp.is_lt(),
            JsBinOp::Le => cmp.is_le(),
            _ => unreachable!(),
        })))
    }
}

pub(super) fn pow(x: f64, y: f64) -> f64 {
    if y.is_nan() || x.abs() == 1.0 && y.is_infinite() {
        f64::NAN
    } else {
        x.powf(y)
    }
}

#[inline]
pub(crate) fn numeric(op: JsBinOp, a: f64, b: f64) -> f64 {
    use JsBinOp::*;
    let int = |x: f64| JsVal::Number(x).to_i32();
    match op {
        Add => a + b,
        Sub => a - b,
        Mul => a * b,
        Div => a / b,
        Rem => a % b,
        Pow => pow(a, b),
        BitAnd => (int(a) & int(b)) as f64,
        BitOr => (int(a) | int(b)) as f64,
        BitXor => (int(a) ^ int(b)) as f64,
        Shl => int(a).wrapping_shl(int(b) as u32) as f64,
        Shr => int(a).wrapping_shr(int(b) as u32) as f64,
        UShr => (int(a) as u32).wrapping_shr(int(b) as u32) as f64,
        _ => unreachable!(),
    }
}

fn as_n(rt: &mut JsRuntime, args: &[JsVal], signed: bool) -> ResultVal {
    let bits = rt
        .number_checked(args.first().unwrap_or(&JsVal::Undefined))?
        .trunc();
    if bits < 0. || bits > 9_007_199_254_740_991. {
        return Err(rt.throw_str("RangeError: Invalid BigInt bit count"));
    }
    let n = rt.to_bigint(args.get(1).unwrap_or(&JsVal::Undefined), false)?;
    n.truncate(bits as u64, signed)
        .map(JsVal::BigInt)
        .map_err(|s| rt.throw_str(s))
}

fn format(rt: &mut JsRuntime, this: JsVal, radix: Option<&JsVal>) -> ResultVal {
    let JsVal::BigInt(n) = primitives::unwrap(rt, this, "BigInt")? else {
        unreachable!()
    };
    let radix = match radix {
        None | Some(JsVal::Undefined) => 10,
        Some(v) => rt.number_checked(v)?.trunc() as u32,
    };
    if !(2..=36).contains(&radix) {
        return Err(rt.throw_str("RangeError: Invalid BigInt radix"));
    }
    if n.bits() > 1024 && !radix.is_power_of_two() {
        charge_conversion(rt, &n);
    }
    Ok(JsVal::Str(JsString::from(n.radix(radix))))
}

fn charge_conversion(rt: &mut JsRuntime, n: &BigInt) {
    let len = n.bits().div_ceil(32);
    rt.step_budget = rt.step_budget.saturating_sub(len * len / 8);
}

pub(super) fn install(rt: &mut JsRuntime) {
    let ctor = rt.alloc_native_fn("BigInt", |rt, _, args| {
        rt.to_bigint(args.first().unwrap_or(&JsVal::Undefined), true)
            .map(JsVal::BigInt)
    });
    let proto = rt.bigint_proto;
    rt.set_native_method(ctor, "asUintN", |rt, _, args| as_n(rt, args, false));
    rt.set_native_method(ctor, "asIntN", |rt, _, args| as_n(rt, args, true));
    rt.set_hidden(ctor, "prototype", JsVal::Object(proto));
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str("BigInt"));
    rt.set_native_method(proto, "valueOf", |rt, this, _| {
        primitives::unwrap(rt, this, "BigInt")
    });
    rt.set_native_method(proto, "toString", |rt, this, args| {
        format(rt, this, args.first())
    });
    rt.set_native_method(proto, "toLocaleString", |rt, this, args| {
        let n=primitives::unwrap(rt,this,"BigInt")?;
        if let JsVal::BigInt(x)=&n { charge_conversion(rt,x); }
        crate::intl::number(rt,n,args)
    });
    rt.set_global("BigInt", JsVal::Object(ctor));
}
