//! Temporal values keep exact nanoseconds. Calendar arithmetic runs in
//! wall time, elapsed durations on the instant timeline. The only time
//! zone and calendar data used here are shared with Date and Intl.
use crate::{
    JsRuntime, JsVal, ObjId,
    date::{civil_from_days, days_from_civil},
    intl::{
        dates::calendar,
        zones::{self, Zone},
    },
    value::{BigInt, NativeFn, ObjectKind},
};
use std::rc::Rc;

mod arithmetic;
mod calendar_math;
mod convert;
mod duration;
mod format;
mod install;
mod options;
mod parse;
mod zone;
use duration::Span;
pub(crate) use install::{constructor_name, install};
use options::*;

type JsResult<T = JsVal> = Result<T, JsVal>;
const ISO: &str = "iso8601";
const SECOND: i128 = 1_000_000_000;
const MINUTE: i128 = 60 * SECOND;
const HOUR: i128 = 60 * MINUTE;
const DAY: i128 = 24 * HOUR;
const LIMIT: i128 = 100_000_000 * DAY;
const TIME_FIELDS: [&str; 6] = [
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];
const SCALES: [i128; 6] = [HOUR, MINUTE, SECOND, 1_000_000, 1_000, 1];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Instant,
    Date,
    Time,
    DateTime,
    Zoned,
    YearMonth,
    MonthDay,
    Duration,
}
use Kind::*;
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Date => "PlainDate",
            Time => "PlainTime",
            DateTime => "PlainDateTime",
            Zoned => "ZonedDateTime",
            YearMonth => "PlainYearMonth",
            MonthDay => "PlainMonthDay",
            Instant => "Instant",
            Duration => "Duration",
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Date => "Temporal.PlainDate",
            Time => "Temporal.PlainTime",
            DateTime => "Temporal.PlainDateTime",
            Zoned => "Temporal.ZonedDateTime",
            YearMonth => "Temporal.PlainYearMonth",
            MonthDay => "Temporal.PlainMonthDay",
            Instant => "Temporal.Instant",
            Duration => "Temporal.Duration",
        }
    }
    fn calendar(self) -> bool {
        matches!(self, Date | DateTime | Zoned | YearMonth | MonthDay)
    }
    fn time(self) -> bool {
        matches!(self, Time | DateTime | Zoned)
    }
}

