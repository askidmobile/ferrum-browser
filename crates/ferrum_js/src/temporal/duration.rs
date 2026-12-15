//! ISO 8601 durations. Keep every user-visible component separate until
//! an operation specifically requests balancing or an elapsed time.
use super::*;
const LIMIT_NS: i128 = (1i128 << 53) * SECOND;
pub(super) const NAMES: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Span(pub [i128; 10]);

fn component(rt: &mut JsRuntime, v: &JsVal) -> JsResult<i128> {
    let n = rt.number_checked(v)?;
    if !n.is_finite() || n.trunc() != n {
        return Err(range(rt));
    }
    // Keep a bounded invalid value until all arguments have been read.
    Ok((n as i128).clamp(-LIMIT_NS, LIMIT_NS))
}

impl Span {
    pub fn sign(self) -> i128 {
        self.0
            .iter()
            .copied()
            .find(|&n| n != 0)
            .unwrap_or(0)
            .signum()
    }
    pub fn negated(self) -> Self {
        Self(self.0.map(|n| -n))
    }
    pub fn largest(self) -> Unit {
        self.0
            .iter()
            .position(|&n| n != 0)
            .map(|i| UNITS[i])
            .unwrap_or(Nano)
    }
    pub fn time(self) -> i128 {
        self.0[4..]
            .iter()
            .zip(SCALES)
            .map(|(&n, factor)| n * factor)
            .sum()
    }
    pub fn fixed(self) -> i128 {
        self.0[3] * DAY + self.time()
    }
    pub fn checked(mut self, rt: &mut JsRuntime) -> JsResult<Self> {
        // Duration slots hold Number-representable integers. Balance
        // exactly first and apply binary64 rounding at the slot boundary.
        for n in &mut self.0[7..] {
            *n = (*n as f64) as i128;
        }
        let sign = self.sign();
        for (i, &n) in self.0.iter().enumerate() {
            if n != 0 && n.signum() != sign
                || (i <= 2 && n.unsigned_abs() >= 1 << 32)
                || (i >= 3 && n.unsigned_abs() > (LIMIT_NS / UNITS[i].ns()) as u128)
            {
                return Err(range(rt));
            }
        }
        if self.fixed().abs() >= LIMIT_NS {
            return Err(range(rt));
        }
        Ok(self)
    }
    pub fn construct(rt: &mut JsRuntime, args: &[JsVal]) -> JsResult<Self> {
        let mut out = Self::default();
        for (i, v) in args.iter().take(10).enumerate() {
            if !undefined(v) {
                out.0[i] = component(rt, v)?;
            }
        }
        out.checked(rt)
    }
    pub fn with(mut self, rt: &mut JsRuntime, v: &JsVal) -> JsResult<Self> {
        if !matches!(v, JsVal::Object(_)) {
            return Err(invalid(rt));
        }
        let mut any = false;
        // Temporal observes fields in alphabetical order, independently
        // of the constructor parameter order and the order of user keys.
        for i in [3, 4, 8, 7, 5, 1, 9, 6, 2, 0] {
            let value = rt.get_prop(v, NAMES[i])?;
            if !undefined(&value) {
                self.0[i] = component(rt, &value)?;
                any = true;
            }
        }
        if !any {
            return Err(invalid(rt));
        }
        self.checked(rt)
    }
    pub fn from(rt: &mut JsRuntime, v: &JsVal) -> JsResult<Self> {
        if let Some(Value(Item::Span(span))) = Value::get(rt, v) {
            return Ok(span);
        }
        if let JsVal::Str(s) = v {
            return parse_span(s).ok_or_else(|| range(rt))?.checked(rt);
        }
        Self::default().with(rt, v)
    }
    pub fn allocate(self, rt: &mut JsRuntime) -> JsResult {
        Value::span(self.checked(rt)?).allocate(rt, None)
    }
    pub fn balance(mut n: i128, largest: Unit) -> Self {
        let mut out = Self::default();
        for i in (largest.max(Day) as usize)..10 {
            let size = UNITS[i].ns();
            out.0[i] = n / size;
            n %= size;
        }
        out
    }
    fn add(self, rt: &mut JsRuntime, v: &JsVal, subtract: bool) -> JsResult {
        let rhs = Self::from(rt, v)?;
        let largest = self.largest().min(rhs.largest());
        if largest < Day {
            return Err(range(rt));
        }
        let sum = self.fixed() + if subtract { -rhs.fixed() } else { rhs.fixed() };
        Self::balance(sum, largest).allocate(rt)
    }
    pub fn get(self, key: &str) -> JsVal {
        match key {
            "blank" => JsVal::Bool(self.sign() == 0),
            "sign" => number(self.sign()),
            _ => number(self.0[NAMES.iter().position(|&n| n == key).unwrap()]),
        }
    }
    pub fn method(self, rt: &mut JsRuntime, key: &str, args: &[JsVal]) -> JsResult {
        let v = arg(args, 0);
        match key {
            "abs" => Self(self.0.map(i128::abs)).allocate(rt),
            "negated" => self.negated().allocate(rt),
            "with" => self.with(rt, v)?.allocate(rt),
            "add" | "subtract" => self.add(rt, v, key == "subtract"),
            "round" => self.round(rt, v),
            "total" => self.total(rt, v),
            "toJSON" | "toString" => format::duration(
                rt,
                self,
                if key == "toJSON" {
                    &JsVal::Undefined
                } else {
                    v
                },
            ),
            "toLocaleString" => format::locale_duration(rt, self, args),
            _ => Err(invalid(rt)),
        }
    }
}

