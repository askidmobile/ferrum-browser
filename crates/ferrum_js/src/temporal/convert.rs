//! Conversion from branded Temporal values, ISO strings and property bags.
//! Reads and coercions must remain observable in specification order.
use super::*;
use calendar_math::{Code, Parts};
use zone::Resolution;
pub(super) fn calendar(rt: &mut JsRuntime, v: &JsVal) -> JsResult<&'static str> {
    if let Some(t) = Value::stamp(rt, v)
        && t.kind.calendar()
    {
        return Ok(t.cal);
    }
    let JsVal::Str(s) = v else {
        return Err(invalid(rt));
    };
    if let Some(id) = calendar_id(s) {
        return Ok(id);
    }
    if let Some(parsed) = parse::annotated(s) {
        return calendar_id(parsed.calendar.unwrap_or(ISO)).ok_or_else(|| range(rt));
    }
    Err(range(rt))
}
fn date_options(
    rt: &mut JsRuntime,
    kind: Kind,
    value: &JsVal,
    prefer: bool,
) -> JsResult<(bool, Resolution)> {
    let opts = options(rt, value)?;
    let res = if kind == Zoned {
        Resolution::read(rt, opts, prefer)?
    } else {
        Resolution {
            disambiguation: "compatible",
            offset: "reject",
        }
    };
    let constrain = overflow(rt, opts)?;
    Ok((constrain, res))
}
fn string(rt: &mut JsRuntime, kind: Kind, s: &str, opts: &JsVal) -> JsResult<Stamp> {
    let parts = parse::iso(s, kind).ok_or_else(|| range(rt))?;
    if kind == Instant {
        return Stamp::new(Instant, parts.wall() - parts.offset.unwrap()).check(rt);
    }
    let cal = if kind.calendar() {
        calendar_id(parts.calendar.unwrap_or(ISO)).ok_or_else(|| range(rt))?
    } else {
        ISO
    };
    let zone = if kind == Zoned {
        Some(
            parts
                .zone
                .and_then(zone::identifier)
                .ok_or_else(|| range(rt))?,
        )
    } else {
        None
    };
    let (_, settings) = date_options(rt, kind, opts, false)?;
    let mut ns = match kind {
        Time => parts.time.unwrap(),
        Zoned | DateTime => parts.wall(),
        _ => epoch(parts.day),
    };
    if let Some(z) = zone {
        ns = if parts.time.is_none() {
            zone::start(z, parts.day)
        } else if parts.utc {
            ns
        } else {
            zone::interpret(rt, z, ns, parts.offset, settings, !parts.offset_seconds)?
        }
    }
    if kind == MonthDay && cal == ISO {
        let (_, m, d) = civil_from_days(parts.day);
        ns = epoch(days_from_civil(1972, m, d));
    }
    let value = Stamp {
        kind,
        ns,
        cal,
        zone,
    }
    .check(rt)?;
    if matches!(kind, YearMonth | MonthDay) && !parts.short {
        return partial(rt, value, kind);
    }
    Ok(value)
}

