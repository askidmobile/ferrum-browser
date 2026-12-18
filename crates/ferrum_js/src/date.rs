//! ECMAScript Date. Store UTC milliseconds, projecting into the host zone
//! only for local fields and wall-clock constructors.
use crate::intl::zones;
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn epoch_ms_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Exact Howard Hinnant civil-to-days since Unix epoch (1970-01-01 = 0).
pub(crate) fn days_from_civil(year: i64, month1: i64, day1: i64) -> i64 {
    let y = year - i64::from(month1 <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month1 + if month1 > 2 { -3 } else { 9 }) + 2) / 5 + day1 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Exact Howard Hinnant days-since-Unix-epoch to `(year, month1..=12, day1..=31)`.
pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

const DAY: i64 = 86_400_000;

pub(crate) fn clip(ms: f64) -> f64 {
    if ms.abs() <= 8.64e15 {
        ms.trunc() + 0.0
    } else {
        f64::NAN
    }
}

fn compose(parts: [f64; 7]) -> f64 {
    if parts.iter().any(|n| !n.is_finite()) {
        return f64::NAN;
    }
    let [year, month, day, h, m, s, f] = parts.map(f64::trunc);
    let y = year + (month / 12.0).floor();
    if y.abs() > 1e12 {
        return f64::NAN;
    }
    let days = days_from_civil(y as i64, month.rem_euclid(12.) as i64 + 1, 1) as f64 + day - 1.;
    // MakeTime/MakeDate specify binary64 rounding in this order.
    let time = ((h * 3_600_000. + m * 60_000.) + s * 1000.) + f;
    days * DAY as f64 + time
}
fn local(ms: f64) -> f64 {
    if !ms.is_finite() {
        return f64::NAN;
    }
    let seconds = (ms as i64).div_euclid(1000);
    ms + zones::local().offset(seconds).seconds as f64 * 1000.
}
fn utc(ms: f64) -> f64 {
    if ms.abs() > 8.64e15 + 2. * DAY as f64 || !ms.is_finite() {
        return f64::NAN;
    }
    let seconds = (ms as i64).div_euclid(1000);
    ms + (zones::local().utc(seconds) - seconds) as f64 * 1000.
}
pub(crate) fn fields(ms: f64) -> [i64; 7] {
    let t = ms as i64;
    let (y, m, d) = civil_from_days(t.div_euclid(DAY));
    [
        y,
        m - 1,
        d,
        t.div_euclid(3_600_000).rem_euclid(24),
        t.div_euclid(60_000).rem_euclid(60),
        t.div_euclid(1_000).rem_euclid(60),
        t.rem_euclid(1_000),
    ]
}

pub(crate) fn weekday(ms: f64) -> i64 {
    ((ms as i64).div_euclid(DAY) + 4).rem_euclid(7)
}
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
fn display_year(y: i64) -> String {
    format!("{}{:04}", if y < 0 { "-" } else { "" }, y.abs())
}
pub(crate) fn utc_string(ms: f64) -> String {
    if !ms.is_finite() {
        return "Invalid Date".into();
    }
    let [y, m, d, h, i, s, _] = fields(ms);
    format!(
        "{}, {d:02} {} {} {h:02}:{i:02}:{s:02} GMT",
        WEEKDAYS[weekday(ms) as usize],
        MONTHS[m as usize],
        display_year(y)
    )
}
fn local_parts(ms: f64, date: bool, time: bool) -> String {
    if !ms.is_finite() {
        return "Invalid Date".into();
    }
    let wall = local(ms);
    let [y, m, d, h, i, s, _] = fields(wall);
    let mut output = String::new();
    if date {
        output = format!(
            "{} {} {d:02} {}",
            WEEKDAYS[weekday(wall) as usize],
            MONTHS[m as usize],
            display_year(y)
        );
    }
    if time {
        if date {
            output.push(' ')
        }
        let diff = (wall - ms) as i64 / 60_000;
        let sign = if diff < 0 { '-' } else { '+' };
        output.push_str(&format!(
            "{h:02}:{i:02}:{s:02} GMT{sign}{:02}{:02} ({})",
            diff.abs() / 60,
            diff.abs() % 60,
            zones::local().name()
        ))
    }
    output
}
pub(crate) fn local_string(ms: f64) -> String {
    local_parts(ms, true, true)
}
fn iso_string(ms: f64) -> String {
    let [y, m, d, h, i, s, f] = fields(ms);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else {
        format!("{y:+07}")
    };
    format!("{year}-{:02}-{d:02}T{h:02}:{i:02}:{s:02}.{f:03}Z", m + 1)
}

