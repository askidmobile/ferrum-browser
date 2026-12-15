use super::*;
use calendar_math::{Parts, add as shift_months};

fn day_at(rt: &mut JsRuntime, t: Stamp, day: i64) -> JsResult<i128> {
    if !(-100_000_003..=100_000_003).contains(&day) {
        return Err(range(rt));
    }
    let wall = epoch(day) + t.clock();
    match t.zone {
        None => Ok(wall),
        Some(zone) => zone::resolve(zone, wall, "compatible").ok_or_else(|| range(rt)),
    }
}
pub(super) fn add(
    rt: &mut JsRuntime,
    mut t: Stamp,
    span: Span,
    constrain: bool,
) -> JsResult<Stamp> {
    let parts = span.0;
    let elapsed = span.time();
    match t.kind {
        Instant => {
            if span.largest() <= Day {
                return Err(range(rt));
            }
            t.ns += elapsed;
        }
        Time => t.ns = (t.ns + elapsed).rem_euclid(DAY),
        Zoned if span.largest() > Day => t.ns += elapsed,
        _ => {
            let mut day = t.day();
            if t.kind == YearMonth {
                let p = Parts::from(t.cal, day).ok_or_else(|| range(rt))?;
                // PlainYearMonth arithmetic starts on day 1 and
                // accepts only complete years and months.
                if parts[2..].iter().any(|&n| n != 0) {
                    return Err(range(rt));
                }
                day = p.first();
                if !(-100_000_001..=100_000_000).contains(&day) {
                    return Err(range(rt));
                }
            }
            let shifted = shift_months(t.cal, day, parts[0] as i64, parts[1] as i64, constrain)
                .ok_or_else(|| range(rt))?;
            let day = shifted + (parts[2] * 7 + parts[3]) as i64;
            t.ns = match t.kind {
                YearMonth => {
                    let end = day + (elapsed / DAY) as i64;
                    if !(-100_000_032..=100_000_032).contains(&end) {
                        return Err(range(rt));
                    }
                    epoch(Parts::from(t.cal, end).ok_or_else(|| range(rt))?.first())
                }
                Date => epoch(day) + elapsed / DAY * DAY,
                Zoned => day_at(rt, t, day)? + elapsed,
                _ => epoch(day) + t.clock() + elapsed,
            };
        }
    }
    t.check(rt)
}
pub(super) fn round(rt: &mut JsRuntime, mut t: Stamp, v: &JsVal) -> JsResult {
    let (unit, inc, mode) = round_settings(rt, v, t.kind)?;
    let size = unit.ns() * inc;
    if let Some(z) = t.zone {
        let day = t.day();
        if unit == Day {
            let start = zone::start(z, day);
            let length = zone::start(z, day + 1) - start;
            if length <= 0 || start.abs() > LIMIT || (start + length).abs() > LIMIT {
                return Err(range(rt));
            }
            // A backwards shift can briefly return to the previous
            // date *after* the next midnight. Only two boundaries
            // are candidates, regardless of elapsed time.
            t.ns = start
                + if mode.up(false, 0, t.ns - start, length) {
                    length
                } else {
                    0
                };
        } else {
            let wall = epoch(day) + mode.round(t.clock(), size);
            let hint = Some(t.offset());
            t.ns = zone::interpret(
                rt,
                z,
                wall,
                hint,
                zone::Resolution {
                    disambiguation: "compatible",
                    offset: "prefer",
                },
                false,
            )?;
        }
    } else if t.kind == Instant {
        t.ns = mode.positive(t.ns, size)
    } else {
        t.ns = epoch(t.day()) + mode.round(t.clock(), size);
        if t.kind == Time {
            t.ns = t.ns.rem_euclid(DAY)
        }
    }
    t.allocate(rt)
}
fn day_delta(
    rt: &mut JsRuntime,
    t: Stamp,
    target: i64,
    largest: Unit,
    weeks: bool,
) -> JsResult<Span> {
    let mut out = Span::default();
    let origin = t.day();
    if origin == target {
        return Ok(out);
    }
    let sign = (target - origin).signum();
    let mut cursor = origin;
    if largest <= Month {
        let a = Parts::from(t.cal, origin).ok_or_else(|| range(rt))?;
        let b = Parts::from(t.cal, target).ok_or_else(|| range(rt))?;
        let shift = |y, m| shift_months(t.cal, origin, y, m, true);
        let passes = |d: i64| {
            if d != target {
                return (d - target).signum() == sign;
            }
            (a.d - b.d).signum() == sign
        };
        let mut years = 0;
        if largest == Year {
            years = b.y - a.y;
            // Compare the original *unconstrained* month and day. A
            // missing leap month may collapse onto the target month when
            // adding a year, before the anniversary has actually passed.
            if years != 0
                && ((a.code(), a.d).cmp(&(b.code(), b.d)) == sign.cmp(&0)
                    || passes(shift(years, 0).ok_or_else(|| range(rt))?))
            {
                years -= sign
            }
        }
        let base = shift(years, 0)
            .and_then(|d| Parts::from(t.cal, d))
            .ok_or_else(|| range(rt))?;
        let mut months = calendar_math::months(t.cal, base, b).ok_or_else(|| range(rt))?;
        if months != 0 && passes(shift(years, months).ok_or_else(|| range(rt))?) {
            months -= sign
        }
        cursor = shift(years, months).ok_or_else(|| range(rt))?;
        out.0[0] = i128::from(years);
        out.0[1] = i128::from(months);
    }
    let mut days = i128::from(target - cursor);
    if largest == Week || weeks {
        out.0[2] = days / 7;
        days %= 7;
    }
    out.0[3] = days;
    Ok(out)
}
/// Split at a matching wall time, allowing a DST boundary between dates.
/// Calendar fields and the remaining clock duration must have the same sign.
fn split(
    rt: &mut JsRuntime,
    a: Stamp,
    b: Stamp,
    largest: Unit,
    weeks: bool,
) -> JsResult<(Span, i128)> {
    let sign = (b.ns - a.ns).signum();
    if sign == 0 {
        return Ok((Span::default(), 0));
    }
    let mut d = b.day();
    // Compare wall times before resolving the intermediate date.
    // Resolving a gap first can make an incomplete month look whole.
    if a.zone.is_some() && a.day() != d && (b.clock() - a.clock()).signum() == -sign {
        d -= sign as i64;
    }
    for _ in 0..4 {
        let ns = if d == a.day() {
            a.ns
        } else {
            day_at(rt, a, d)?
        };
        if sign * (b.ns - ns) >= 0 && sign * i128::from(d - a.day()) >= 0 {
            let parts = day_delta(rt, a, d, largest, weeks)?;
            return Ok((parts, b.ns - ns));
        }
        if d == a.day() {
            break;
        }
        d -= sign as i64;
    }
    Err(range(rt))
}
fn bracket(
    rt: &mut JsRuntime,
    a: Stamp,
    b: Stamp,
    mut span: Span,
    u: Unit,
    inc: i128,
) -> JsResult<(Span, Span, i128, i128)> {
    let sign = (b.ns - a.ns).signum();
    let i = u as usize;
    span.0[i + 1..].fill(0);
    span.0[i] = span.0[i] / inc * inc;
    let lo = add(rt, a, span, true)?;
    let mut upper = span;
    upper.0[i] += sign * inc;
    let hi = add(rt, a, upper, true)?;
    // Constraining a month-end or leap day can make the nominal
    // upper boundary fall before the target. Move the entire window.
    if (b.ns - hi.ns) * sign > 0 {
        let mut next = upper;
        next.0[i] += sign * inc;
        let limit = add(rt, a, next, true)?;
        let len = (limit.ns - hi.ns) * sign;
        if len <= 0 {
            return Err(range(rt));
        }
        return Ok((upper, next, (b.ns - hi.ns) * sign, len));
    }
    let len = (hi.ns - lo.ns) * sign;
    if len <= 0 {
        return Err(range(rt));
    }
    Ok((span, upper, (b.ns - lo.ns) * sign, len))
}
pub(super) fn difference(
    rt: &mut JsRuntime,
    mut a: Stamp,
    mut b: Stamp,
    s: Difference,
) -> JsResult<Span> {
    let Difference {
        largest,
        smallest,
        mode,
        increment,
    } = s;
    if largest > Day {
        let value = mode.round(b.ns - a.ns, smallest.ns() * increment);
        return Ok(Span::balance(value, largest));
    }
    if a.zone.map(Zone::canonical) != b.zone.map(Zone::canonical) {
        return Err(range(rt));
    }
    if a.kind == YearMonth {
        if a.ns == b.ns {
            return Ok(Span::default());
        }
        for t in [&mut a, &mut b] {
            t.ns = epoch(
                Parts::from(t.cal, t.day())
                    .ok_or_else(|| range(rt))?
                    .first(),
            );
            t.kind = Date;
            t.check(rt)?;
        }
    }
    if a.zone.is_none() && largest == Day {
        let size = smallest.ns() * increment;
        return Ok(Span::balance(mode.round(b.ns - a.ns, size), Day));
    }
    if a.ns == b.ns {
        if a.kind == Zoned
            && (smallest != Nano || increment != 1)
            && day_at(rt, a, a.day() + 1)?.abs() > LIMIT
        {
            return Err(range(rt));
        }
        return Ok(Span::default());
    }
    let (mut span, rem) = split(rt, a, b, largest, smallest == Week)?;
    if smallest == Month && increment == 1 && rem == 0 && span.0[2..].iter().all(|&n| n == 0) {
        return Ok(span);
    }
    if smallest <= Day {
        if smallest == Day && increment == 1 && a.zone.is_none() && rem == 0 {
            return Ok(span);
        }
        let (lower, upper, pos, len) = bracket(rt, a, b, span, smallest, increment)?;
        if !mode.up(
            b.ns < a.ns,
            lower.0[smallest as usize].abs() / increment,
            pos,
            len,
        ) {
            return Ok(lower);
        }
        if largest == smallest || smallest == Week {
            return Ok(upper);
        }
        if largest == Year && smallest == Month {
            let years = upper.0[0] + (b.ns - a.ns).signum();
            if let Some(candidate) = shift_months(a.cal, a.day(), years as i64, 0, true)
                && candidate == add(rt, a, upper, true)?.day()
            {
                let mut annual = Span::default();
                annual.0[0] = years;
                return Ok(annual);
            }
        }
        let end = add(rt, a, upper, true)?;
        let (mut balanced, _) = split(rt, a, end, largest, false)?;
        if balanced.0[smallest as usize + 1..].iter().any(|n| *n != 0) {
            balanced = upper
        }
        return Ok(balanced);
    }
    let step = smallest.ns() * increment;
    let mut rounded = mode.round(rem, step);
    if a.kind == Zoned && (smallest != Nano || increment != 1) {
        let direction = if b.ns >= a.ns { 1 } else { -1 };
        let cursor = Stamp {
            ns: b.ns - rem,
            ..a
        };
        let edge = day_at(rt, cursor, cursor.day() + direction)?;
        if edge.abs() > LIMIT {
            return Err(range(rt));
        }
        // If rounding crosses a short/long day, round the excess
        // independently in the same units (NudgeToZonedTime).
        let length = edge - cursor.ns;
        if length.signum() == i128::from(direction) && rounded.abs() >= length.abs() {
            rounded = length + mode.round(rounded - length, step);
        }
    }
    if rounded != rem {
        let end = Stamp {
            ns: b.ns + rounded - rem,
            ..b
        }
        .check(rt)?;
        let (parts, left) = split(rt, a, end, largest, false)?;
        span = parts;
        span.0[4..].copy_from_slice(&Span::balance(left, Hour).0[4..]);
    } else {
        span.0[4..].copy_from_slice(&Span::balance(rem, Hour).0[4..]);
    }
    Ok(span)
}
pub(super) fn total(rt: &mut JsRuntime, start: Stamp, span: Span, unit: Unit) -> JsResult<f64> {
    let end = add(rt, start, span, true)?;
    if unit > Day || (unit == Day && start.zone.is_none()) {
        return Ok(duration::fraction(end.ns - start.ns, unit.ns()));
    }
    if start.ns == end.ns {
        return Ok(0.);
    }
    let (diff, _) = split(rt, start, end, unit, false)?;
    let (lower, _, pos, len) = bracket(rt, start, end, diff, unit, 1)?;
    let sign = (end.ns - start.ns).signum();
    Ok(duration::fraction(
        lower.0[unit as usize] * len + sign * pos,
        len,
    ))
}
