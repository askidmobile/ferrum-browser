//! Calendar fields and month arithmetic. The ordinal month can differ
//! from the stable month code before and after an inserted leap month.
use super::*;
use calendar::{Year as YearData, year_data};

pub(super) fn eras(cal: &str) -> bool {
    !matches!(cal, ISO | "chinese" | "dangi")
}
fn era(cal: &str, year: i64, date: (i64, i64, i64)) -> Option<(&'static str, i64)> {
    let pair = |pos, neg| {
        if year > 0 {
            (pos, year)
        } else {
            (neg, 1 - year)
        }
    };
    Some(match cal {
        "japanese" if date < (1873, 1, 1) => pair("ce", "bce"),
        "japanese" => {
            for (start, name) in [
                ((2019, 5, 1), "reiwa"),
                ((1989, 1, 8), "heisei"),
                ((1926, 12, 25), "showa"),
                ((1912, 7, 30), "taisho"),
                ((1868, 10, 23), "meiji"),
            ] {
                if date >= start {
                    return Some((name, year - start.0 + 1));
                }
            }
            pair("ce", "bce")
        }
        "gregory" => pair("ce", "bce"),
        "roc" => pair("roc", "broc"),
        "buddhist" => ("be", year),
        "coptic" | "hebrew" => ("am", year),
        "ethioaa" => ("aa", year),
        "ethiopic" => {
            if year >= 1 {
                ("am", year)
            } else {
                ("aa", year + 5500)
            }
        }
        "indian" => ("shaka", year),
        "persian" => ("ap", year),
        c if c.starts_with("islamic-") => pair("ah", "bh"),
        _ => return None,
    })
}
pub(super) fn era_year(cal: &str, era: &str, n: i64) -> Option<i64> {
    match (cal, era) {
        ("japanese" | "gregory", "ce" | "ad")
        | ("buddhist", "be")
        | ("roc", "roc")
        | ("ethioaa", "aa")
        | ("hebrew" | "ethiopic" | "coptic", "am")
        | ("indian", "shaka")
        | ("persian", "ap") => Some(n),
        ("japanese" | "gregory", "bce" | "bc") | ("roc", "broc") => 1i64.checked_sub(n),
        ("japanese", name) => n.checked_add(match name {
            "reiwa" => 2018,
            "heisei" => 1988,
            "showa" => 1925,
            "taisho" => 1911,
            "meiji" => 1867,
            _ => return None,
        }),
        ("ethiopic", "aa") => n.checked_sub(5500),
        (c, "ah") if c.starts_with("islamic-") => Some(n),
        (c, "bh") if c.starts_with("islamic-") => 1i64.checked_sub(n),
        _ => None,
    }
}
fn arithmetic_year(cal: &str, day: i64) -> Option<i64> {
    let y = civil_from_days(day).0;
    Some(match cal {
        ISO | "gregory" | "japanese" => y,
        "buddhist" => y + 543,
        "roc" => y - 1911,
        _ => {
            let date = calendar::convert(day, cal)?;
            if cal == "ethiopic" && date.era == 0 {
                date.year - 5500
            } else if cal.starts_with("islamic-") && date.era == 1 {
                1 - date.year
            } else {
                date.year
            }
        }
    })
}
fn count(data: YearData) -> i64 {
    if data.lengths[12] > 0 { 13 } else { 12 }
}
fn year_days(data: YearData) -> i64 {
    data.lengths.iter().map(|&v| i64::from(v)).sum()
}
fn start(data: YearData, m: i64) -> i64 {
    data.first
        + data.lengths[..m as usize - 1]
            .iter()
            .map(|&v| i64::from(v))
            .sum::<i64>()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Code(pub i64, pub bool);
impl Code {
    pub fn parse(s: &str) -> Option<Self> {
        let plain = s.strip_suffix('L').unwrap_or(s);
        let s2 = plain.strip_prefix('M')?;
        if s2.len() != 2 || !s2.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self(s2.parse().ok()?, plain.len() != s.len()))
    }
    pub fn name(self) -> String {
        format!("M{:02}{}", self.0, if self.1 { "L" } else { "" })
    }
    pub fn valid(self, cal: &str) -> bool {
        if self.1 {
            return match cal {
                "chinese" | "dangi" => (1..=12).contains(&self.0),
                "hebrew" => self.0 == 5,
                _ => false,
            };
        }
        let max = if matches!(cal, "ethiopic" | "ethioaa" | "coptic") {
            13
        } else {
            12
        };
        (1..=max).contains(&self.0)
    }
    fn ordinal(self, cal: &str, year: YearData, constrain: bool) -> Option<i64> {
        if !self.valid(cal) {
            return None;
        }
        let leap = year.leap as i64;
        if self.1 {
            if leap == self.0 + 1 {
                return Some(leap);
            }
            if !constrain {
                return None;
            }
            if cal == "hebrew" {
                return Some(6);
            }
        }
        Some(self.0 + i64::from(leap > 0 && self.0 >= leap))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Parts {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    data: YearData,
}
impl Parts {
    pub fn from(cal: &str, day: i64) -> Option<Self> {
        let y = arithmetic_year(cal, day)?;
        let data = year_data(y, cal)?;
        let mut offset = day - data.first;
        if offset < 0 {
            return None;
        }
        for (i, n) in data.lengths.iter().copied().enumerate() {
            if offset < i64::from(n) {
                return Some(Self {
                    y,
                    m: i as i64 + 1,
                    d: offset + 1,
                    data,
                });
            }
            offset -= i64::from(n);
        }
        None
    }
    pub fn code(self) -> Code {
        let leap = self.data.leap as i64;
        Code(
            self.m - i64::from(leap > 0 && self.m >= leap),
            self.m == leap,
        )
    }
    pub fn first(self) -> i64 {
        start(self.data, self.m)
    }
    pub fn length(self) -> i64 {
        i64::from(self.data.lengths[self.m as usize - 1])
    }
}
fn adjust(n: i64, max: i64, constrain: bool) -> Option<i64> {
    if (1..=max).contains(&n) {
        Some(n)
    } else if constrain {
        Some(n.clamp(1, max))
    } else {
        None
    }
}
pub(super) fn fields(
    cal: &str,
    y: i64,
    month: Option<i64>,
    code: Option<Code>,
    day: i64,
    constrain: bool,
) -> Option<i64> {
    let data = year_data(y, cal)?;
    let m = if let Some(code) = code {
        let m = code.ordinal(cal, data, constrain)?;
        if month.is_some_and(|n| n != m) {
            return None;
        }
        m
    } else {
        adjust(month?, count(data), constrain)?
    };
    let d = adjust(day, i64::from(data.lengths[m as usize - 1]), constrain)?;
    Some(start(data, m) + d - 1)
}
pub(super) fn reference(cal: &str, code: Code, d: i64, constrain: bool) -> Option<i64> {
    if cal == ISO {
        return fields(ISO, 1972, None, Some(code), d, constrain);
    }
    if !code.valid(cal) {
        return None;
    }
    // ECMA-402 Era and MonthCode, Table 6. Only these leap-month
    // combinations have a reference date. An unattested day in a leap
    // month constrains to the same day in its regular month.
    if matches!(cal, "chinese" | "dangi") {
        let d = adjust(d, 30, constrain)?;
        let reference = match (code.0, code.1, d) {
            (1 | 11, false, 30) => 1970,
            (3, false, 30) => {
                if cal == "dangi" {
                    1968
                } else {
                    1966
                }
            }
            (4, false, 30) => 1970,
            (6 | 8, false, 30) => 1971,
            (_, false, _) => 1972,
            (3..=7, true, 30) => [1955, 1944, 1952, 1941, 1938][(code.0 - 3) as usize],
            (11, true, 11..=29) => 2034,
            (2..=11, true, 1..=29) => {
                [1947, 1966, 1963, 1971, 1960, 1968, 1957, 2014, 1984, 2033][(code.0 - 2) as usize]
            }
            _ if constrain => return reference(cal, Code(code.0, false), d, false),
            _ => return None,
        };
        // Choose the last matching civil date in the specified ISO
        // year. Even part of the eleventh month may lie in January.
        return [reference, reference - 1]
            .into_iter()
            .filter_map(|y| fields(cal, y, None, Some(code), d, false))
            .find(|&day| civil_from_days(day).0 == reference);
    }
    let limit = days_from_civil(1972, 12, 31);
    let year = arithmetic_year(cal, limit)?;
    let mut best = None;
    let mut longest = 0;
    for k in 0..=512 {
        let y = year - k;
        let Some(data) = year_data(y, cal) else { break };
        let Some(m) = code.ordinal(cal, data, false) else {
            continue;
        };
        let len = i64::from(data.lengths[m as usize - 1]);
        let day = start(data, m) + d.min(len) - 1;
        if day > limit {
            continue;
        }
        if d <= len {
            return Some(day);
        }
        if constrain && len > longest {
            best = Some(day);
            longest = len
        }
    }
    best
}
fn week(day: i64) -> (i64, i64) {
    let thursday = day + 3 - (day + 3).rem_euclid(7);
    let year = civil_from_days(thursday).0;
    let week = 1 + (thursday - days_from_civil(year, 1, 1)) / 7;
    (year, week)
}
pub(super) fn get(rt: &mut JsRuntime, t: Stamp, key: &str) -> JsResult {
    if key == "calendarId" {
        return Ok(JsVal::str(t.cal));
    }
    let day = t.day();
    let p = Parts::from(t.cal, day).ok_or_else(|| range(rt))?;
    let era = era(t.cal, p.y, t.date());
    Ok(match key {
        "era" => era.map(|v| JsVal::str(v.0)).unwrap_or(JsVal::Undefined),
        "eraYear" => era.map(|v| number(v.1)).unwrap_or(JsVal::Undefined),
        "year" => number(p.y),
        "month" => number(p.m),
        "day" => number(p.d),
        "monthCode" => JsVal::str(p.code().name()),
        "dayOfWeek" => number(1 + (day + 3).rem_euclid(7)),
        "dayOfYear" => number(1 + day - p.data.first),
        "daysInWeek" => number(7),
        "daysInMonth" => number(p.length()),
        "daysInYear" => number(year_days(p.data)),
        "monthsInYear" => number(count(p.data)),
        "inLeapYear" => JsVal::Bool(match t.cal {
            "hebrew" | "chinese" | "dangi" => p.data.leap != 0,
            c if c.starts_with("islamic-") => year_days(p.data) > 354,
            _ => year_days(p.data) > 365,
        }),
        "weekOfYear" if t.cal == ISO => number(week(day).1),
        "yearOfWeek" if t.cal == ISO => number(week(day).0),
        _ => JsVal::Undefined,
    })
}

/// Serial months permit constant-time large jumps. Hebrew months repeat
/// every 19 years. The observed East Asian tables have a finite extent.
fn serial(cal: &str, y: i64) -> Option<i64> {
    Some(match cal {
        "hebrew" => (235 * y - 234).div_euclid(19),
        "chinese" | "dangi" => calendar::month_number(cal, y)?,
        "coptic" | "ethiopic" | "ethioaa" => 13 * y,
        _ => 12 * y,
    })
}
fn shift(cal: &str, mut y: i64, mut m: i64, delta: i64) -> Option<(i64, i64)> {
    if delta == 0 {
        return Some((y, m));
    }
    if delta.unsigned_abs() > 8_000_000 {
        return None;
    }
    m += delta;
    if cal == "hebrew" {
        let blocks = (m - 1).div_euclid(235);
        y += 19 * blocks;
        m -= 235 * blocks;
    } else if matches!(cal, "dangi" | "chinese") {
        // Invert the mean year estimate and correct at a month boundary
        // below. Even a distance of several million months is bounded.
        let target = serial(cal, y)? + m - 1;
        y = 1970 + (target * 19).div_euclid(235);
        m = target - serial(cal, y)? + 1;
    } else {
        let per = if matches!(cal, "coptic" | "ethiopic" | "ethioaa") {
            13
        } else {
            12
        };
        return Some((y + (m - 1).div_euclid(per), 1 + (m - 1).rem_euclid(per)));
    }
    while m < 1 {
        y -= 1;
        m += count(year_data(y, cal)?);
    }
    loop {
        let n = count(year_data(y, cal)?);
        if m <= n {
            break;
        }
        m -= n;
        y += 1;
    }
    Some((y, m))
}
pub(super) fn months(cal: &str, a: Parts, b: Parts) -> Option<i64> {
    Some(serial(cal, b.y)? - serial(cal, a.y)? + b.m - a.m)
}
pub(super) fn add(cal: &str, day: i64, years: i64, months: i64, constrain: bool) -> Option<i64> {
    if years == 0 && months == 0 {
        return Some(day);
    }
    let original = Parts::from(cal, day)?;
    let y = original.y.checked_add(years)?;
    let m = original
        .code()
        .ordinal(cal, year_data(y, cal)?, constrain)?;
    let (y, m) = shift(cal, y, m, months)?;
    fields(cal, y, Some(m), None, original.d, constrain)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn month_boundaries_roundtrip_and_match_display_calendar() {
        for &cal in calendar::SUPPORTED {
            for year in 1990..=2035 {
                let day = days_from_civil(year, 7, 1);
                let p = Parts::from(cal, day).unwrap_or_else(|| panic!("{cal} {year}"));
                let data = p.data;
                for m in 1..=count(data) {
                    let first = start(data, m);
                    for d in [first, first + i64::from(data.lengths[m as usize - 1]) - 1] {
                        let parts = Parts::from(cal, d).unwrap();
                        assert_eq!((parts.y, parts.m), (p.y, m), "{cal} {year} {d}");
                        let shown = calendar::convert(d, cal).unwrap();
                        assert_eq!(shown.day, parts.d, "{cal} {year} {d}");
                        assert_eq!(
                            fields(cal, parts.y, None, Some(parts.code()), parts.d, false),
                            Some(d)
                        );
                    }
                }
            }
        }
    }
}