fn parse_display(s: &str) -> Option<f64> {
    let mut words = s.split_ascii_whitespace();
    let token = words.next()?;
    if !WEEKDAYS.contains(&token.trim_end_matches(',')) {
        return None;
    }
    let (day, month) = if token.ends_with(',') {
        (words.next()?, words.next()?)
    } else {
        let month = words.next()?;
        (words.next()?, month)
    };
    let year = words.next()?.parse::<i64>().ok()?;
    let month = MONTHS.iter().position(|m| *m == month)?;
    let day = day.parse::<u32>().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    let mut parts = [year as f64, month as f64, day as f64, 0., 0., 0., 0.];
    let Some(clock) = words.next() else {
        return Some(clip(utc(compose(parts))));
    };
    let mut hms = clock.split(':');
    for (place, max) in parts[3..6].iter_mut().zip([23, 59, 59]) {
        let v = hms.next()?.parse::<u32>().ok()?;
        if v > max {
            return None;
        }
        *place = v as f64;
    }
    if hms.next().is_some() {
        return None;
    }
    let zone = words.next()?.strip_prefix("GMT")?;
    let offset = if zone.is_empty() {
        0
    } else {
        if !zone.starts_with(['+', '-']) {
            return None;
        }
        zones::Zone::parse(zone)?.offset(0).seconds
    };
    Some(clip(compose(parts) - offset as f64 * 1000.))
}
fn parse_date(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if !s.is_ascii() {
        return None;
    }
    if let Some(value) = parse_display(s) {
        return Some(value);
    }
    if s.contains(',') {
        return ferrum_net::cookie::parse_http_date_epoch(s).map(|v| clip(v as f64 * 1000.));
    }
    let (date, time) = s
        .split_once(['T', 't', ' '])
        .map_or((s, None), |(d, t)| (d, Some(t)));
    let sign = date.starts_with(['+', '-']);
    let negative = date.starts_with('-');
    let date = if sign { &date[1..] } else { date };
    let mut parts = date.split('-');
    let year = parts.next()?;
    if year.len() != if sign { 6 } else { 4 } || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y = year.parse::<i32>().ok()?;
    if negative && y == 0 {
        return None;
    }
    let y = if negative { -y } else { y };
    let m = parts.next().unwrap_or("1").parse::<u32>().ok()?;
    let d = parts.next().unwrap_or("1").parse::<u32>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut f = [y as f64, m as f64 - 1., d as f64, 0., 0., 0., 0.];
    let mut offset = 0;
    let mut local_time = false;
    if let Some(t) = time {
        let mut clock = t.strip_suffix(['Z', 'z']).unwrap_or(t);
        local_time = clock.len() == t.len();
        if let Some(pos) = t.find(['+', '-']) {
            let z = t[pos + 1..].replace(':', "");
            if z.len() != 4 || !z.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let zh = z[..2].parse::<i32>().ok()?;
            let zm = z[2..].parse::<i32>().ok()?;
            if zh > 23 || zm > 59 {
                return None;
            }
            offset = (zh * 60 + zm) * if t.as_bytes()[pos] == b'-' { -1 } else { 1 };
            clock = &t[..pos];
            local_time = false;
        }
        let mut hms = clock.split(':');
        let h = hms.next()?.parse::<u32>().ok()?;
        let i = hms.next()?.parse::<u32>().ok()?;
        let sec = hms.next().unwrap_or("0");
        let (sec, frac) = sec.split_once('.').unwrap_or((sec, "0"));
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let sub = format!("{:0<3}", &frac[..frac.len().min(3)])
            .parse::<u32>()
            .ok()?;
        let sec = sec.parse::<u32>().ok()?;
        if hms.next().is_some()
            || h > 24
            || i > 59
            || sec > 59
            || (h == 24 && (i != 0 || sec != 0 || sub != 0))
        {
            return None;
        }
        f[3..].copy_from_slice(&[h as f64, i as f64, sec as f64, sub as f64]);
    }
    let raw = compose(f);
    Some(clip(if local_time {
        utc(raw)
    } else {
        raw - offset as f64 * 60_000.
    }))
}

fn from_args(rt: &mut JsRuntime, args: &[JsVal]) -> Result<f64, JsVal> {
    let mut f = [f64::NAN, 0., 1., 0., 0., 0., 0.];
    for (dest, v) in f.iter_mut().zip(args) {
        *dest = rt.number_checked(v)?;
    }
    if (0.0..=99.0).contains(&f[0].trunc()) {
        f[0] = 1900. + f[0].trunc();
    }
    Ok(compose(f))
}