fn positive(rt: &mut JsRuntime, v: &JsVal) -> JsResult<i64> {
    let n = integer(rt, v)?;
    if n < 1 { Err(range(rt)) } else { Ok(n) }
}
#[derive(Default)]
struct Fields {
    year: Option<i64>,
    month: Option<i64>,
    code: Option<Code>,
    day: Option<i64>,
    era: Option<String>,
    era_year: Option<i64>,
    time: [Option<i64>; 6],
    offset: Option<i128>,
    zone: Option<Zone>,
}
impl Fields {
    fn read(
        rt: &mut JsRuntime,
        source: &JsVal,
        kind: Kind,
        cal: &str,
        partial: bool,
    ) -> JsResult<Self> {
        let mut fields = Self::default();
        let mut any = false;
        for key in [
            "day",
            "era",
            "eraYear",
            "hour",
            "microsecond",
            "millisecond",
            "minute",
            "month",
            "monthCode",
            "nanosecond",
            "offset",
            "second",
            "timeZone",
            "year",
        ] {
            let requested = match key {
                "day" => kind.calendar() && kind != YearMonth,
                "era" | "eraYear" => kind.calendar() && calendar_math::eras(cal),
                "month" | "monthCode" | "year" => kind.calendar(),
                "offset" => kind == Zoned,
                "timeZone" => kind == Zoned && !partial,
                _ => kind.time(),
            };
            if !requested {
                continue;
            }
            let v = rt.get_prop(source, key)?;
            if undefined(&v) {
                continue;
            }
            any = true;
            match key {
                "day" => fields.day = Some(positive(rt, &v)?),
                "year" => fields.year = Some(integer(rt, &v)?),
                "era" => fields.era = Some(rt.checked_text(&v)?.to_string()),
                "eraYear" => fields.era_year = Some(integer(rt, &v)?),
                "month" => fields.month = Some(positive(rt, &v)?),
                "monthCode" => {
                    let JsVal::Str(text) = rt.primitive(&v, "string")? else {
                        return Err(invalid(rt));
                    };
                    fields.code = Some(Code::parse(&text).ok_or_else(|| range(rt))?);
                }
                "offset" => {
                    let text = rt.primitive(&v, "string")?;
                    let JsVal::Str(s) = text else {
                        return Err(invalid(rt));
                    };
                    fields.offset = Some(parse::offset(&s, false).ok_or_else(|| range(rt))?);
                }
                "timeZone" => fields.zone = Some(zone::from(rt, &v)?),
                _ => {
                    fields.time[TIME_FIELDS.iter().position(|&k| k == key).unwrap()] =
                        Some(integer(rt, &v)?)
                }
            }
        }
        if !any && (partial || kind == Time) {
            return Err(invalid(rt));
        }
        Ok(fields)
    }
    fn merge(&mut self, rt: &mut JsRuntime, t: Stamp) -> JsResult<()> {
        if t.kind.calendar() {
            let p = Parts::from(t.cal, t.day()).ok_or_else(|| range(rt))?;
            if self.year.is_none()
                && self.era.is_none()
                && self.era_year.is_none()
                && t.kind != MonthDay
            {
                self.year = Some(p.y)
            }
            if self.month.is_none() && self.code.is_none() {
                self.code = Some(p.code())
            }
            self.day.get_or_insert(p.d);
        }
        if t.kind.time() {
            for (i, entry) in self.time.iter_mut().enumerate() {
                entry.get_or_insert(scalar(t.clock(), TIME_FIELDS[i]).unwrap() as i64);
            }
        }
        if t.kind == Zoned {
            self.zone = t.zone;
            self.offset.get_or_insert(t.offset());
        }
        Ok(())
    }
    fn day(
        &self,
        rt: &mut JsRuntime,
        cal: &'static str,
        kind: Kind,
        constrain: bool,
    ) -> JsResult<i64> {
        if kind == Time {
            return Ok(0);
        }
        let day = if kind == YearMonth {
            1
        } else {
            self.day.ok_or_else(|| invalid(rt))?
        };
        if self.month.is_none() && self.code.is_none() {
            return Err(invalid(rt));
        }
        let year = match (&self.era, self.era_year) {
            (Some(name), Some(n)) => {
                let y = calendar_math::era_year(cal, name, n).ok_or_else(|| range(rt))?;
                if self.year.is_some_and(|v| v != y) {
                    return Err(range(rt));
                }
                Some(y)
            }
            (None, None) => self.year,
            _ => return Err(invalid(rt)),
        };
        if kind == MonthDay && year.is_none() {
            if self.month.is_some() && cal != ISO {
                return Err(invalid(rt));
            }
            if cal == ISO {
                return calendar_math::fields(cal, 1972, self.month, self.code, day, constrain)
                    .ok_or_else(|| range(rt));
            }
            return calendar_math::reference(
                cal,
                self.code.ok_or_else(|| invalid(rt))?,
                day,
                constrain,
            )
            .ok_or_else(|| range(rt));
        }
        let y = year.ok_or_else(|| invalid(rt))?;
        // PlainMonthDay uses an ISO year only for leap-day validation.
        let y = if kind == MonthDay && cal == ISO {
            2000 + y.rem_euclid(400)
        } else {
            y
        };
        let day = calendar_math::fields(cal, y, self.month, self.code, day, constrain)
            .ok_or_else(|| range(rt))?;
        if kind == MonthDay {
            let p = Parts::from(cal, day).ok_or_else(|| range(rt))?;
            return calendar_math::reference(cal, p.code(), p.d, constrain)
                .ok_or_else(|| range(rt));
        }
        Ok(day)
    }
    fn finish(
        self,
        rt: &mut JsRuntime,
        kind: Kind,
        cal: &'static str,
        opts: &JsVal,
        prefer: bool,
    ) -> JsResult<Stamp> {
        if kind == Zoned && self.zone.is_none() {
            return Err(invalid(rt));
        }
        let (constrain, settings) = date_options(rt, kind, opts, prefer)?;
        let day = self.day(rt, cal, kind, constrain)?;
        let clock = time_fields(&self.time.map(Option::unwrap_or_default), constrain)
            .ok_or_else(|| range(rt))?;
        let wall = epoch(day) + clock;
        let ns = if let Some(z) = self.zone {
            zone::interpret(rt, z, wall, self.offset, settings, false)?
        } else {
            wall
        };
        Stamp {
            kind,
            ns,
            cal,
            zone: self.zone,
        }
        .check(rt)
    }
}

