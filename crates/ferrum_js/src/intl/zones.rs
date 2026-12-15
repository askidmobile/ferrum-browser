//! IANA TZDB 2026f. See tools/timezone_tables.py and LICENSE-ZONES.txt.
//! An index over immutable data, with a shared transition list per zone.
//! Timestamps in this module are seconds. No local OS time zone database
//! or file system access is needed in the sandbox.
use crate::date::{civil_from_days, days_from_civil};

const TABLE: &[u8] = include_bytes!("zones.bin");
const COUNT: usize = u32_at(4) as usize;
const POOL: usize = 8 + COUNT * 12;
const DAY: i64 = 86400;

const fn u32_at(i: usize) -> u32 {
    u32::from_le_bytes([TABLE[i], TABLE[i + 1], TABLE[i + 2], TABLE[i + 3]])
}
fn u16_at(i: usize) -> usize {
    u16::from_le_bytes([TABLE[i], TABLE[i + 1]]) as usize
}
fn seconds(i: usize) -> i64 {
    u32_at(i) as i32 as i64
}
fn instant(i: usize) -> i64 {
    i64::from_le_bytes(TABLE[i..i + 8].try_into().unwrap())
}
fn name(index: usize) -> &'static str {
    let offset = POOL + u32_at(8 + index * 12) as usize;
    let rest = &TABLE[offset..];
    let len = rest.iter().position(|b| *b == 0).unwrap();
    std::str::from_utf8(&rest[..len]).unwrap()
}
fn primary(index: usize) -> usize {
    u16_at(8 + index * 12 + 4)
}
pub(super) fn names(region: Option<&str>) -> Vec<&'static str> {
    let mut entries = Vec::new();
    for index in 0..COUNT {
        let row = 8 + index * 12;
        if primary(index) == index
            && region.is_none_or(|r| r.as_bytes() == &TABLE[row + 6..row + 8])
        {
            entries.push(name(index))
        }
    }
    entries.sort_unstable();
    entries
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Zone {
    Named(usize),
    Fixed(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Offset {
    pub seconds: i64,
    pub daylight: bool,
}
fn transition(year: i64, rule: usize, prev: i64) -> i64 {
    let month = i64::from(TABLE[rule]);
    let week = i64::from(TABLE[rule + 1]);
    let weekday = i64::from(TABLE[rule + 2]);
    let first = days_from_civil(year, month, 1);
    let mut day = first + (weekday - first - 4).rem_euclid(7) + (week - 1) * 7;
    // The fifth occurrence denotes the last one, even for a short month.
    if week == 5 && civil_from_days(day).1 != month {
        day -= 7
    }
    day * DAY + seconds(rule + 3) - prev
}
fn recurring(t: i64, rule: usize) -> Offset {
    let std = seconds(rule);
    let dst = seconds(rule + 4);
    if std == dst {
        return Offset {
            seconds: std,
            daylight: false,
        };
    }
    let year = civil_from_days((t + std).div_euclid(DAY)).0;
    let enter = transition(year, rule + 8, std);
    let leave = transition(year, rule + 15, dst);
    let daylight = if enter < leave {
        (enter..leave).contains(&t)
    } else {
        t >= enter || t < leave
    };
    Offset {
        seconds: if daylight { dst } else { std },
        daylight,
    }
}
fn numeric(input: &str) -> Option<i32> {
    let sign = match input.as_bytes().first()? {
        b'-' => -1,
        b'+' => 1,
        _ => return None,
    };
    let clock = &input[1..];
    fn two(s: &str) -> Option<i32> {
        (s.len() == 2 && s.as_bytes().iter().all(u8::is_ascii_digit))
            .then(|| s.parse().ok())
            .flatten()
    }
    if !clock.is_ascii() {
        return None;
    }
    let (h, m) = match clock.len() {
        2 => (two(clock)?, 0),
        4 => (two(&clock[..2])?, two(&clock[2..])?),
        5 if clock.as_bytes()[2] == b':' => (two(&clock[..2])?, two(&clock[3..])?),
        _ => return None,
    };
    if h >= 24 || m >= 60 {
        return None;
    }
    Some(sign * (h * 3600 + m * 60))
}
/// A renderer uses one consistent zone for Date and all Intl services.
/// Every fresh renderer queries the host again.
pub(crate) fn local() -> Zone {
    use ferrum_platform::time_zone::{SystemZone, system_zone};
    static LOCAL: std::sync::OnceLock<Zone> = std::sync::OnceLock::new();
    *LOCAL.get_or_init(|| {
        match system_zone() {
            Some(SystemZone::Fixed(n)) => Some(Zone::Fixed(n)),
            Some(SystemZone::Iana(s)) => Zone::parse(&s),
            Some(SystemZone::Windows(key)) => super::ROOT
                .lookup(&format!("windows/{key}"))
                .and_then(Zone::parse),
            None => None,
        }
        .unwrap_or_else(|| Zone::parse("UTC").unwrap())
    })
}

impl Zone {
    pub(crate) fn parse(input: &str) -> Option<Self> {
        Some(Self::identifier(input)?.canonical())
    }
    pub(crate) fn canonical(self) -> Self {
        match self {
            Self::Named(i) => Self::Named(primary(i)),
            fixed => fixed,
        }
    }
    pub(crate) fn identifier(input: &str) -> Option<Self> {
        if let Some(num) = numeric(input) {
            return Some(Self::Fixed(num));
        }
        if !input.is_ascii() || input.len() > 64 {
            return None;
        }
        let (mut lo, mut hi) = (0, COUNT);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let lower = |b: u8| b.to_ascii_lowercase();
            match name(mid).bytes().map(lower).cmp(input.bytes().map(lower)) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(Self::Named(mid)),
            }
        }
        None
    }
    pub(crate) fn name(self) -> String {
        match self {
            Self::Named(i) => name(i).into(),
            Self::Fixed(n) => format!(
                "{}{:02}:{:02}",
                if n < 0 { "-" } else { "+" },
                n.abs() / 3600,
                n.abs() / 60 % 60
            ),
        }
    }
    pub(crate) fn offset(self, t: i64) -> Offset {
        let index = match self {
            Self::Fixed(n) => {
                return Offset {
                    seconds: i64::from(n),
                    daylight: false,
                };
            }
            Self::Named(i) => i,
        };
        let data = POOL + u32_at(8 + index * 12 + 8) as usize;
        let count = u16_at(data);
        let rows = data + 29;
        if count == 0 || t >= instant(rows + 13 * (count - 1)) {
            return recurring(t, data + 7);
        }
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if t < instant(rows + 13 * mid) {
                hi = mid
            } else {
                lo = mid + 1
            }
        }
        let at = if lo == 0 {
            data + 2
        } else {
            rows + 13 * (lo - 1) + 8
        };
        Offset {
            seconds: seconds(at),
            daylight: TABLE[at + 4] != 0,
        }
    }
    /// The nearest strictly later (or earlier) UTC second at which
    /// the total offset changes. Name-only and DST flag changes are
    /// not transitions for Temporal.
    pub(crate) fn transition(self, anchor: i64, next: bool) -> Option<i64> {
        let Self::Named(index) = self else {
            return None;
        };
        let data = POOL + u32_at(8 + index * 12 + 8) as usize;
        let count = u16_at(data);
        let rows = data + 29;
        let last = if count == 0 {
            i64::MIN
        } else {
            instant(rows + 13 * (count - 1))
        };
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let t = instant(rows + 13 * mid);
            if t < anchor || (next && t == anchor) {
                lo = mid + 1
            } else {
                hi = mid
            }
        }
        let changes =
            |t: i64| t != i64::MIN && self.offset(t - 1).seconds != self.offset(t).seconds;
        // Future rules also extend into dates outside the explicit table.
        if !next && anchor > last || next && lo == count {
            let rule = data + 7;
            let std = seconds(rule);
            let dst = seconds(rule + 4);
            if std != dst {
                let year = civil_from_days(anchor.div_euclid(DAY)).0;
                let mut best = None;
                for y in year - 1..=year + 1 {
                    for t in [transition(y, rule + 8, std), transition(y, rule + 15, dst)] {
                        let matches = if next { t > anchor } else { t < anchor };
                        if t > last
                            && matches
                            && changes(t)
                            && best.is_none_or(|b| if next { t < b } else { t > b })
                        {
                            best = Some(t);
                        }
                    }
                }
                if best.is_some() {
                    return best;
                }
            }
        }
        if next {
            for i in lo..count {
                let t = instant(rows + 13 * i);
                if changes(t) {
                    return Some(t);
                }
            }
            if count > 0 && last > anchor {
                return self.transition(last, true);
            }
        } else {
            for i in (0..lo).rev() {
                let t = instant(rows + 13 * i);
                if changes(t) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Resolve wall time with the ECMA-262 "compatible" policy. When the
    /// clock repeats or jumps, use the offset just before the transition.
    pub(crate) fn utc(self, wall: i64) -> i64 {
        let earlier = self.offset(wall - 2 * DAY).seconds;
        let later = self.offset(wall + 2 * DAY).seconds;
        if earlier == later || self.offset(wall - earlier).seconds == earlier {
            wall - earlier
        } else if self.offset(wall - later).seconds == later {
            wall - later
        } else {
            wall - earlier
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ts(y: i64, m: i64, d: i64, h: i64) -> i64 {
        days_from_civil(y, m, d) * DAY + h * 3600
    }
    #[test]
    fn aliases_have_a_single_canonical_territory() {
        assert_eq!(&TABLE[..4], b"FTZ1");
        assert_eq!(COUNT, 598);
        for i in 0..COUNT {
            let zone = Zone::parse(name(i)).unwrap();
            assert_eq!(zone, Zone::Named(primary(i)));
            assert_eq!(zone, Zone::parse(&zone.name()).unwrap());
            for t in [-8640000000000, 0, 1_900_000_000, 8640000000000] {
                assert!(zone.offset(t).seconds.abs() < DAY);
            }
        }
        assert_eq!(
            Zone::parse("Atlantic/Jan_Mayen").unwrap().name(),
            "Arctic/Longyearbyen"
        );
        assert_eq!(Zone::parse("Pacific/Truk").unwrap().name(), "Pacific/Chuuk");
        assert_eq!(
            Zone::parse("US/Eastern").unwrap().name(),
            "America/New_York"
        );
        assert_eq!(Zone::parse("etc/gmt").unwrap().name(), "UTC");
        assert!(names(Some("RU")).contains(&"Europe/Moscow"));
        assert_eq!(Zone::parse("-0330").unwrap().name(), "-03:30");
        assert!(Zone::parse("+24:00").is_none());
        assert!(Zone::parse("-00:00:00").is_none());
    }
    #[test]
    fn exact_boundaries_gaps_and_overlaps() {
        let zone = Zone::parse("america/new_york").unwrap();
        for (year, march, november) in [(2024, 10, 3), (2052, 10, 3)] {
            let spring = ts(year, 3, march, 7);
            assert_eq!(zone.offset(spring - 1).seconds, -18000);
            assert_eq!(zone.offset(spring).seconds, -14400);
            assert_eq!(zone.utc(ts(year, 3, march, 2) + 1800), spring + 1800);
            let autumn = ts(year, 11, november, 6);
            assert_eq!(zone.offset(autumn - 1).seconds, -14400);
            assert_eq!(zone.offset(autumn).seconds, -18000);
            assert_eq!(zone.utc(ts(year, 11, november, 1) + 1800), autumn - 1800);
            assert_eq!(zone.utc(ts(year, 11, november, 2) + 1800), autumn + 5400);
        }
        let zone = Zone::parse("Australia/Lord_Howe").unwrap();
        assert_eq!(zone.offset(ts(2111, 1, 1, 0)).seconds, 39600);
        assert_eq!(zone.offset(ts(2111, 7, 1, 0)).seconds, 37800);
        let zone = Zone::parse("Europe/Moscow").unwrap();
        assert_eq!(zone.offset(ts(2012, 1, 1, 0)).seconds, 14400);
        assert_eq!(zone.offset(ts(2026, 1, 1, 0)).seconds, 10800);
    }
    #[test]
    #[ignore = "set FERRUM_ZONEINFO_REFERENCE to a TSV of name, UTC seconds, offset seconds"]
    fn compare_zoneinfo() {
        let path = std::env::var_os("FERRUM_ZONEINFO_REFERENCE").unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let mut count = 0;
        let mut failures = 0;
        for row in text.lines() {
            let mut fields = row.split('\t');
            let zone = Zone::parse(fields.next().unwrap()).unwrap();
            let t = fields.next().unwrap().parse().unwrap();
            let offset = fields.next().unwrap().parse::<i64>().unwrap();
            let observed = zone.offset(t).seconds;
            if offset != observed {
                if failures < 12 {
                    eprintln!("{row}: got {observed}");
                }
                failures += 1;
            }
            count += 1;
        }
        eprintln!("Compared {count} timestamps, {failures} differences");
        assert_eq!(failures, 0);
        assert!(count > 0);
    }
}