fn instance(rt: &mut JsRuntime, this: JsVal) -> Result<(ObjId, f64), JsVal> {
    if let JsVal::Object(id) = this
        && let ObjectKind::Date(ms) = rt.heap[id.0].kind
    {
        return Ok((id, ms));
    }
    Err(rt.throw_str("TypeError: Invalid Date receiver"))
}

fn set_fields(
    rt: &mut JsRuntime,
    this: JsVal,
    args: &[JsVal],
    start: usize,
    wall: bool,
) -> Result<JsVal, JsVal> {
    let (id, ms) = instance(rt, this)?;
    let original = if !ms.is_finite() {
        0.
    } else if wall {
        local(ms)
    } else {
        ms
    };
    let mut f = fields(original).map(|n| n as f64);
    let end = if start < 3 { 3 } else { 7 };
    f[start] = f64::NAN;
    for (dest, v) in f[start..end].iter_mut().zip(args) {
        *dest = rt.number_checked(v)?;
    }
    if !ms.is_finite() && start != 0 {
        return Ok(JsVal::Number(f64::NAN));
    }
    let next = compose(f);
    let next = clip(if wall { utc(next) } else { next });
    rt.heap[id.0].kind = ObjectKind::Date(next);
    Ok(JsVal::Number(next))
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let ctor = rt.alloc_native_fn("Date", |rt, this, args| {
        let JsVal::Object(id) = this else {
            return Ok(JsVal::str(local_string(epoch_ms_now())));
        };
        if id == rt.global_obj || rt.realms.realm_for_global(id).is_some() {
            return Ok(JsVal::str(local_string(epoch_ms_now())));
        }
        let ms = match args {
            [] => epoch_ms_now(),
            [JsVal::Object(o)] if matches!(rt.heap[o.0].kind, ObjectKind::Date(_)) => {
                instance(rt, JsVal::Object(*o))?.1
            }
            [v] => match rt.primitive(v, "default")? {
                JsVal::Str(s) => parse_date(&s).unwrap_or(f64::NAN),
                p => rt.number_checked(&p)?,
            },
            _ => utc(from_args(rt, args)?),
        };
        rt.heap[id.0].kind = ObjectKind::Date(clip(ms));
        Ok(JsVal::Object(id))
    });
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert("Date", proto);
    rt.set_hidden(proto, "constructor", JsVal::Object(ctor));
    rt.set_hidden(ctor, "prototype", JsVal::Object(proto));
    rt.set_native_method(ctor, "now", |_, _, _| Ok(JsVal::Number(epoch_ms_now())));
    rt.set_native_method(ctor, "parse", |rt, _, a| {
        let input = rt.checked_text(a.first().unwrap_or(&JsVal::Undefined))?;
        Ok(JsVal::Number(parse_date(&input).unwrap_or(f64::NAN)))
    });
    rt.set_native_method(ctor, "UTC", |rt, _, a| {
        Ok(JsVal::Number(clip(from_args(rt, a)?)))
    });
    for name in ["getTime", "valueOf"] {
        rt.set_native_method(proto, name, |rt, t, _| {
            Ok(JsVal::Number(instance(rt, t)?.1))
        });
    }
    rt.set_native_method(proto, "setTime", |rt, t, a| {
        let (id, _) = instance(rt, t)?;
        let ms = clip(rt.number_checked(a.first().unwrap_or(&JsVal::Undefined))?);
        rt.heap[id.0].kind = ObjectKind::Date(ms);
        Ok(JsVal::Number(ms))
    });
    macro_rules! field {
        ($part:literal,$idx:literal) => {
            rt.set_native_method(proto, concat!("get", $part), |rt, t, _| {
                let ms = instance(rt, t)?.1;
                Ok(JsVal::Number(if ms.is_finite() {
                    fields(local(ms))[$idx] as f64
                } else {
                    f64::NAN
                }))
            });
            rt.set_native_method(proto, concat!("getUTC", $part), |rt, t, _| {
                let ms = instance(rt, t)?.1;
                Ok(JsVal::Number(if ms.is_finite() {
                    fields(ms)[$idx] as f64
                } else {
                    f64::NAN
                }))
            });
            rt.set_native_method(proto, concat!("set", $part), |rt, t, a| {
                set_fields(rt, t, a, $idx, true)
            });
            rt.set_native_method(proto, concat!("setUTC", $part), |rt, t, a| {
                set_fields(rt, t, a, $idx, false)
            });
        };
    }
    field!("FullYear", 0);
    field!("Month", 1);
    field!("Date", 2);
    field!("Hours", 3);
    field!("Minutes", 4);
    field!("Seconds", 5);
    field!("Milliseconds", 6);
    rt.set_native_method(proto, "getDay", |rt, t, _| {
        let ms = instance(rt, t)?.1;
        Ok(JsVal::Number(if ms.is_finite() {
            weekday(local(ms)) as f64
        } else {
            f64::NAN
        }))
    });
    rt.set_native_method(proto, "getUTCDay", |rt, t, _| {
        let ms = instance(rt, t)?.1;
        Ok(JsVal::Number(if ms.is_finite() {
            weekday(ms) as f64
        } else {
            f64::NAN
        }))
    });
    rt.set_native_method(proto, "getTimezoneOffset", |rt, t, _| {
        let ms = instance(rt, t)?.1;
        Ok(JsVal::Number((ms - local(ms)) / 60000.))
    });
    rt.set_native_method(proto, "getYear", |rt, t, _| {
        let ms = instance(rt, t)?.1;
        Ok(JsVal::Number(if ms.is_finite() {
            (fields(local(ms))[0] - 1900) as f64
        } else {
            f64::NAN
        }))
    });
    rt.set_native_method(proto, "setYear", |rt, t, a| {
        let (id, ms) = instance(rt, t)?;
        let mut y = rt.number_checked(a.first().unwrap_or(&JsVal::Undefined))?;
        if (0.0..=99.0).contains(&y.trunc()) {
            y = 1900. + y.trunc()
        }
        let mut parts = fields(if ms.is_finite() { local(ms) } else { 0. }).map(|v| v as f64);
        parts[0] = y;
        let next = clip(utc(compose(parts)));
        rt.heap[id.0].kind = ObjectKind::Date(next);
        Ok(JsVal::Number(next))
    });
    rt.set_native_method(proto, "toUTCString", |rt, t, _| {
        Ok(JsVal::str(utc_string(instance(rt, t)?.1)))
    });
    let gmt = rt.heap[proto.0].props["toUTCString"].value.clone();
    rt.set_hidden(proto, "toGMTString", gmt);
    rt.set_native_method(proto, "toDateString", |rt, t, _| {
        Ok(JsVal::str(local_parts(instance(rt, t)?.1, true, false)))
    });
    rt.set_native_method(proto, "toTimeString", |rt, t, _| {
        Ok(JsVal::str(local_parts(instance(rt, t)?.1, false, true)))
    });
    rt.set_native_method(proto, "toString", |rt, t, _| {
        Ok(JsVal::str(local_string(instance(rt, t)?.1)))
    });
    rt.set_native_method(proto, "toISOString", |rt, t, _| {
        let ms = instance(rt, t)?.1;
        if !ms.is_finite() {
            return Err(rt.throw_str("RangeError: Invalid time value"));
        }
        Ok(JsVal::str(iso_string(ms)))
    });
    rt.set_native_method(proto, "toJSON", |rt, t, _| {
        if t.is_nullish() {
            return Err(rt.throw_str("TypeError: invalid date receiver"));
        }
        let obj = if let JsVal::Object(_) = t {
            t
        } else {
            JsVal::Object(rt.box_primitive(t))
        };
        if let JsVal::Number(n) = rt.primitive(&obj, "number")?
            && !n.is_finite()
        {
            return Ok(JsVal::Null);
        }
        if let JsVal::Object(f) = rt.get_prop(&obj, "toISOString")?
            && rt.is_callable(f)
        {
            return rt.call_function(f, obj, &[]);
        }
        Err(rt.throw_str("TypeError: toISOString is not callable"))
    });
    let primitive = rt.alloc_native_fn("[Symbol.toPrimitive]", |rt, t, args| {
        if !matches!(t, JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: expected object"));
        }
        let order = match args.first() {
            Some(JsVal::Str(s)) if matches!(&**s, "string" | "default") => ["toString", "valueOf"],
            Some(JsVal::Str(s)) if &**s == "number" => ["valueOf", "toString"],
            _ => return Err(rt.throw_str("TypeError: invalid hint")),
        };
        for key in order {
            if let JsVal::Object(f) = rt.get_prop(&t, key)?
                && rt.is_callable(f)
            {
                let v = rt.call_function(f, t.clone(), &[])?;
                if !matches!(v, JsVal::Object(_)) {
                    return Ok(v);
                }
            }
        }
        Err(rt.throw_str("TypeError: cannot convert object to primitive"))
    });
    rt.heap[primitive.0].constructible = false;
    rt.heap[primitive.0].native_length = 1;
    rt.set_hidden(proto, "@@toPrimitive", JsVal::Object(primitive));
    rt.heap[proto.0]
        .props
        .get_mut("@@toPrimitive")
        .unwrap()
        .writable = false;
    rt.set_global("Date", JsVal::Object(ctor));
}
