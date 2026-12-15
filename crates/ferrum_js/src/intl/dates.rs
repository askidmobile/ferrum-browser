//! Date and time formatting. Pattern selection and the user-observable
//! option reads happen once, before any value is formatted.
use super::*;
use crate::{
    date,
    temporal::{FormatInput, Kind, format_input},
};
use locales::identity;
pub(crate) mod calendar;
mod pattern;
mod range;
mod render;

const FIELDS: [&str; 11] = [
    "weekday",
    "era",
    "year",
    "month",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "fractionalSecondDigits",
    "timeZoneName",
];
const TEXT: &str = "narrow short long";
const NUMBER: &str = "numeric 2-digit";
const STYLE: &str = "full long medium short";
#[derive(Clone)]
pub(super) struct Format {
    settings: Settings,
    calendar: &'static str,
    cycle: &'static str,
    zone: zones::Zone,
    zone_explicit: bool,
    zone_name: String,
    display_zone: String,
    fields: [Option<&'static str>; 11],
    requested: [Option<&'static str>; 11],
    date_style: Option<&'static str>,
    time_style: Option<&'static str>,
    pattern: pattern::Pattern,
}
fn calendar(name: &str) -> Option<&'static str> {
    let name = match name {
        "islamic" | "islamic-rgsa" => "islamic-civil",
        _ => ROOT.lookup(&format!("alias/ca/{name}")).unwrap_or(name),
    };
    calendar::SUPPORTED.iter().find(|x| **x == name).copied()
}
impl Format {
    fn create(rt: &mut JsRuntime, args: &[JsVal], required: &str) -> Result<Self, JsVal> {
        let (mut settings, options, tag) = Settings::select(rt, args)?;
        let requested = identity::keyword(&tag, "ca");
        let ca = options.unicode_type(rt, "calendar")?;
        let default = ROOT
            .lookup(&format!("calendars/{}", identity::territory(&tag)))
            .and_then(|v| v.split_whitespace().next())
            .unwrap_or("gregory");
        let calendar = ca
            .as_deref()
            .and_then(calendar)
            .or_else(|| requested.as_deref().and_then(calendar))
            .or_else(|| calendar(default))
            .unwrap_or("gregory");
        settings.numbering(rt, &options, &tag)?;
        let twelve = options.boolean(rt, "hour12")?;
        let hc = options.choice(rt, "hourCycle", "h11 h12 h23 h24")?;
        let hc_ext = identity::keyword(&tag, "hc");
        let preferred = ["h11", "h12", "h23", "h24"]
            .into_iter()
            .find(|v| Some(*v) == hc_ext.as_deref());
        let cycle = match twelve {
            Some(true) if settings.locale.language() == "ja" => "h11",
            Some(true) => "h12",
            Some(false) => "h23",
            None => hc
                .or(preferred)
                .unwrap_or_else(|| identity::hour_cycle(&tag)),
        };
        let mut extras = String::new();
        if requested.as_deref() == Some(calendar) {
            extras.push_str("-ca-");
            extras.push_str(calendar);
        }
        if Some(cycle) == preferred && twelve.is_none() {
            extras.push_str("-hc-");
            extras.push_str(cycle)
        }
        if !extras.is_empty() {
            let (base, ext) = settings.tag.split_once("-u").unwrap_or((&settings.tag, ""));
            settings.tag = format!("{base}-u{extras}{ext}");
        }
        let requested_zone = options.string(rt, "timeZone")?;
        let zone_explicit = requested_zone.is_some();
        let zone = if let Some(name) = requested_zone {
            zones::Zone::identifier(&name)
                .ok_or_else(|| rt.throw_str("RangeError: unknown time zone"))?
        } else {
            zones::local()
        };
        let mut fields = [None; 11];
        for (i, &field) in FIELDS.iter().enumerate() {
            fields[i] = match field {
                "fractionalSecondDigits" => options
                    .integer(rt, field, 1, 3)?
                    .map(|n| ["", "1", "2", "3"][n]),
                "timeZoneName" => options.choice(
                    rt,
                    field,
                    "short long shortOffset longOffset shortGeneric longGeneric",
                )?,
                "month" => options.choice(rt, field, "numeric 2-digit narrow short long")?,
                "weekday" | "era" | "dayPeriod" => options.choice(rt, field, TEXT)?,
                _ => options.choice(rt, field, NUMBER)?,
            }
        }
        options.enumerated(rt, "formatMatcher", "basic", "best fit")?;
        let requested = fields;
        let date_style = options.choice(rt, "dateStyle", STYLE)?;
        let time_style = options.choice(rt, "timeStyle", STYLE)?;
        if date_style.is_some() || time_style.is_some() {
            if fields.iter().any(Option::is_some)
                || (required == "date" && time_style.is_some())
                || (required == "time" && date_style.is_some())
            {
                return Err(rt.throw_str("TypeError: incompatible date/time options"));
            }
        } else {
            let date = fields[0].is_some() || fields[2..5].iter().any(Option::is_some);
            let time = fields[5..10].iter().any(Option::is_some);
            if !(required != "time" && date || required != "date" && time) {
                if matches!(required, "date" | "any" | "both") {
                    fields[2..5].fill(Some("numeric"))
                }
                if matches!(required, "time" | "both") {
                    fields[6..9].fill(Some("numeric"))
                }
            }
        }
        let mut result = Self {
            settings,
            calendar,
            cycle,
            zone,
            zone_explicit,
            zone_name: zone.name(),
            display_zone: zone.canonical().name(),
            fields,
            requested,
            date_style,
            time_style,
            pattern: pattern::Pattern::default(),
        };
        result.pattern = result.select_pattern();
        Ok(result)
    }
    fn twelve(&self) -> bool {
        matches!(self.cycle, "h11" | "h12")
    }
    fn resolved(&self, rt: &mut JsRuntime) -> Value {
        let id = self.settings.resolved(rt, false);
        rt.set_prop_raw(id, "calendar", JsVal::str(self.calendar));
        rt.set_prop_raw(id, "numberingSystem", JsVal::str(&self.settings.system));
        rt.set_prop_raw(id, "timeZone", JsVal::str(&self.zone_name));
        if self.fields[6].is_some() || self.time_style.is_some() {
            rt.set_prop_raw(id, "hourCycle", JsVal::str(self.cycle));
            rt.set_prop_raw(id, "hour12", JsVal::Bool(self.twelve()));
        }
        for (key, field) in FIELDS.into_iter().zip(self.fields) {
            if let Some(v) = field {
                let val = if key == "fractionalSecondDigits" {
                    JsVal::Number(v.parse().unwrap())
                } else {
                    JsVal::str(v)
                };
                rt.set_prop_raw(id, key, val);
            }
        }
        if let Some(style) = self.date_style {
            rt.set_prop_raw(id, "dateStyle", JsVal::str(style))
        }
        if let Some(style) = self.time_style {
            rt.set_prop_raw(id, "timeStyle", JsVal::str(style))
        }
        Ok(JsVal::Object(id))
    }
}
fn time(rt: &mut JsRuntime, input: &JsVal) -> Result<f64, JsVal> {
    let n = if matches!(input, JsVal::Undefined) {
        date::epoch_ms_now()
    } else {
        rt.number_checked(input)?
    };
    let t = date::clip(n);
    if t.is_finite() {
        Ok(t)
    } else {
        Err(rt.throw_str("RangeError: invalid date"))
    }
}
fn format(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let s = instance(rt, &t)?;
    let Service::Date(f) = &s.service else {
        return Err(incompatible(rt));
    };
    let input = args.first().unwrap_or(&JsVal::Undefined);
    if let Some(value) = format_input(rt, input) {
        return f
            .clone()
            .for_temporal(rt, value, false)?
            .render_value(rt, value, parts);
    }
    let t = time(rt, input)?;
    let v = f.moment(rt, t)?;
    f.render(&f.pattern.tokens, &v).output(rt, parts, None)
}
fn localized(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], kind: &str) -> Value {
    let JsVal::Object(id) = t else {
        return Err(incompatible(rt));
    };
    let ObjectKind::Date(ms) = rt.heap[id.0].kind else {
        return Err(incompatible(rt));
    };
    if !ms.is_finite() {
        return Ok(JsVal::str("Invalid Date"));
    }
    let f = Format::create(rt, args, kind)?;
    let v = f.moment(rt, ms)?;
    f.render(&f.pattern.tokens, &v).output(rt, false, None)
}
pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let p = constructor(rt, intl, "DateTimeFormat", |rt, t, args| {
        let f = Format::create(rt, args, "any")?;
        legacy(rt, "DateTimeFormat", Service::Date(f), t)
    });
    rt.native_getter(p, "format", "get format", |rt, t, _| {
        let t = unwrap(rt, t, "DateTimeFormat")?;
        let s = instance(rt, &t)?;
        let Service::Date(_) = s.service else {
            return Err(incompatible(rt));
        };
        let JsVal::Object(id) = t else { unreachable!() };
        let f = s.bound.get().unwrap_or_else(|| {
            let call = rt.bind_intl(id, 1, |rt, t, a| format(rt, t, a, false));
            s.bound.set(Some(call));
            call
        });
        Ok(JsVal::Object(f))
    });
    method(rt, p, "formatToParts", 1, |rt, t, args| {
        format(rt, t, args, true)
    });
    method(rt, p, "formatRange", 2, |rt, t, args| {
        range::format(rt, t, args, false)
    });
    method(rt, p, "formatRangeToParts", 2, |rt, t, args| {
        range::format(rt, t, args, true)
    });
    method(rt, p, "resolvedOptions", 0, |rt, t, _| {
        let t = unwrap(rt, t, "DateTimeFormat")?;
        let s = instance(rt, &t)?;
        if let Service::Date(f) = &s.service {
            f.resolved(rt)
        } else {
            Err(incompatible(rt))
        }
    });
    let date = rt.dom_interfaces["Date"];
    method(rt, date, "toLocaleString", 0, |rt, t, a| {
        localized(rt, t, a, "both")
    });
    method(rt, date, "toLocaleDateString", 0, |rt, t, a| {
        localized(rt, t, a, "date")
    });
    method(rt, date, "toLocaleTimeString", 0, |rt, t, a| {
        localized(rt, t, a, "time")
    });
}

