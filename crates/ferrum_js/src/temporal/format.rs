use super::*;
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Precision {
    Auto,
    MinuteOnly,
    Digits(usize),
}
impl Precision {
    fn step(self) -> i128 {
        match self {
            Self::Auto => 1,
            Self::MinuteOnly => MINUTE,
            Self::Digits(d) => 10i128.pow(9 - d as u32),
        }
    }
    fn fractional(self, ns: i128) -> String {
        if matches!(self, Self::Digits(0) | Self::MinuteOnly) {
            return String::new();
        }
        let digits = format!(".{:09}", ns.rem_euclid(SECOND));
        match self {
            Self::Auto => digits.trim_end_matches('0').trim_end_matches('.').into(),
            Self::Digits(n) => digits[..n + 1].into(),
            _ => String::new(),
        }
    }
}
fn digits(rt: &mut JsRuntime, opts: &JsVal) -> JsResult<Precision> {
    let v = option(rt, opts, "fractionalSecondDigits")?;
    match v {
        JsVal::Undefined => Ok(Precision::Auto),
        JsVal::Number(n) if (0.0..10.).contains(&n) => Ok(Precision::Digits(n as usize)),
        JsVal::Number(_) => Err(range(rt)),
        _ if &*rt.checked_text(&v)? == "auto" => Ok(Precision::Auto),
        _ => Err(range(rt)),
    }
}
fn precision(
    rt: &mut JsRuntime,
    unit: Option<Unit>,
    d: Precision,
    span: bool,
) -> JsResult<Precision> {
    Ok(match unit {
        Some(Second) => Precision::Digits(0),
        Some(Milli) => Precision::Digits(3),
        Some(Micro) => Precision::Digits(6),
        Some(Nano) => Precision::Digits(9),
        Some(Minute) if !span => Precision::MinuteOnly,
        Some(_) => return Err(range(rt)),
        None => d,
    })
}
pub(super) fn duration(rt: &mut JsRuntime, mut span: Span, opts: &JsVal) -> JsResult {
    let opts = options(rt, opts)?;
    let d = digits(rt, opts)?;
    let mode = mode(rt, opts, Mode::Trunc)?;
    let unit = unit(rt, opts, "smallestUnit")?;
    let precision = precision(rt, unit, d, true)?;
    if precision.step() != 1 {
        let rounded = mode.round(span.fixed(), precision.step());
        let mut result = Span::balance(rounded, span.largest().clamp(Day, Second));
        result.0[..3].copy_from_slice(&span.0[..3]);
        span = result.checked(rt)?;
    }
    let mut out = String::from(if span.sign() < 0 { "-P" } else { "P" });
    let time = span.time().abs();
    let parts = span.0.map(i128::abs);
    for (value, letter) in parts[..4].iter().zip(['Y', 'M', 'W', 'D']) {
        if *value != 0 {
            write!(out, "{value}{letter}").unwrap()
        }
    }
    if time != 0 || span.sign() == 0 || precision != Precision::Auto {
        out.push('T');
        if parts[4] != 0 {
            write!(out, "{}H", parts[4]).unwrap()
        }
        if parts[5] != 0 {
            write!(out, "{}M", parts[5]).unwrap()
        }
        let seconds = time - parts[4] * HOUR - parts[5] * MINUTE;
        if seconds != 0 || span.sign() == 0 || precision != Precision::Auto {
            write!(
                out,
                "{}{}S",
                seconds / SECOND,
                precision.fractional(seconds)
            )
            .unwrap();
        }
    }
    Ok(JsVal::str(out))
}
fn clock(time: i128, precision: Precision) -> String {
    let mut s = format!("{:02}:{:02}", time / HOUR, time / MINUTE % 60);
    if precision != Precision::MinuteOnly {
        write!(
            s,
            ":{:02}{}",
            time / SECOND % 60,
            precision.fractional(time)
        )
        .unwrap();
    }
    s
}
pub(super) fn offset(ns: i128, minutes: bool) -> String {
    let n = if minutes {
        Mode::HalfExpand.round(ns, MINUTE)
    } else {
        ns
    };
    let abs = n.abs();
    let mut s = format!(
        "{}{:02}:{:02}",
        if n < 0 { "-" } else { "+" },
        abs / HOUR,
        abs / MINUTE % 60
    );
    if !minutes && abs % MINUTE != 0 {
        write!(
            s,
            ":{:02}{}",
            abs / SECOND % 60,
            Precision::Auto.fractional(abs)
        )
        .unwrap();
    }
    s
}
pub(super) fn stamp(rt: &mut JsRuntime, mut t: Stamp, opts: &JsVal) -> JsResult {
    let opts = options(rt, opts)?;
    let kind = t.kind;
    let calendar = if kind.calendar() {
        choice(
            rt,
            opts,
            "calendarName",
            &["auto", "always", "critical", "never"],
        )?
    } else {
        "never"
    };
    let time = kind.time() || kind == Instant;
    let d = if time {
        digits(rt, opts)?
    } else {
        Precision::Auto
    };
    let show_offset = kind != Zoned || choice(rt, opts, "offset", &["auto", "never"])? != "never";
    let rounding = if time {
        mode(rt, opts, Mode::Trunc)?
    } else {
        Mode::Trunc
    };
    let unit = if time {
        unit(rt, opts, "smallestUnit")?
    } else {
        None
    };
    if kind == Instant {
        let value = option(rt, opts, "timeZone")?;
        if !undefined(&value) {
            t.zone = Some(zone::from(rt, &value)?)
        }
    }
    let zone_name = if kind == Zoned {
        choice(rt, opts, "timeZoneName", &["auto", "never", "critical"])?
    } else {
        "never"
    };
    let digits = precision(rt, unit, d, false)?;
    if time {
        t.ns = if matches!(kind, Zoned | Instant) {
            rounding.positive(t.ns, digits.step())
        } else {
            t.ns - t.clock() + rounding.positive(t.clock(), digits.step())
        };
        if kind == Time {
            t.ns = t.ns.rem_euclid(DAY);
        }
    }
    t.check(rt)?;
    let (y, m, d) = t.date();
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("{y:+07}")
    };
    let full = t.cal != ISO || matches!(calendar, "always" | "critical");
    let mut out = match kind {
        Time => String::new(),
        YearMonth if !full => format!("{year}-{m:02}"),
        MonthDay if !full => format!("{m:02}-{d:02}"),
        _ => format!("{year}-{m:02}-{d:02}"),
    };
    if time {
        if kind != Time {
            out.push('T')
        }
        out.push_str(&clock(t.clock(), digits));
    }
    if let Some(zone) = t.zone {
        if show_offset {
            out.push_str(&offset(t.offset(), true));
        }
        if zone_name != "never" {
            write!(
                out,
                "[{}{}]",
                if zone_name == "critical" { "!" } else { "" },
                zone.name()
            )
            .unwrap();
        }
    } else if kind == Instant {
        out.push('Z')
    }
    if matches!(calendar, "always" | "critical") || (calendar == "auto" && t.cal != ISO) {
        write!(
            out,
            "[{}u-ca={}]",
            if calendar == "critical" { "!" } else { "" },
            t.cal
        )
        .unwrap();
    }
    Ok(JsVal::str(out))
}
pub(super) fn locale(rt: &mut JsRuntime, t: Stamp, args: &[JsVal]) -> JsResult {
    crate::intl::dates::temporal(rt, args, t.into())
}
pub(super) fn locale_duration(rt: &mut JsRuntime, span: Span, args: &[JsVal]) -> JsResult {
    crate::intl::duration::localized(rt, span.0, args)
}
