//! Bounded, allocation-free parsing of Temporal's ISO and RFC 9557 forms.
//! The syntax checker also handles ignored annotations. Unknown critical
//! annotations fail even when the requested type will discard the zone.
use super::*;

#[derive(Default, Debug)]
pub(super) struct Iso<'a> {
    pub day: i64,
    pub time: Option<i128>,
    pub offset: Option<i128>,
    pub offset_seconds: bool,
    pub utc: bool,
    pub zone: Option<&'a str>,
    pub calendar: Option<&'a str>,
    pub short: bool,
}
impl Iso<'_> {
    pub fn wall(&self) -> i128 {
        epoch(self.day) + self.time.unwrap_or_default()
    }
}

struct Cursor<'a>(&'a str);
impl Cursor<'_> {
    fn take(&mut self, b: u8) -> bool {
        if self.0.as_bytes().first() == Some(&b) {
            self.0 = &self.0[1..];
            true
        } else {
            false
        }
    }
    fn number(&mut self, len: usize) -> Option<i64> {
        let (digits, rest) = self.0.split_at_checked(len)?;
        let mut n = 0;
        for b in digits.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            n = n * 10 + i64::from(b - b'0');
        }
        self.0 = rest;
        Some(n)
    }
    fn year(&mut self) -> Option<i64> {
        if self.take(b'-') {
            let y = self.number(6)?;
            return (y != 0).then_some(-y);
        }
        if self.take(b'+') {
            return self.number(6);
        }
        self.number(4)
    }
    fn clock(&mut self, offset: bool, minute_only: bool) -> Option<i128> {
        let hour = self.number(2)?;
        if hour > 23 {
            return None;
        }
        let mut ns = i128::from(hour) * HOUR;
        let extended = self.take(b':');
        if !extended && !self.0.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return Some(ns);
        }
        let minute = self.number(2)?;
        if minute > 59 {
            return None;
        }
        ns += i128::from(minute) * MINUTE;
        if minute_only
            || (extended && !self.take(b':'))
            || (!extended && !self.0.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            return Some(ns);
        }
        let second = self.number(2)?;
        if second > 60 || (offset && second == 60) {
            return None;
        }
        ns += i128::from(second.min(59)) * SECOND;
        if self.take(b'.') || self.take(b',') {
            ns += fraction(self.0)?;
            self.0 = "";
        }
        Some(ns)
    }
}
pub(super) fn fraction(s: &str) -> Option<i128> {
    if s.is_empty() || s.len() > 9 {
        return None;
    }
    Some(i128::from(Cursor(s).number(s.len())?) * 10i128.pow(9 - s.len() as u32))
}
pub(super) fn offset(s: &str, minute_only: bool) -> Option<i128> {
    let mut p = Cursor(s);
    let sign = if p.take(b'-') {
        -1
    } else if p.take(b'+') {
        1
    } else {
        return None;
    };
    let ns = p.clock(true, minute_only)?;
    p.0.is_empty().then_some(sign * ns)
}
fn zone_syntax(s: &str) -> bool {
    if s.starts_with(['+', '-']) {
        return offset(s, true).is_some();
    }
    s.split('/').all(|name| {
        let mut bytes = name.bytes();
        bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'.'))
            && bytes.all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    })
}
fn annotations<'a>(text: &'a str, iso: &mut Iso<'a>) -> Option<&'a str> {
    let mut pieces = text.split('[');
    let core = pieces.next()?;
    let (mut saw_key, mut critical_calendar) = (false, false);
    for a in pieces {
        let a = a.strip_suffix(']')?;
        let critical = a.starts_with('!');
        let a = a.strip_prefix('!').unwrap_or(a);
        if let Some((key, value)) = a.split_once('=') {
            saw_key = true;
            let mut chars = key.bytes();
            let start = |b: u8| b.is_ascii_lowercase() || b == b'_';
            if !chars.next().is_some_and(start)
                || !chars.all(|b| start(b) || b.is_ascii_digit() || b == b'-')
                || !value
                    .split('-')
                    .all(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_alphanumeric()))
            {
                return None;
            }
            if key == "u-ca" {
                if iso.calendar.is_some() && (critical || critical_calendar) {
                    return None;
                }
                critical_calendar = critical;
                iso.calendar.get_or_insert(value);
            } else if critical {
                return None;
            }
        } else {
            if saw_key || iso.zone.is_some() || !zone_syntax(a) {
                return None;
            }
            iso.zone = Some(a);
        }
    }
    Some(core)
}
fn short_month_day(s: &str) -> Option<i64> {
    let mut p = Cursor(s.strip_prefix("--").unwrap_or(s));
    let m = p.number(2)?;
    p.take(b'-');
    let d = p.number(2)?;
    if !p.0.is_empty() {
        return None;
    }
    civil(1972, m, d, false)
}
fn short_year_month(s: &str) -> Option<i64> {
    let mut p = Cursor(s);
    let y = p.year()?;
    p.take(b'-');
    let m = p.number(2)?;
    if !p.0.is_empty() {
        return None;
    }
    civil(y, m, 1, false)
}
fn date(s: &str) -> Option<i64> {
    let mut p = Cursor(s);
    let y = p.year()?;
    let sep = p.take(b'-');
    let m = p.number(2)?;
    if p.take(b'-') != sep {
        return None;
    }
    let d = p.number(2)?;
    if !p.0.is_empty() {
        return None;
    }
    civil(y, m, d, false)
}
pub(super) fn iso(s: &str, kind: Kind) -> Option<Iso<'_>> {
    if !s.is_ascii() || s.is_empty() {
        return None;
    }
    let mut result = Iso::default();
    let core = annotations(s, &mut result)?;
    let short = match kind {
        YearMonth => short_year_month(core),
        MonthDay => short_month_day(core),
        _ => None,
    };
    if let Some(day) = short {
        if result
            .calendar
            .is_some_and(|s| !s.eq_ignore_ascii_case(ISO))
        {
            return None;
        }
        result.day = day;
        result.short = true;
        return Some(result);
    }
    let clock = if let Some(i) = core.find(['T', 't', ' ']) {
        if i == 0 {
            if kind != Time || core.starts_with(' ') {
                return None;
            }
        } else {
            result.day = date(&core[..i])?;
        }
        &core[i + 1..]
    } else if kind == Time {
        if short_month_day(core).is_some() || short_year_month(core).is_some() {
            return None;
        }
        core
    } else {
        if kind == Instant {
            return None;
        }
        result.day = date(core)?;
        if kind == Zoned && result.zone.is_none() {
            return None;
        }
        return Some(result);
    };
    let split = clock.find(['+', '-', 'z', 'Z']).unwrap_or(clock.len());
    let mut p = Cursor(&clock[..split]);
    result.time = Some(p.clock(false, false)?);
    if !p.0.is_empty() {
        return None;
    }
    match &clock[split..] {
        "" if kind == Instant => return None,
        "" => {}
        "z" | "Z" => {
            if !matches!(kind, Instant | Zoned) {
                return None;
            }
            result.utc = true;
            result.offset = Some(0);
        }
        suffix => {
            result.offset = Some(offset(suffix, false)?);
            result.offset_seconds = suffix.len() > 6;
        }
    }
    if kind == Zoned && result.zone.is_none() {
        return None;
    }
    Some(result)
}
/// A time zone or calendar argument may itself be a date / time string.
pub(super) fn annotated(text: &str) -> Option<Iso<'_>> {
    [Zoned, Instant, DateTime, Time, YearMonth, MonthDay]
        .into_iter()
        .find_map(|k| iso(text, k))
}