pub(super) fn from(rt: &mut JsRuntime, kind: Kind, v: &JsVal, opts: &JsVal) -> JsResult<Stamp> {
    if let Some(t) = Value::stamp(rt, v) {
        if t.kind == kind {
            if kind != Instant {
                date_options(rt, kind, opts, false)?;
            }
            return Ok(t);
        }
        if matches!(
            (kind, t.kind),
            (Instant, Zoned)
                | (Time, DateTime | Zoned)
                | (Date, DateTime | Zoned)
                | (DateTime, Date | Zoned)
        ) {
            if kind != Instant {
                date_options(rt, kind, opts, false)?;
            }
            return t.plain(kind).check(rt);
        }
    }
    if kind == Instant {
        let JsVal::Str(input) = rt.primitive(v, "string")? else {
            return Err(invalid(rt));
        };
        return string(rt, kind, &input, opts);
    }
    if let JsVal::Str(s) = v {
        return string(rt, kind, s, opts);
    }
    if !matches!(v, JsVal::Object(_)) {
        return Err(invalid(rt));
    }
    let cal = if kind == Time {
        ISO
    } else {
        calendar_for(rt, v)?
    };
    let fields = Fields::read(rt, v, kind, cal, false)?;
    fields.finish(rt, kind, cal, opts, false)
}
fn calendar_for(rt: &mut JsRuntime, v: &JsVal) -> JsResult<&'static str> {
    if let Some(t) = Value::stamp(rt, v)
        && t.kind.calendar()
    {
        return Ok(t.cal);
    }
    let id = rt.get_prop(v, "calendar")?;
    if undefined(&id) {
        Ok(ISO)
    } else {
        calendar(rt, &id)
    }
}
pub(super) fn with(rt: &mut JsRuntime, t: Stamp, v: &JsVal, opts: &JsVal) -> JsResult {
    if !matches!(v, JsVal::Object(_))
        || Value::stamp(rt, v).is_some_and(|v| v.kind != Instant)
        || !undefined(&rt.get_prop(v, "calendar")?)
        || !undefined(&rt.get_prop(v, "timeZone")?)
    {
        return Err(invalid(rt));
    }
    let mut fields = Fields::read(rt, v, t.kind, t.cal, true)?;
    fields.merge(rt, t)?;
    fields.finish(rt, t.kind, t.cal, opts, true)?.allocate(rt)
}
pub(super) fn relative(rt: &mut JsRuntime, v: &JsVal) -> JsResult<Stamp> {
    if let Some(t) = Value::stamp(rt, v) {
        if t.kind == Zoned {
            return Ok(t);
        }
        if matches!(t.kind, Date | DateTime) {
            let mut d = t.plain(Date);
            d.kind = DateTime;
            return Ok(d);
        }
    }
    if let JsVal::Str(s) = v {
        if parse::iso(s, Zoned).is_some() {
            return string(rt, Zoned, s, &JsVal::Undefined);
        }
        let mut d = string(rt, Date, s, &JsVal::Undefined)?;
        d.kind = DateTime;
        return Ok(d);
    }
    if !matches!(v, JsVal::Object(_)) {
        return Err(invalid(rt));
    }
    let cal = calendar_for(rt, v)?;
    let mut fields = Fields::read(rt, v, Zoned, cal, false)?;
    let kind = if fields.zone.is_some() {
        Zoned
    } else {
        time_fields(&fields.time.map(Option::unwrap_or_default), true).ok_or_else(|| range(rt))?;
        fields.time = [None; 6];
        Date
    };
    let mut value = fields.finish(rt, kind, cal, &JsVal::Undefined, false)?;
    if kind == Date {
        value.kind = DateTime;
    }
    Ok(value)
}
pub(super) fn partial(rt: &mut JsRuntime, t: Stamp, kind: Kind) -> JsResult<Stamp> {
    let p = Parts::from(t.cal, t.day()).ok_or_else(|| range(rt))?;
    let day = if kind == YearMonth {
        p.first()
    } else {
        calendar_math::reference(t.cal, p.code(), p.d, true).ok_or_else(|| range(rt))?
    };
    Stamp {
        kind,
        ns: epoch(day),
        cal: t.cal,
        zone: None,
    }
    .check(rt)
}
pub(super) fn date(rt: &mut JsRuntime, t: Stamp, v: &JsVal) -> JsResult {
    if !matches!(t.kind, YearMonth | MonthDay) {
        return t.plain(Date).allocate(rt);
    }
    if !matches!(v, JsVal::Object(_)) {
        return Err(invalid(rt));
    }
    let p = Parts::from(t.cal, t.day()).ok_or_else(|| range(rt))?;
    let mut fields = Fields {
        code: Some(p.code()),
        ..Default::default()
    };
    if t.kind == YearMonth {
        let day = rt.get_prop(v, "day")?;
        if undefined(&day) {
            return Err(invalid(rt));
        }
        fields.day = Some(positive(rt, &day)?);
        fields.year = Some(p.y);
    } else {
        fields.day = Some(p.d);
        if calendar_math::eras(t.cal) {
            let era = rt.get_prop(v, "era")?;
            if !undefined(&era) {
                fields.era = Some(rt.checked_text(&era)?.to_string())
            }
            let era_year = rt.get_prop(v, "eraYear")?;
            if !undefined(&era_year) {
                fields.era_year = Some(integer(rt, &era_year)?)
            }
        }
        let year = rt.get_prop(v, "year")?;
        if !undefined(&year) {
            fields.year = Some(integer(rt, &year)?)
        }
    }
    fields
        .finish(rt, Date, t.cal, &JsVal::Undefined, false)?
        .allocate(rt)
}
fn time(rt: &mut JsRuntime, v: &JsVal) -> JsResult<i128> {
    if undefined(v) {
        Ok(0)
    } else {
        Ok(from(rt, Time, v, &JsVal::Undefined)?.clock())
    }
}
pub(super) fn with_time(rt: &mut JsRuntime, t: Stamp, v: &JsVal) -> JsResult {
    let day = t.day();
    let clock = time(rt, v)?;
    let mut result = t;
    result.ns = if let Some(z) = t.zone {
        if undefined(v) {
            zone::start(z, day)
        } else {
            zone::resolve(z, epoch(day) + clock, "compatible").ok_or_else(|| range(rt))?
        }
    } else {
        result.kind = DateTime;
        epoch(day) + clock
    };
    result.allocate(rt)
}
pub(super) fn zoned(rt: &mut JsRuntime, t: Stamp, v: &JsVal, opts: &JsVal) -> JsResult {
    let (z, ns) = match t.kind {
        Instant => (zone::from(rt, v)?, t.ns),
        Date => {
            let (z, clock) = if matches!(v, JsVal::Object(_)) {
                let name = rt.get_prop(v, "timeZone")?;
                if !undefined(&name) {
                    let z = zone::from(rt, &name)?;
                    (z, rt.get_prop(v, "plainTime")?)
                } else {
                    (zone::from(rt, v)?, JsVal::Undefined)
                }
            } else {
                (zone::from(rt, v)?, JsVal::Undefined)
            };
            let day = t.day();
            let ns = if undefined(&clock) {
                zone::start(z, day)
            } else {
                zone::resolve(z, epoch(day) + time(rt, &clock)?, "compatible")
                    .ok_or_else(|| range(rt))?
            };
            (z, ns)
        }
        _ => {
            let z = zone::from(rt, v)?;
            let opts = options(rt, opts)?;
            let mode = zone::disambiguation(rt, opts)?;
            (z, zone::resolve(z, t.ns, mode).ok_or_else(|| range(rt))?)
        }
    };
    Stamp {
        kind: Zoned,
        cal: t.cal,
        ns,
        zone: Some(z),
    }
    .allocate(rt)
}
