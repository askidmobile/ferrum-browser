use super::*;

pub(super) fn identifier(s: &str) -> Option<Zone> {
    Zone::identifier(s)
}
pub(super) fn from(rt: &mut JsRuntime, v: &JsVal) -> JsResult<Zone> {
    if let Some(t) = Value::stamp(rt, v)
        && let Some(z) = t.zone
    {
        return Ok(z);
    }
    let JsVal::Str(s) = v else {
        return Err(invalid(rt));
    };
    if let Some(z) = identifier(s) {
        return Ok(z);
    }
    let date = parse::annotated(s).ok_or_else(|| range(rt))?;
    if let Some(name) = date.zone {
        return identifier(name).ok_or_else(|| range(rt));
    }
    if date.utc {
        return Ok(Zone::parse("UTC").unwrap());
    }
    if let Some(off) = date.offset
        && !date.offset_seconds
    {
        return Ok(Zone::Fixed((off / SECOND) as i32));
    }
    Err(range(rt))
}
pub(super) fn offset(z: Zone, t: i128) -> i128 {
    i128::from(z.offset(t.div_euclid(SECOND) as i64).seconds) * SECOND
}
pub(super) fn transition(z: Zone, ns: i128, next: bool) -> Option<i128> {
    let second = ns.div_euclid(SECOND) + i128::from(!next && ns.rem_euclid(SECOND) != 0);
    let t = i128::from(z.transition(second as i64, next)?) * SECOND;
    (t.abs() <= LIMIT).then_some(t)
}
pub(super) fn disambiguation(rt: &mut JsRuntime, opts: &JsVal) -> JsResult<&'static str> {
    choice(
        rt,
        opts,
        "disambiguation",
        &["compatible", "earlier", "later", "reject"],
    )
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Resolution {
    pub disambiguation: &'static str,
    pub offset: &'static str,
}
impl Resolution {
    pub(super) fn read(rt: &mut JsRuntime, opts: &JsVal, prefer: bool) -> JsResult<Self> {
        let disambiguation = disambiguation(rt, opts)?;
        let modes = if prefer {
            ["prefer", "use", "ignore", "reject"]
        } else {
            ["reject", "use", "ignore", "prefer"]
        };
        Ok(Self {
            disambiguation,
            offset: choice(rt, opts, "offset", &modes)?,
        })
    }
}

/// Two UTC candidates straddle a repeated or skipped wall-clock interval.
/// Verify both by mapping them back to the original civil time.
fn candidates(z: Zone, wall: i128) -> ([i128; 2], usize) {
    let before = offset(z, wall - 2 * DAY);
    let after = offset(z, wall + 2 * DAY);
    let mut out = [0; 2];
    let mut len = 0;
    for guess in [before, after] {
        let t = wall - guess;
        if (len == 0 || t != out[0]) && offset(z, t) == guess {
            out[len] = t;
            len += 1;
        }
    }
    if len == 2 && out[0] > out[1] {
        out.swap(0, 1);
    }
    (out, len)
}
pub(super) fn resolve(z: Zone, wall: i128, mode: &str) -> Option<i128> {
    let (choices, len) = candidates(z, wall);
    match len {
        1 => Some(choices[0]),
        _ if mode == "reject" => None,
        2 => Some(choices[usize::from(mode == "later")]),
        _ => {
            let side = if mode == "earlier" { 2 * DAY } else { -2 * DAY };
            Some(wall - offset(z, wall + side))
        }
    }
}
pub(super) fn interpret(
    rt: &mut JsRuntime,
    z: Zone,
    wall: i128,
    hint: Option<i128>,
    settings: Resolution,
    match_minutes: bool,
) -> JsResult<i128> {
    if wall <= -LIMIT - DAY || wall >= LIMIT + DAY {
        return Err(range(rt));
    }
    if let Some(off) = hint
        && settings.offset != "ignore"
    {
        if settings.offset == "use" {
            return Ok(wall - off);
        }
        if wall.div_euclid(DAY).abs() > 100_000_000 {
            return Err(range(rt));
        }
        let (choices, len) = candidates(z, wall);
        for &t in &choices[..len] {
            let actual = wall - t;
            if actual == off || (match_minutes && Mode::HalfExpand.round(actual, MINUTE) == off) {
                return Ok(t);
            }
        }
        if settings.offset == "reject" {
            return Err(range(rt));
        }
    }
    resolve(z, wall, settings.disambiguation).ok_or_else(|| range(rt))
}
pub(super) fn start(z: Zone, day: i64) -> i128 {
    let wall = epoch(day);
    let (choices, len) = candidates(z, wall);
    if len > 0 {
        return choices[0];
    }
    // Midnight can be in the middle of a gap. The answer is the
    // transition itself, not the clock reading one gap after midnight.
    let anchor = (wall - 2 * DAY).div_euclid(SECOND) as i64;
    z.transition(anchor, true)
        .map(|t| i128::from(t) * SECOND)
        .unwrap_or_else(|| wall - offset(z, wall - 2 * DAY))
}
pub(super) fn length(z: Zone, day: i64) -> i128 {
    start(z, day + 1) - start(z, day)
}
pub(super) fn now(rt: &mut JsRuntime, args: &[JsVal], name: &str) -> JsResult {
    if name == "timeZoneId" {
        return Ok(JsVal::str(zones::local().name()));
    }
    let zone = if name == "instant" {
        None
    } else if undefined(arg(args, 0)) {
        Some(zones::local())
    } else {
        Some(from(rt, &args[0])?)
    };
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or_else(|e| -(e.duration().as_nanos() as i128));
    let stamp = Stamp {
        kind: if zone.is_some() { Zoned } else { Instant },
        ns,
        zone,
        cal: ISO,
    };
    match name {
        "plainTimeISO" => stamp.plain(Time),
        "plainDateTimeISO" => stamp.plain(DateTime),
        "plainDateISO" => stamp.plain(Date),
        _ => stamp,
    }
    .allocate(rt)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeat_gap_and_transition_exactness() {
        let ny = identifier("America/New_York").unwrap();
        let t = epoch(days_from_civil(2024, 11, 3)) + HOUR + 30 * MINUTE;
        let earlier = resolve(ny, t, "earlier").unwrap();
        let later = resolve(ny, t, "later").unwrap();
        assert_eq!(later - earlier, HOUR);
        assert_eq!(resolve(ny, t, "reject"), None);
        let boundary = earlier + 30 * MINUTE;
        assert_eq!(transition(ny, boundary - 1, true), Some(boundary));
        assert_eq!(transition(ny, boundary + 1, false), Some(boundary));
        assert!(transition(ny, boundary, false).unwrap() < boundary);
        let lord = identifier("Australia/Lord_Howe").unwrap();
        assert_eq!(
            length(lord, days_from_civil(2024, 10, 6)),
            DAY - 30 * MINUTE
        );
        let apia = identifier("Pacific/Apia").unwrap();
        assert_eq!(length(apia, days_from_civil(2011, 12, 30)), 0);
    }
}
