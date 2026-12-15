//! Realm-local intrinsic constructors and branded accessors.
use super::*;

pub(crate) fn constructor_name(name: &str) -> bool {
    matches!(
        name,
        "Instant"
            | "PlainDate"
            | "PlainTime"
            | "PlainDateTime"
            | "ZonedDateTime"
            | "PlainMonthDay"
            | "PlainYearMonth"
            | "Duration"
    )
}
fn tag(rt: &mut JsRuntime, o: ObjId, name: &str) {
    rt.set_hidden(o, "@@toStringTag", JsVal::str(name));
    rt.heap[o.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
}
fn method(rt: &mut JsRuntime, owner: ObjId, name: &'static str, n: u8, f: NativeFn) {
    let id = rt.alloc_native_fn(name, f);
    rt.heap[id.0].native_length = n;
    rt.heap[id.0].constructible = false;
    rt.set_hidden(owner, name, JsVal::Object(id));
}
fn constructor(
    rt: &mut JsRuntime,
    temporal: ObjId,
    kind: Kind,
    n: u8,
    f: NativeFn,
) -> (ObjId, ObjId) {
    let c = rt.alloc_native_fn(kind.name(), f);
    rt.heap[c.0].native_length = n;
    let p = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(kind.tag(), p);
    tag(rt, p, kind.tag());
    rt.set_hidden(c, "prototype", JsVal::Object(p));
    let slot = rt.heap[c.0].props.get_mut("prototype").unwrap();
    slot.writable = false;
    slot.configurable = false;
    rt.set_hidden(p, "constructor", JsVal::Object(c));
    rt.set_hidden(temporal, kind.name(), JsVal::Object(c));
    (c, p)
}
pub(crate) fn install(rt: &mut JsRuntime) {
    let root = rt.alloc_plain_obj();
    tag(rt, root, "Temporal");
    rt.set_global("Temporal", JsVal::Object(root));
    rt.heap[rt.global_obj.0]
        .props
        .get_mut("Temporal")
        .unwrap()
        .enumerable = false;
    let now = rt.alloc_plain_obj();
    tag(rt, now, "Temporal.Now");
    rt.set_hidden(root, "Now", JsVal::Object(now));
    macro_rules! now { ($($name:literal),+)=>{$(
        method(rt,now,$name,0,|rt,_,a|zone::now(rt,a,$name));
    )+}}
    now!(
        "instant",
        "timeZoneId",
        "plainDateISO",
        "plainDateTimeISO",
        "plainTimeISO",
        "zonedDateTimeISO"
    );
    method(
        rt,
        rt.dom_interfaces["Date"],
        "toTemporalInstant",
        0,
        |rt, t, _| {
            if let JsVal::Object(id) = t
                && let ObjectKind::Date(ms) = rt.heap[id.0].kind
            {
                if !ms.is_finite() {
                    return Err(range(rt));
                }
                return Stamp::new(Instant, (ms as i128) * 1_000_000).allocate(rt);
            }
            Err(invalid(rt))
        },
    );

    macro_rules! ctor {
        ($kind:ident,$len:literal) => {{
            let (c, p) = constructor(rt, root, $kind, $len, |rt, t, a| construct(rt, t, a, $kind));
            method(rt, c, "from", 1, |rt, _, a| from(rt, a, $kind));
            if $kind != MonthDay {
                method(rt, c, "compare", 2, |rt, _, a| compare(rt, a, $kind));
            }
            methods!(
                p,
                $kind,
                0,
                "toString",
                "toJSON",
                "toLocaleString",
                "valueOf"
            );
            if $kind != Duration {
                methods!(p, $kind, 1, "equals");
            }
            if $kind != MonthDay {
                methods!(p, $kind, 1, "add", "subtract");
                if $kind != Duration {
                    methods!(p, $kind, 1, "until", "since");
                }
            }
            if $kind != Instant {
                methods!(p, $kind, 1, "with");
            }
            (c, p)
        }};
    }
    macro_rules! methods {($p:expr,$kind:ident,$n:literal,$($key:literal),+)=>{$(
        method(rt,$p,$key,$n,|rt,t,a|call(rt,t,a,$kind,$key));
    )+}}
    macro_rules! getters {($p:expr,$kind:ident,$($name:literal),+)=>{$(
        rt.native_getter($p,$name,concat!("get ",$name),|rt,t,_|get(rt,t,$kind,$name));
    )+}}
    macro_rules! time {
        ($p:expr,$kind:ident) => {
            getters!(
                $p,
                $kind,
                "hour",
                "minute",
                "second",
                "millisecond",
                "microsecond",
                "nanosecond"
            );
            methods!($p, $kind, 1, "round");
        };
    }
    macro_rules! month {
        ($p:expr,$kind:ident) => {
            getters!(
                $p,
                $kind,
                "calendarId",
                "era",
                "eraYear",
                "year",
                "month",
                "monthCode",
                "daysInMonth",
                "daysInYear",
                "monthsInYear",
                "inLeapYear"
            );
        };
    }
    macro_rules! date {
        ($p:expr,$kind:ident) => {
            month!($p, $kind);
            getters!(
                $p,
                $kind,
                "day",
                "dayOfWeek",
                "dayOfYear",
                "weekOfYear",
                "yearOfWeek",
                "daysInWeek"
            );
            methods!($p, $kind, 0, "toPlainMonthDay", "toPlainYearMonth");
            methods!($p, $kind, 1, "withCalendar");
        };
    }
    let (c, p) = ctor!(Instant, 1);
    method(rt, c, "fromEpochMilliseconds", 1, |rt, _, a| {
        let n = rt.number_checked(arg(a, 0))?;
        if n.trunc() != n || !n.is_finite() || n.abs() > 8.64e15 {
            return Err(range(rt));
        }
        Stamp::new(Instant, n as i128 * 1_000_000).allocate(rt)
    });
    method(rt, c, "fromEpochNanoseconds", 1, |rt, _, a| {
        let ns = bigint(rt, arg(a, 0))?;
        Stamp::new(Instant, ns).allocate(rt)
    });
    getters!(p, Instant, "epochMilliseconds", "epochNanoseconds");
    methods!(p, Instant, 1, "round", "toZonedDateTimeISO");

    let (_, p) = ctor!(Duration, 0);
    getters!(
        p,
        Duration,
        "years",
        "months",
        "weeks",
        "days",
        "hours",
        "minutes",
        "seconds",
        "milliseconds",
        "microseconds",
        "nanoseconds",
        "sign",
        "blank"
    );
    methods!(p, Duration, 0, "abs", "negated");
    methods!(p, Duration, 1, "round", "total");

    let (_, p) = ctor!(Time, 0);
    time!(p, Time);
    let (_, p) = ctor!(Date, 3);
    date!(p, Date);
    methods!(p, Date, 0, "toPlainDateTime");
    methods!(p, Date, 1, "toZonedDateTime");
    let (_, p) = ctor!(DateTime, 3);
    date!(p, DateTime);
    time!(p, DateTime);
    methods!(
        p,
        DateTime,
        0,
        "toPlainDate",
        "toPlainTime",
        "withPlainTime"
    );
    methods!(p, DateTime, 1, "toZonedDateTime");
    let (_, p) = ctor!(YearMonth, 2);
    month!(p, YearMonth);
    methods!(p, YearMonth, 1, "toPlainDate");
    let (_, p) = ctor!(MonthDay, 2);
    getters!(p, MonthDay, "calendarId", "monthCode", "day");
    methods!(p, MonthDay, 1, "toPlainDate");

    let (_, p) = ctor!(Zoned, 2);
    date!(p, Zoned);
    time!(p, Zoned);
    getters!(
        p,
        Zoned,
        "epochMilliseconds",
        "epochNanoseconds",
        "timeZoneId",
        "offset",
        "offsetNanoseconds",
        "hoursInDay"
    );
    methods!(
        p,
        Zoned,
        0,
        "toPlainDate",
        "toPlainTime",
        "toPlainDateTime",
        "toInstant",
        "withPlainTime",
        "startOfDay"
    );
    methods!(p, Zoned, 1, "withTimeZone", "getTimeZoneTransition");
}
fn get(rt: &mut JsRuntime, this: JsVal, kind: Kind, key: &str) -> JsResult {
    let t = match Value::require(rt, &this, kind)? {
        Item::When(stamp) => stamp,
        Item::Span(span) => return Ok(span.get(key)),
    };
    Ok(match key {
        "epochNanoseconds" => JsVal::BigInt(BigInt::from_i128(t.ns)),
        "epochMilliseconds" => number(t.ns.div_euclid(1_000_000)),
        "offset" => JsVal::str(format::offset(t.offset(), false)),
        "offsetNanoseconds" => number(t.offset()),
        "timeZoneId" => JsVal::str(t.zone.unwrap().name()),
        "hoursInDay" => {
            let zone = t.zone.unwrap();
            let day = t.day();
            let start = zone::start(zone, day);
            let length = zone::length(zone, day);
            if start.abs() > LIMIT || (start + length).abs() > LIMIT {
                return Err(range(rt));
            }
            JsVal::Number(length as f64 / HOUR as f64)
        }
        _ => {
            if let Some(n) = scalar(t.clock(), key) {
                number(n)
            } else {
                return calendar_math::get(rt, t, key);
            }
        }
    })
}
fn from(rt: &mut JsRuntime, args: &[JsVal], kind: Kind) -> JsResult {
    if kind == Duration {
        return Span::from(rt, arg(args, 0))?.allocate(rt);
    }
    convert::from(rt, kind, arg(args, 0), arg(args, 1))?.allocate(rt)
}
fn compare(rt: &mut JsRuntime, args: &[JsVal], kind: Kind) -> JsResult {
    if kind == Duration {
        return duration::compare(rt, args);
    }
    let a = convert::from(rt, kind, arg(args, 0), &JsVal::Undefined)?;
    let b = convert::from(rt, kind, arg(args, 1), &JsVal::Undefined)?;
    Ok(number((a.ns - b.ns).signum()))
}
fn call(rt: &mut JsRuntime, this: JsVal, args: &[JsVal], kind: Kind, key: &str) -> JsResult {
    let mut t = match Value::require(rt, &this, kind)? {
        Item::When(stamp) => stamp,
        Item::Span(span) => return span.method(rt, key, args),
    };
    let (value, opts) = (arg(args, 0), arg(args, 1));
    match key {
        "toString" | "toJSON" => format::stamp(
            rt,
            t,
            if key == "toJSON" {
                &JsVal::Undefined
            } else {
                value
            },
        ),
        "toLocaleString" => format::locale(rt, t, args),
        "equals" => {
            let b = convert::from(rt, kind, value, &JsVal::Undefined)?;
            Ok(JsVal::Bool(
                t.ns == b.ns
                    && t.cal == b.cal
                    && t.zone.map(Zone::canonical) == b.zone.map(Zone::canonical),
            ))
        }
        "with" => convert::with(rt, t, value, opts),
        "withCalendar" => {
            t.cal = convert::calendar(rt, value)?;
            t.allocate(rt)
        }
        "withTimeZone" => {
            t.zone = Some(zone::from(rt, value)?);
            t.allocate(rt)
        }
        "toPlainDateTime" if kind == Zoned => t.plain(DateTime).allocate(rt),
        "withPlainTime" | "toPlainDateTime" => convert::with_time(rt, t, value),
        "toPlainDate" => convert::date(rt, t, value),
        "toPlainMonthDay" => convert::partial(rt, t, MonthDay)?.allocate(rt),
        "toPlainYearMonth" => convert::partial(rt, t, YearMonth)?.allocate(rt),
        "toInstant" => t.plain(Instant).allocate(rt),
        "toPlainTime" => t.plain(Time).allocate(rt),
        "toZonedDateTimeISO" | "toZonedDateTime" => convert::zoned(rt, t, value, opts),
        "startOfDay" => {
            t.ns = zone::start(t.zone.unwrap(), t.day());
            t.allocate(rt)
        }
        "getTimeZoneTransition" => {
            let opts = shorthand(rt, value, "direction")?;
            let direction = option(rt, &opts, "direction")?;
            if undefined(&direction) {
                return Err(range(rt));
            }
            let next = match &*rt.checked_text(&direction)? {
                "next" => true,
                "previous" => false,
                _ => return Err(range(rt)),
            };
            if let Some(ns) = zone::transition(t.zone.unwrap(), t.ns, next) {
                t.ns = ns;
                t.allocate(rt)
            } else {
                Ok(JsVal::Null)
            }
        }
        "add" | "subtract" => {
            let mut span = Span::from(rt, value)?;
            if key == "subtract" {
                span = span.negated()
            }
            let constrain = if kind.calendar() {
                let opts = options(rt, opts)?;
                overflow(rt, opts)?
            } else {
                true
            };
            arithmetic::add(rt, t, span, constrain)?.allocate(rt)
        }
        "round" => arithmetic::round(rt, t, value),
        "since" | "until" => {
            let other = convert::from(rt, kind, value, &JsVal::Undefined)?;
            if t.cal != other.cal {
                return Err(range(rt));
            }
            let since = key == "since";
            let settings = Difference::read(rt, opts, kind, since)?;
            let span = arithmetic::difference(rt, t, other, settings)?;
            if since { span.negated() } else { span }.allocate(rt)
        }
        _ => Err(invalid(rt)),
    }
}
