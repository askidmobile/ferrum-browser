//! Observable option order and exact signed rounding shared by all types.
use super::*;

#[derive(Clone, Copy, Debug, PartialOrd, Ord, PartialEq, Eq)]
pub(super) enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    Second,
    Milli,
    Micro,
    Nano,
}
pub(super) use Unit::*;
pub(super) const UNITS: [Unit; 10] = [
    Year, Month, Week, Day, Hour, Minute, Second, Milli, Micro, Nano,
];
pub(super) const UNAMES: [&str; 10] = [
    "year",
    "month",
    "week",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];
impl Unit {
    pub(super) fn parse(s: &str) -> Option<Self> {
        let name = s.strip_suffix('s').unwrap_or(s);
        UNAMES.iter().position(|&n| n == name).map(|i| UNITS[i])
    }
    pub(super) fn ns(self) -> i128 {
        match self {
            Week => 7 * DAY,
            Day => DAY,
            Year | Month => unreachable!("variable length unit"),
            _ => SCALES[self as usize - 4],
        }
    }
    pub(super) fn increment(self, rt: &mut JsRuntime, n: i128, day: bool) -> JsResult<i128> {
        let maximum = match self {
            _ if day => DAY / self.ns(),
            Hour => 24,
            Minute | Second => 60,
            Milli | Micro | Nano => 1000,
            _ => return Ok(n),
        };
        if n > maximum || (!day && n == maximum) || maximum % n != 0 {
            return Err(range(rt));
        }
        Ok(n)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Trunc,
    Floor,
    Ceil,
    Expand,
    HalfTrunc,
    HalfFloor,
    HalfCeil,
    HalfExpand,
    HalfEven,
}
use Mode::*;
impl Mode {
    /// Choose between the adjacent magnitudes q and q+1. rem is always
    /// positive, even for negative inputs.
    pub(super) fn up(self, negative: bool, q: i128, rem: i128, step: i128) -> bool {
        if rem == 0 {
            return false;
        }
        if matches!(
            self,
            HalfCeil | HalfFloor | HalfTrunc | HalfExpand | HalfEven
        ) && rem != step - rem
        {
            return rem > step - rem;
        }
        match self {
            Trunc | HalfTrunc => false,
            Expand | HalfExpand => true,
            Ceil | HalfCeil => !negative,
            Floor | HalfFloor => negative,
            HalfEven => q % 2 != 0,
        }
    }
    pub(super) fn round(self, n: i128, step: i128) -> i128 {
        let q = n.abs() / step;
        let add = self.up(n < 0, q, n.abs() % step, step);
        n.signum() * (q + i128::from(add)) * step
    }
    pub(super) fn positive(self, n: i128, step: i128) -> i128 {
        let q = n.div_euclid(step);
        let add = self.up(false, q, n.rem_euclid(step), step);
        (q + i128::from(add)) * step
    }
    pub(super) fn negated(self) -> Self {
        match self {
            Ceil => Floor,
            Floor => Ceil,
            HalfCeil => HalfFloor,
            HalfFloor => HalfCeil,
            v => v,
        }
    }
}
pub(super) fn options<'a>(rt: &mut JsRuntime, value: &'a JsVal) -> JsResult<&'a JsVal> {
    if matches!(value, JsVal::Object(_) | JsVal::Undefined) {
        Ok(value)
    } else {
        Err(invalid(rt))
    }
}
pub(super) fn shorthand(rt: &mut JsRuntime, v: &JsVal, key: &'static str) -> JsResult {
    match v {
        JsVal::Str(_) => {
            let o = rt.alloc_obj(None, ObjectKind::Ordinary);
            rt.set_prop_raw(o, key, v.clone());
            Ok(JsVal::Object(o))
        }
        JsVal::Object(_) => Ok(v.clone()),
        _ => Err(invalid(rt)),
    }
}
pub(super) fn option(rt: &mut JsRuntime, opts: &JsVal, key: &str) -> JsResult {
    if undefined(opts) {
        Ok(JsVal::Undefined)
    } else {
        rt.get_prop(opts, key)
    }
}
pub(super) fn choice(
    rt: &mut JsRuntime,
    opts: &JsVal,
    key: &str,
    allowed: &[&'static str],
) -> JsResult<&'static str> {
    let v = option(rt, opts, key)?;
    if undefined(&v) {
        return Ok(allowed[0]);
    }
    let s = rt.checked_text(&v)?;
    allowed
        .iter()
        .copied()
        .find(|a| *a == &*s)
        .ok_or_else(|| range(rt))
}
pub(super) fn overflow(rt: &mut JsRuntime, opts: &JsVal) -> JsResult<bool> {
    Ok(choice(rt, opts, "overflow", &["constrain", "reject"])? == "constrain")
}
pub(super) fn unit_value(rt: &mut JsRuntime, v: &JsVal, auto: bool) -> JsResult<Option<Unit>> {
    if undefined(v) {
        return Ok(None);
    }
    let s = rt.checked_text(v)?;
    if auto && &*s == "auto" {
        return Ok(None);
    }
    Unit::parse(&s).map(Some).ok_or_else(|| range(rt))
}
pub(super) fn unit(rt: &mut JsRuntime, opts: &JsVal, key: &str) -> JsResult<Option<Unit>> {
    let v = option(rt, opts, key)?;
    unit_value(rt, &v, key == "largestUnit")
}
pub(super) fn mode(rt: &mut JsRuntime, opts: &JsVal, default: Mode) -> JsResult<Mode> {
    let v = option(rt, opts, "roundingMode")?;
    if undefined(&v) {
        return Ok(default);
    }
    Ok(match &*rt.checked_text(&v)? {
        "trunc" => Trunc,
        "ceil" => Ceil,
        "floor" => Floor,
        "expand" => Expand,
        "halfTrunc" => HalfTrunc,
        "halfFloor" => HalfFloor,
        "halfCeil" => HalfCeil,
        "halfExpand" => HalfExpand,
        "halfEven" => HalfEven,
        _ => return Err(range(rt)),
    })
}
pub(super) fn increment(rt: &mut JsRuntime, opts: &JsVal) -> JsResult<i128> {
    let v = option(rt, opts, "roundingIncrement")?;
    if undefined(&v) {
        return Ok(1);
    }
    let n = integer(rt, &v)?;
    if !(1..=1_000_000_000).contains(&n) {
        return Err(range(rt));
    }
    Ok(n as i128)
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Difference {
    pub largest: Unit,
    pub smallest: Unit,
    pub mode: Mode,
    pub increment: i128,
}
impl Difference {
    pub(super) fn read(
        rt: &mut JsRuntime,
        opts: &JsVal,
        kind: Kind,
        since: bool,
    ) -> JsResult<Self> {
        let opts = options(rt, opts)?;
        let largest = unit(rt, opts, "largestUnit")?;
        let inc = increment(rt, opts)?;
        let mode = mode(rt, opts, Trunc)?;
        let (first, base, last) = match kind {
            Date => (Year, Day, Day),
            YearMonth => (Year, Year, Month),
            Instant => (Hour, Second, Nano),
            Time => (Hour, Hour, Nano),
            Zoned => (Year, Hour, Nano),
            _ => (Year, Day, Nano),
        };
        let smallest = unit(rt, opts, "smallestUnit")?.unwrap_or(last);
        let largest = largest.unwrap_or(base.min(smallest));
        if largest < first || largest > smallest || smallest > last {
            return Err(range(rt));
        }
        let increment = smallest.increment(rt, inc, false)?;
        Ok(Self {
            largest,
            smallest,
            mode: if since { mode.negated() } else { mode },
            increment,
        })
    }
}
pub(super) fn round_settings(
    rt: &mut JsRuntime,
    v: &JsVal,
    kind: Kind,
) -> JsResult<(Unit, i128, Mode)> {
    let opts = &shorthand(rt, v, "smallestUnit")?;
    let inc = increment(rt, opts)?;
    let rounding = mode(rt, opts, HalfExpand)?;
    let u = unit(rt, opts, "smallestUnit")?.ok_or_else(|| range(rt))?;
    if u < Day || (u == Day && (matches!(kind, Time | Instant) || inc != 1)) {
        return Err(range(rt));
    }
    u.increment(rt, inc, kind == Instant)?;
    Ok((u, inc, rounding))
}