fn parse_span(input: &str) -> Option<Span> {
    let (sign, s) = if let Some(s) = input.strip_prefix('-') {
        (-1, s)
    } else {
        (1, input.strip_prefix('+').unwrap_or(input))
    };
    let mut s = s.strip_prefix(['P', 'p'])?;
    let mut out = Span::default();
    let mut first = 0;
    let mut time = false;
    while !s.is_empty() {
        if let Some(r) = s.strip_prefix(['T', 't']) {
            if time {
                return None;
            }
            time = true;
            first = 4;
            s = r;
        }
        let end = s.bytes().take_while(u8::is_ascii_digit).count();
        if end == 0 {
            return None;
        }
        let n = s[..end].parse::<i128>().ok()?;
        if n >= LIMIT_NS {
            return None;
        }
        s = &s[end..];
        let fraction = if let Some(decimal) = s.strip_prefix(['.', ',']) {
            if !time {
                return None;
            }
            let end = decimal.bytes().take_while(u8::is_ascii_digit).count();
            s = &decimal[end..];
            Some(parse::fraction(&decimal[..end])?)
        } else {
            None
        };
        let i = match (time, s.as_bytes().first()?.to_ascii_uppercase()) {
            (false, b'Y') => 0,
            (false, b'M') => 1,
            (false, b'W') => 2,
            (false, b'D') => 3,
            (true, b'H') => 4,
            (true, b'M') => 5,
            (true, b'S') => 6,
            _ => return None,
        };
        if i < first {
            return None;
        }
        s = &s[1..];
        first = i + 1;
        out.0[i] = sign * n;
        if let Some(sub) = fraction {
            if !s.is_empty() {
                return None;
            }
            let extra = Span::balance(sign * sub * (UNITS[i].ns() / SECOND), UNITS[i + 1]);
            out.0[i + 1..].copy_from_slice(&extra.0[i + 1..]);
        }
    }
    (first != 0).then_some(out)
}

