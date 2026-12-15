//! Calendar arithmetic. Epoch days refer to midnight of the local civil
//! date, independent of whether that date has 23, 24 or 25 elapsed hours.
use crate::date::{civil_from_days, days_from_civil};

pub(crate) const SUPPORTED: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub era: usize,
    pub leap: bool,
}
impl Date {
    fn new(year: i64, month: i64, day: i64) -> Self {
        Self {
            year,
            month,
            day,
            era: 0,
            leap: false,
        }
    }
    fn era(mut self) -> Self {
        if self.year <= 0 {
            self.year = 1 - self.year
        } else {
            self.era = 1
        }
        self
    }
}
const UNIX: i64 = 2440588;

fn hebrew_start(year: i64) -> i64 {
    // The 19-year cycle has 235 months. Postpone a new year if its
    // weekday is excluded, then exclude impossible year lengths.
    let initial = |y: i64| {
        let months = (235 * y - 234).div_euclid(19);
        let d = months * 29 + (12084 + 13753 * months).div_euclid(25920);
        d + i64::from((3 * (d + 1)).rem_euclid(7) < 3)
    };
    let first = initial(year);
    let delay = if initial(year + 1) - first == 356 {
        2
    } else if first - initial(year - 1) == 382 {
        1
    } else {
        0
    };
    347998 + first + delay
}
fn hebrew(jdn: i64) -> Date {
    let mut year = 1 + ((jdn - 347998) * 98496).div_euclid(35975351);
    while hebrew_start(year) > jdn {
        year -= 1
    }
    while hebrew_start(year + 1) <= jdn {
        year += 1
    }
    let start = hebrew_start(year);
    let len = hebrew_start(year + 1) - start;
    let leap = len > 360;
    let mut offset = jdn - start;
    let lengths = [
        30,
        if len % 10 == 5 { 30 } else { 29 },
        if len % 10 == 3 { 29 } else { 30 },
        29,
        30,
        if leap { 30 } else { 0 },
        29,
        30,
        29,
        30,
        29,
        30,
        29,
    ];
    let mut month = 1;
    for days in lengths {
        if offset < days {
            break;
        }
        offset -= days;
        month += 1;
    }
    let mut d = Date::new(year, month, offset + 1);
    d.leap = leap && month == 7;
    d
}
fn coptic(jdn: i64, epoch: i64) -> Date {
    let n = jdn - epoch;
    let year = (4 * n + 1463).div_euclid(1461);
    let index = n - (year - 1) * 365 - year.div_euclid(4);
    Date::new(year, index / 30 + 1, index % 30 + 1)
}
fn islamic(jdn: i64, epoch: i64) -> Date {
    let n = jdn - epoch;
    let y = (30 * n + 10646).div_euclid(10631);
    let mut day = n - 354 * (y - 1) - (3 + 11 * y).div_euclid(30);
    let mut m = 1;
    while m < 12 && day >= 29 + m % 2 {
        day -= 29 + m % 2;
        m += 1
    }
    let mut date = Date::new(y, m, day + 1);
    if y <= 0 {
        date.era = 1;
        date.year = 1 - y;
    }
    date
}
// The 33-year solar cycle provides a continuous arithmetic extension
// outside the observed interval, including years before the epoch.
fn persian_start(y: i64) -> i64 {
    1948320 + (y - 1) * 365 + (8 * y + 21).div_euclid(33)
}
fn arithmetic_persian(jdn: i64) -> Date {
    let start = persian_start;
    let mut y = 1 + ((jdn - 1948320) * 33).div_euclid(12053);
    while jdn < start(y) {
        y -= 1
    }
    while jdn >= start(y + 1) {
        y += 1
    }
    let d = jdn - start(y);
    if d < 186 {
        Date::new(y, d / 31 + 1, d % 31 + 1)
    } else {
        Date::new(y, (d - 186) / 30 + 7, (d - 186) % 30 + 1)
    }
}
fn saka(days: i64, mut year: i64) -> Date {
    fn first(y: i64) -> (i64, i64) {
        let leap = days_from_civil(y + 1, 1, 1) - days_from_civil(y, 1, 1) - 365;
        (days_from_civil(y, 3, 22 - leap), 30 + leap)
    }
    if days < first(year).0 {
        year -= 1
    }
    let (start, first_len) = first(year);
    let mut day = days - start;
    let mut month = 1;
    for width in [first_len, 31, 31, 31, 31, 31, 30, 30, 30, 30, 30, 30] {
        if day < width {
            break;
        }
        day -= width;
        month += 1;
    }
    Date::new(year - 78, month, day + 1)
}