impl Format {
    /// Build the type-specific pattern from the options snapshot. Formatting
    /// a Temporal object must neither repeat option getters nor modify the
    /// Date/Number pattern or the public resolvedOptions of the formatter.
    fn for_temporal(
        mut self,
        rt: &mut JsRuntime,
        input: FormatInput,
        local: bool,
    ) -> Result<Self, JsVal> {
        use Kind::*;
        let kind = input.kind;
        if kind == Zoned && !local {
            return Err(rt.throw_str("TypeError: use ZonedDateTime.toLocaleString"));
        }
        if !matches!(kind, Instant | Time)
            && (input.cal != "iso8601" || matches!(kind, MonthDay | YearMonth))
            && input.cal != self.calendar
        {
            return Err(rt.throw_str("RangeError: incompatible calendars"));
        }
        if let Some(z) = input.zone {
            if self.zone_explicit {
                return Err(rt.throw_str("TypeError: timeZone is already specified"));
            }
            self.zone = z;
            self.zone_name = z.name();
            self.display_zone = z.canonical().name();
        } else if kind != Instant {
            self.zone = zones::Zone::Fixed(0);
        }
        let include = |i: usize| match kind {
            Date => i <= 4,
            YearMonth => (1..=3).contains(&i),
            MonthDay => (3..=4).contains(&i),
            Time => (5..=9).contains(&i),
            DateTime => i < 10,
            _ => true,
        };
        if self.date_style.is_some() || self.time_style.is_some() {
            if (kind == Time && self.time_style.is_none())
                || (matches!(kind, Date | MonthDay | YearMonth) && self.date_style.is_none())
            {
                return Err(rt.throw_str("TypeError: no applicable date or time style"));
            }
            let mut fields = [None; 11];
            let mut conflict = false;
            for token in &self.pattern.tokens {
                if let pattern::Token::Field(ch, width) = *token {
                    let index = pattern::field(ch);
                    if include(index) {
                        // AM/PM is part of the hour cycle. Only 'B' is
                        // an explicit flexible day-period option.
                        if ch != 'a' {
                            fields[index] = Some(pattern::style(ch, width));
                        }
                    } else {
                        conflict = true
                    }
                }
            }
            if !conflict {
                return Ok(self);
            }
            self.fields = fields;
            self.date_style = None;
            self.time_style = None;
        } else {
            let mut any = false;
            let mut applicable = false;
            self.fields = self.requested;
            for (i, v) in self.fields.iter_mut().enumerate() {
                let present = i != 1 && i != 10 && v.is_some();
                any |= present;
                applicable |= present && include(i);
                if !include(i) {
                    *v = None
                }
            }
            if !applicable {
                if any {
                    return Err(rt.throw_str("TypeError: options do not apply to this type"));
                }
                for i in [2, 3, 4, 6, 7, 8] {
                    if include(i) {
                        self.fields[i] = Some("numeric")
                    }
                }
                if kind == Zoned {
                    self.fields[10].get_or_insert("short");
                }
            }
        }
        self.pattern = self.select_pattern();
        Ok(self)
    }
    fn render_value(&self, rt: &mut JsRuntime, value: FormatInput, parts: bool) -> Value {
        let m = self.moment(rt, value.ms)?;
        self.render(&self.pattern.tokens, &m)
            .output(rt, parts, None)
    }
}
pub(crate) fn temporal(rt: &mut JsRuntime, args: &[JsVal], input: FormatInput) -> Value {
    use Kind::*;
    let required = match input.kind {
        Time => "time",
        Date | YearMonth | MonthDay => "date",
        _ => "both",
    };
    Format::create(rt, args, required)?
        .for_temporal(rt, input, true)?
        .render_value(rt, input, false)
}