fn relative(rt: &mut JsRuntime, options: &JsVal) -> JsResult<Option<Stamp>> {
    let v = option(rt, options, "relativeTo")?;
    if undefined(&v) {
        return Ok(None);
    }
    convert::relative(rt, &v).map(Some)
}
pub(super) fn compare(rt: &mut JsRuntime, args: &[JsVal]) -> JsResult {
    let a = Span::from(rt, arg(args, 0))?;
    let b = Span::from(rt, arg(args, 1))?;
    let options = options(rt, arg(args, 2))?;
    let relative = relative(rt, options)?;
    if a == b {
        return Ok(number(0));
    }
    let largest = a.largest().min(b.largest());
    if let Some(t) = relative
        && (largest < Day || (t.kind == Zoned && largest == Day))
    {
        let a = arithmetic::add(rt, t, a, true)?;
        let b = arithmetic::add(rt, t, b, true)?;
        return Ok(number((a.ns - b.ns).signum()));
    }
    if largest < Day {
        return Err(range(rt));
    }
    Ok(number((a.fixed() - b.fixed()).signum()))
}
impl Span {
    fn total(self, rt: &mut JsRuntime, v: &JsVal) -> JsResult {
        let opts = &shorthand(rt, v, "unit")?;
        let start = relative(rt, opts)?;
        let unit = unit(rt, opts, "unit")?.ok_or_else(|| range(rt))?;
        if let Some(t) = start {
            if self.sign() == 0 {
                if let Some(z) = t.zone
                    && unit <= Day
                {
                    let next =
                        zone::resolve(z, t.wall() + DAY, "compatible").ok_or_else(|| range(rt))?;
                    if next > LIMIT {
                        return Err(range(rt));
                    }
                }
                return Ok(JsVal::Number(0.));
            }
            t.check(rt)?;
            return arithmetic::total(rt, t, self, unit).map(JsVal::Number);
        }
        if self.largest() < Day || unit < Day {
            return Err(range(rt));
        }
        Ok(JsVal::Number(fraction(self.fixed(), unit.ns())))
    }
    fn round(self, rt: &mut JsRuntime, v: &JsVal) -> JsResult {
        let opts = &shorthand(rt, v, "smallestUnit")?;
        let value = option(rt, opts, "largestUnit")?;
        let largest = unit_value(rt, &value, true)?;
        let start = relative(rt, opts)?;
        let increment = increment(rt, opts)?;
        let mode = mode(rt, opts, Mode::HalfExpand)?;
        let smallest = unit(rt, opts, "smallestUnit")?;
        if undefined(&value) && smallest.is_none() {
            return Err(range(rt));
        }
        let smallest = smallest.unwrap_or(Nano);
        let largest = largest.unwrap_or(self.largest().min(smallest));
        if largest > smallest || (increment > 1 && smallest <= Day && largest != smallest) {
            return Err(range(rt));
        }
        smallest.increment(rt, increment, false)?;
        let settings = Difference {
            largest,
            smallest,
            mode,
            increment,
        };
        if let Some(t) = start {
            if self.sign() == 0 && t.zone.is_none() {
                return self.allocate(rt);
            }
            t.check(rt)?;
            let end = arithmetic::add(rt, t, self, true)?;
            return arithmetic::difference(rt, t, end, settings)?.allocate(rt);
        }
        if largest < Day || self.largest() < Day {
            return Err(range(rt));
        }
        Self::balance(mode.round(self.fixed(), smallest.ns() * increment), largest).allocate(rt)
    }
}
/// Form the nearest binary64 result without first losing the low digits
/// of a large nanosecond count. The numerator has at most 84 bits here.
pub(super) fn fraction(n: i128, d: i128) -> f64 {
    debug_assert!(d > 0);
    if n == 0 {
        return 0.;
    }
    let sign = if n < 0 { -1. } else { 1. };
    let n = n.unsigned_abs();
    let d = d as u128;
    let mut exponent = d.leading_zeros() as i32 - n.leading_zeros() as i32;
    if (n << (-exponent).max(0)) < (d << exponent.max(0)) {
        exponent -= 1;
    }
    let shift = 52 - exponent;
    let scaled = n << shift.max(0);
    let denom = d << (-shift).max(0);
    let (q, r) = (scaled / denom, scaled % denom);
    let even = q + u128::from(r > denom - r || (r == denom - r && q & 1 == 1));
    sign * (even as f64) * 2f64.powi(-shift)
}