#[derive(Clone, Copy, Debug)]
struct Stamp {
    kind: Kind,
    /// UTC for Instant and ZonedDateTime. For plain types use local
    /// epoch days plus wall time, never the system UTC offset.
    ns: i128,
    cal: &'static str,
    zone: Option<Zone>,
}
impl Stamp {
    fn new(kind: Kind, ns: i128) -> Self {
        Self {
            kind,
            ns,
            cal: ISO,
            zone: None,
        }
    }
    fn offset(self) -> i128 {
        self.zone.map_or(0, |z| zone::offset(z, self.ns))
    }
    fn wall(self) -> i128 {
        self.ns + self.offset()
    }
    fn day(self) -> i64 {
        self.wall().div_euclid(DAY) as i64
    }
    fn clock(self) -> i128 {
        self.wall().rem_euclid(DAY)
    }
    fn date(self) -> (i64, i64, i64) {
        civil_from_days(self.day())
    }
    fn check(self, rt: &mut JsRuntime) -> JsResult<Self> {
        let valid = match self.kind {
            Zoned | Instant => (-LIMIT..=LIMIT).contains(&self.ns),
            DateTime => self.ns > -LIMIT - DAY && self.ns < LIMIT + DAY,
            Date | MonthDay => self.ns >= -LIMIT - DAY && self.ns < LIMIT + DAY,
            YearMonth => {
                (-100_000_032..=100_000_032).contains(&self.ns.div_euclid(DAY)) && {
                    let (y, m, _) = self.date();
                    ((-271821, 4)..=(275760, 9)).contains(&(y, m))
                }
            }
            Time => (0..DAY).contains(&self.ns),
            Duration => false,
        };
        if valid { Ok(self) } else { Err(range(rt)) }
    }
    fn plain(self, kind: Kind) -> Self {
        let ns = match kind {
            Time => self.clock(),
            Date => self.wall() - self.clock(),
            Instant => self.ns,
            _ => self.wall(),
        };
        Self {
            kind,
            ns,
            cal: if kind.calendar() { self.cal } else { ISO },
            zone: None,
        }
    }
    fn allocate(self, rt: &mut JsRuntime) -> JsResult {
        Value::when(self.check(rt)?).allocate(rt, None)
    }
}
#[derive(Clone, Copy, Debug)]
enum Item {
    When(Stamp),
    Span(Span),
}
#[derive(Clone, Copy, Debug)]
pub struct Value(Item);
impl Value {
    fn when(stamp: Stamp) -> Self {
        Self(Item::When(stamp))
    }
    fn span(span: Span) -> Self {
        Self(Item::Span(span))
    }
    fn kind(self) -> Kind {
        match self.0 {
            Item::When(t) => t.kind,
            Item::Span(_) => Duration,
        }
    }
    fn allocate(self, rt: &mut JsRuntime, target: Option<JsVal>) -> JsResult {
        let mut proto = rt.dom_interfaces[self.kind().tag()];
        if let Some(t) = target
            && let JsVal::Object(p) = rt.get_prop(&t, "prototype")?
        {
            proto = p
        }
        Ok(JsVal::Object(rt.alloc_obj(
            Some(proto),
            ObjectKind::Temporal(Rc::new(self)),
        )))
    }
    fn get(rt: &JsRuntime, v: &JsVal) -> Option<Self> {
        if let JsVal::Object(id) = v
            && let ObjectKind::Temporal(data) = &rt.heap[id.0].kind
        {
            Some(**data)
        } else {
            None
        }
    }
    fn stamp(rt: &JsRuntime, v: &JsVal) -> Option<Stamp> {
        match Self::get(rt, v)?.0 {
            Item::When(t) => Some(t),
            _ => None,
        }
    }
    fn require(rt: &mut JsRuntime, v: &JsVal, kind: Kind) -> JsResult<Item> {
        if let Some(data) = Self::get(rt, v)
            && data.kind() == kind
        {
            Ok(data.0)
        } else {
            Err(invalid(rt))
        }
    }
}
fn arg(args: &[JsVal], n: usize) -> &JsVal {
    args.get(n).unwrap_or(&JsVal::Undefined)
}
fn undefined(v: &JsVal) -> bool {
    matches!(v, JsVal::Undefined)
}
fn range(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("RangeError: invalid Temporal value")
}
fn invalid(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: invalid Temporal argument or receiver")
}
fn number(n: impl Into<i128>) -> JsVal {
    JsVal::Number(n.into() as f64)
}
fn integer(rt: &mut JsRuntime, v: &JsVal) -> JsResult<i64> {
    let n = rt.number_checked(v)?;
    if n.is_finite() {
        Ok(n as i64)
    } else {
        Err(range(rt))
    }
}
fn bigint(rt: &mut JsRuntime, v: &JsVal) -> JsResult<i128> {
    rt.to_bigint(v, false)?.as_i128().ok_or_else(|| range(rt))
}
fn calendar_id(s: &str) -> Option<&'static str> {
    if s.eq_ignore_ascii_case("islamicc") {
        return Some("islamic-civil");
    }
    if s.eq_ignore_ascii_case("ethiopic-amete-alem") {
        return Some("ethioaa");
    }
    calendar::SUPPORTED
        .iter()
        .copied()
        .find(|name| s.eq_ignore_ascii_case(name))
}
fn new_calendar(rt: &mut JsRuntime, v: &JsVal) -> JsResult<&'static str> {
    match v {
        JsVal::Undefined => Ok(ISO),
        JsVal::Str(s) => calendar_id(s).ok_or_else(|| range(rt)),
        _ => Err(invalid(rt)),
    }
}
fn scalar(ns: i128, key: &str) -> Option<i128> {
    let i = TIME_FIELDS.iter().position(|&s| s == key)?;
    Some(
        ns.div_euclid(SCALES[i])
            .rem_euclid([24, 60, 60, 1000, 1000, 1000][i]),
    )
}
fn time_fields(fields: &[i64; 6], constrain: bool) -> Option<i128> {
    let mut ns = 0;
    for (i, &n) in fields.iter().enumerate() {
        let bounded = n.clamp(0, [23, 59, 59, 999, 999, 999][i]);
        if bounded != n && !constrain {
            return None;
        }
        ns += i128::from(bounded) * SCALES[i];
    }
    Some(ns)
}
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 => {
            if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
fn civil(y: i64, m: i64, d: i64, constrain: bool) -> Option<i64> {
    if !(-1_000_000..=1_000_000).contains(&y) {
        return None;
    }
    let month = m.clamp(1, 12);
    let day = d.clamp(1, days_in_month(y, month));
    if !constrain && (month != m || day != d) {
        return None;
    }
    Some(days_from_civil(y, month, day))
}
fn epoch(day: i64) -> i128 {
    i128::from(day) * DAY
}

fn construct(rt: &mut JsRuntime, target: JsVal, args: &[JsVal], kind: Kind) -> JsResult {
    let get = |i| arg(args, i);
    if kind == Duration {
        return Value::span(Span::construct(rt, args)?).allocate(rt, Some(target));
    }
    let t = if matches!(kind, Instant | Zoned) {
        let mut t = Stamp::new(kind, bigint(rt, get(0))?).check(rt)?;
        if kind == Zoned {
            let JsVal::Str(s) = get(1) else {
                return Err(invalid(rt));
            };
            t.zone = Some(zone::identifier(s).ok_or_else(|| range(rt))?);
            t.cal = new_calendar(rt, get(2))?;
        }
        t
    } else {
        let mut date = [1972, 1, 1];
        let count = match kind {
            Time => 0,
            YearMonth | MonthDay => 2,
            _ => 3,
        };
        for i in 0..count {
            date[i + usize::from(kind == MonthDay)] = integer(rt, get(i))?;
        }
        let mut clock = [0; 6];
        if kind.time() {
            for (i, n) in clock.iter_mut().enumerate() {
                let v = get(i + count);
                if !undefined(v) {
                    *n = integer(rt, v)?;
                }
            }
        }
        let cal = match kind {
            Time => ISO,
            DateTime => new_calendar(rt, get(9))?,
            _ => new_calendar(rt, get(count))?,
        };
        if matches!(kind, YearMonth | MonthDay) && !undefined(get(3)) {
            date[if kind == YearMonth { 2 } else { 0 }] = integer(rt, get(3))?;
        }
        let day = if kind == Time {
            0
        } else {
            civil(date[0], date[1], date[2], false).ok_or_else(|| range(rt))?
        };
        let ns = epoch(day) + time_fields(&clock, false).ok_or_else(|| range(rt))?;
        Stamp {
            kind,
            ns,
            cal,
            zone: None,
        }
        .check(rt)?
    };
    Value::when(t).allocate(rt, Some(target))
}

/// Immutable snapshot for Intl. Plain values carry their wall-clock
/// fields, without applying the host time zone or ECMAScript TimeClip.
#[derive(Clone, Copy)]
pub(crate) struct FormatInput {
    pub kind: Kind,
    pub ms: f64,
    pub cal: &'static str,
    pub zone: Option<Zone>,
}
impl From<Stamp> for FormatInput {
    fn from(t: Stamp) -> Self {
        Self {
            kind: t.kind,
            ms: t.ns.div_euclid(1_000_000) as f64,
            cal: t.cal,
            zone: t.zone,
        }
    }
}
pub(crate) fn format_input(rt: &JsRuntime, v: &JsVal) -> Option<FormatInput> {
    Value::stamp(rt, v).map(FormatInput::from)
}

pub(crate) fn duration_fields(rt: &mut JsRuntime, v: &JsVal) -> JsResult<[i128; 10]> {
    Ok(Span::from(rt, v)?.0)
}
pub(crate) const DURATION_NAMES: [&str; 10] = duration::NAMES;