// Each almanac record contains a year boundary and the lengths of real
// calendar months. Regenerate from calendar dates using tools/calendar_tables.ps1.
const DATA: &[u8] = include_bytes!("lunar.bin");
fn int(p: usize) -> i64 {
    i32::from_le_bytes(DATA[p..p + 4].try_into().unwrap()) as i64
}
fn observation(table: usize, day: i64) -> Option<Date> {
    let mut pos = 0;
    for _ in 0..table {
        pos += 8 + int(pos + 4) as usize * 18
    }
    let start = int(pos);
    let count = int(pos + 4) as usize;
    let records = &DATA[pos + 8..pos + 8 + count * 18];
    let mut low = 0;
    let mut high = count;
    while low < high {
        let mid = (low + high) / 2;
        if day < int(pos + 8 + 18 * mid) {
            high = mid
        } else {
            low = mid + 1
        }
    }
    let index = low.checked_sub(1)?;
    let mut n = day - int(pos + 8 + 18 * index);
    let record = &records[index * 18..][..18];
    let leap = usize::from(record[4]);
    for (i, &days) in record[5..].iter().enumerate() {
        if n < i64::from(days) {
            let m = i + 1;
            let month = m - usize::from(leap > 0 && m >= leap);
            return Some(Date {
                year: start + index as i64,
                month: month as i64,
                day: n + 1,
                era: 0,
                leap: m == leap,
            });
        }
        n -= i64::from(days)
    }
    None
}
/// A calendar year in chronological month order. Month codes of a
/// lunisolar calendar refer to the regular month preceding a leap month.
#[derive(Clone, Copy)]
pub(crate) struct Year {
    pub first: i64,
    pub lengths: [u8; 13],
    pub leap: usize,
}
fn almanac(table: usize, year: i64) -> Option<Year> {
    let mut pos = 0;
    for _ in 0..table {
        pos += 8 + int(pos + 4) as usize * 18
    }
    let index = usize::try_from(year - int(pos)).ok()?;
    if index >= int(pos + 4) as usize {
        return None;
    }
    let offset = pos + 8 + 18 * index;
    Some(Year {
        first: int(offset),
        leap: DATA[offset + 4] as usize,
        lengths: DATA[offset + 5..offset + 18].try_into().ok()?,
    })
}
// Outside the published range the East Asian calendars admit an
// approximation. Extend the nearest 19 years (235 months), retaining
// the position of each intercalary month. Distribute the days of 19
// mean Gregorian years between these months using integer arithmetic.
// Both ends meet the observed calendar exactly, without an artificial
// 28- or 31-day month. These extrapolated dates are not observations.
const CYCLE: i64 = 3652425 * 19;
const PERIOD: i64 = 235 * 10000;
fn east_asian(table: usize, year: i64) -> Option<Year> {
    if let Some(record) = almanac(table, year) {
        return Some(record);
    }
    let pos = if table == 0 {
        0
    } else {
        8 + 18 * int(4) as usize
    };
    let first = int(pos);
    let end = first + int(pos + 4);
    let base = if year < first { first } else { end - 19 };
    let n = year - base;
    let index = n.rem_euclid(19);
    let mut months = n.div_euclid(19) * 235 + index * 12;
    for i in base..base + index {
        months += i64::from(almanac(table, i)?.leap != 0);
    }
    let anchor = if year < first {
        almanac(table, first)?.first
    } else {
        months -= 235;
        let last = almanac(table, end - 1)?;
        last.first + last.lengths.iter().map(|&v| i64::from(v)).sum::<i64>()
    };
    let at = |m: i64| anchor + (m * CYCLE + PERIOD / 2).div_euclid(PERIOD);
    let leap = almanac(table, base + index)?.leap;
    let mut lengths = [0u8; 13];
    for m in 0..12 + i64::from(leap != 0) {
        lengths[m as usize] = (at(months + m + 1) - at(months + m)) as u8;
    }
    Some(Year {
        first: at(months),
        leap,
        lengths,
    })
}
/// The observed months stay within a few days of the mean relation.
/// Every ordinal and its inverse is checked across the entire almanac.
pub(crate) fn month_number(cal: &str, year: i64) -> Option<i64> {
    let table = usize::from(cal == "dangi");
    let origin = almanac(table, 1970)?.first;
    let day = year_data(year, cal)?.first;
    Some(((day - origin) * PERIOD + CYCLE / 2).div_euclid(CYCLE))
}
fn east_asian_date(table: usize, iso_year: i64, day: i64) -> Option<Date> {
    if let Some(d) = observation(table, day) {
        return Some(d);
    }
    // A lunisolar year begins near the end of January or in February.
    for year in [iso_year, iso_year - 1, iso_year + 1] {
        let record = east_asian(table, year)?;
        let mut n = day - record.first;
        if n < 0 {
            continue;
        }
        for (i, &len) in record.lengths.iter().enumerate() {
            if n < i64::from(len) {
                let ordinal = i + 1;
                let month = ordinal - usize::from(record.leap != 0 && ordinal >= record.leap);
                return Some(Date {
                    year,
                    month: month as i64,
                    day: n + 1,
                    era: 0,
                    leap: ordinal == record.leap,
                });
            }
            n -= i64::from(len);
        }
    }
    None
}
pub(crate) fn year_data(year: i64, cal: &str) -> Option<Year> {
    if !(-300_000..=300_000).contains(&year) {
        return None;
    }
    let solar = |y: i64| {
        let mut lengths = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 0];
        if days_from_civil(y, 3, 1) - days_from_civil(y, 2, 1) == 29 {
            lengths[1] = 29;
        }
        Year {
            first: days_from_civil(y, 1, 1),
            lengths,
            leap: 0,
        }
    };
    let mut lengths = [0; 13];
    let mut leap = 0;
    let first = match cal {
        "iso8601" | "gregory" | "japanese" => return Some(solar(year)),
        "buddhist" => return Some(solar(year - 543)),
        "roc" => return Some(solar(year + 1911)),
        "chinese" => return east_asian(0, year),
        "dangi" => return east_asian(1, year),
        "hebrew" => {
            let start = hebrew_start(year);
            let len = hebrew_start(year + 1) - start;
            lengths[..12].copy_from_slice(&[
                30,
                if len % 10 == 5 { 30 } else { 29 },
                if len % 10 == 3 { 29 } else { 30 },
                29,
                30,
                29,
                30,
                29,
                30,
                29,
                30,
                29,
            ]);
            if len > 360 {
                leap = 6;
                lengths.copy_within(5..12, 6);
                lengths[5] = 30;
            }
            start - UNIX
        }
        "ethiopic" | "ethioaa" | "coptic" => {
            let y = if cal == "ethioaa" { year - 5500 } else { year };
            let epoch = if cal == "coptic" { 1825030 } else { 1724221 };
            lengths[..12].fill(30);
            lengths[12] = 5 + u8::from(y.rem_euclid(4) == 3);
            epoch + (y - 1) * 365 + y.div_euclid(4) - UNIX
        }
        "indian" => {
            let y = year + 78;
            let leap = solar(y).lengths[1] - 28;
            lengths[..12].copy_from_slice(&[30 + leap, 31, 31, 31, 31, 31, 30, 30, 30, 30, 30, 30]);
            days_from_civil(y, 3, 22 - i64::from(leap))
        }
        "islamic-civil" | "islamic-tbla" | "islamic-umalqura" => {
            if cal == "islamic-umalqura"
                && let Some(a) = almanac(2, year)
            {
                return Some(a);
            }
            let epoch = if cal == "islamic-tbla" {
                1948439
            } else {
                1948440
            };
            lengths[..12].copy_from_slice(&[30, 29, 30, 29, 30, 29, 30, 29, 30, 29, 30, 29]);
            if (11 * year + 14).rem_euclid(30) < 11 {
                lengths[11] = 30;
            }
            epoch + 354 * (year - 1) + (3 + 11 * year).div_euclid(30) - UNIX
        }
        "persian" => {
            if let Some(a) = almanac(3, year) {
                return Some(a);
            }
            let start = persian_start(year);
            lengths[..12].copy_from_slice(&[31, 31, 31, 31, 31, 31, 30, 30, 30, 30, 30, 29]);
            if persian_start(year + 1) - start == 366 {
                lengths[11] = 30
            }
            start - UNIX
        }
        _ => return None,
    };
    Some(Year {
        first,
        lengths,
        leap,
    })
}

pub(crate) fn convert(days: i64, calendar: &str) -> Option<Date> {
    let (year, month, day) = civil_from_days(days);
    let jdn = UNIX + days;
    Some(match calendar {
        "gregory" | "iso8601" => Date::new(year, month, day).era(),
        "buddhist" => Date::new(year + 543, month, day),
        "roc" => Date::new(year - 1911, month, day).era(),
        "japanese" if (year, month, day) < (1873, 1, 1) => Date::new(year, month, day).era(),
        "japanese" => {
            let &(y, _, _, era) = [
                (2019, 5, 1, 236),
                (1989, 1, 8, 235),
                (1926, 12, 25, 234),
                (1912, 7, 30, 233),
                (1868, 10, 23, 232),
            ]
            .iter()
            .find(|&&(y, m, d, _)| (year, month, day) >= (y, m, d))?;
            Date {
                year: year - y + 1,
                month,
                day,
                era,
                leap: false,
            }
        }
        "coptic" => Date {
            era: 1,
            ..coptic(jdn, 1825030)
        },
        "ethiopic" => {
            let mut date = coptic(jdn, 1724221);
            if date.year <= 0 {
                date.year += 5500
            } else {
                date.era = 1
            }
            date
        }
        "ethioaa" => {
            let mut date = coptic(jdn, 1724221);
            date.year += 5500;
            date
        }
        "hebrew" => hebrew(jdn),
        "indian" => saka(days, year),
        "islamic-civil" => islamic(jdn, 1948440),
        "islamic-tbla" => islamic(jdn, 1948439),
        "islamic-umalqura" => observation(2, days).unwrap_or_else(|| islamic(jdn, 1948440)),
        "persian" => observation(3, days).unwrap_or_else(|| arithmetic_persian(jdn)),
        "chinese" => east_asian_date(0, year, days)?,
        "dangi" => east_asian_date(1, year, days)?,
        _ => return None,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn epochs_leap_months_and_eras() {
        for (calendar, y, m, d) in [
            ("gregory", 1970, 1, 1),
            ("hebrew", 5730, 4, 23),
            ("chinese", 1969, 11, 24),
            ("coptic", 1686, 4, 23),
            ("ethiopic", 1962, 4, 23),
            ("persian", 1348, 10, 11),
            ("islamic-civil", 1389, 10, 22),
            ("islamic-tbla", 1389, 10, 23),
            ("indian", 1891, 10, 11),
        ] {
            let result = convert(0, calendar).unwrap();
            assert_eq!(
                (result.year, result.month, result.day),
                (y, m, d),
                "{calendar}"
            );
        }
        let start = days_from_civil(2019, 5, 1);
        assert_eq!(convert(start - 1, "japanese").unwrap().era, 235);
        assert_eq!(convert(start, "japanese").unwrap().year, 1);
        let extra = convert(days_from_civil(2020, 5, 23), "chinese").unwrap();
        assert_eq!((extra.month, extra.leap, extra.day), (4, true, 1));
        for (table, start, end) in [
            (0, 1899, 2100),
            (1, 1392, 2050),
            (2, 1300, 1600),
            (3, 1000, 2000),
        ] {
            let mut pos = 0;
            for _ in 0..table {
                pos += 8 + int(pos + 4) as usize * 18
            }
            for y in start..=end {
                let day = int(pos + 8 + 18 * (y - start) as usize);
                let date = observation(table, day).unwrap();
                assert_eq!((date.year, date.month, date.day), (y, 1, 1));
            }
        }
    }

    #[test]
    fn no_gaps_at_almanac_edges_or_between_intercalary_months() {
        for cal in ["chinese", "dangi", "persian", "islamic-umalqura"] {
            for y in (-35..=2200).chain(-271821..-271799).chain(275740..=275760) {
                let a = year_data(y, cal).unwrap();
                let b = year_data(y + 1, cal).unwrap();
                let total = a.lengths.iter().map(|&n| i64::from(n)).sum::<i64>();
                assert_eq!(b.first - a.first, total, "{cal} {y}");
                if matches!(cal, "chinese" | "dangi") {
                    assert_eq!(
                        month_number(cal, y + 1).unwrap() - month_number(cal, y).unwrap(),
                        12 + i64::from(a.leap != 0),
                        "{cal} {y}"
                    );
                }
                for day in [a.first, b.first - 1] {
                    let d = convert(day, cal).unwrap();
                    let year = if cal == "islamic-umalqura" && d.era == 1 {
                        1 - d.year
                    } else {
                        d.year
                    };
                    assert_eq!(year, y, "{cal} {y}");
                    if day == a.first {
                        assert_eq!((d.month, d.day), (1, 1))
                    }
                }
            }
        }
    }
}
