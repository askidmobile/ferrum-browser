//! Localized names of languages, regions, scripts, calendars, currencies
//! and date/time fields. Only an absent translation can use the fallback.
//! Invalid codes must throw even when the caller asks for fallback "none".
use super::*;

pub(super) struct Names {
    settings: Settings,
    style: &'static str,
    kind: &'static str,
    fallback: &'static str,
    language: &'static str,
}

fn canonical(kind: &str, code: &str) -> Option<String> {
    match kind {
        "language" if locales::base(code) == code => locales::canonicalize(code),
        "region" if locales::region(code) => Some(code.to_ascii_uppercase()),
        "script" if locales::script(code) => {
            let mut result = code.to_ascii_lowercase();
            result[..1].make_ascii_uppercase();
            Some(result)
        }
        "currency" if code.len() == 3 && code.bytes().all(|c| c.is_ascii_alphabetic()) => {
            Some(code.to_ascii_uppercase())
        }
        "calendar" if locales::identity::valid_type(code) => Some(code.to_ascii_lowercase()),
        "dateTimeField"
            if matches!(
                code,
                "era"
                    | "year"
                    | "quarter"
                    | "month"
                    | "weekOfYear"
                    | "weekday"
                    | "day"
                    | "dayPeriod"
                    | "hour"
                    | "minute"
                    | "second"
                    | "timeZoneName"
            ) =>
        {
            Some(code.into())
        }
        _ => None,
    }
}
fn pair(pattern: &str, a: &str, b: &str) -> String {
    pattern.replace("{0}", a).replace("{1}", b)
}
impl Names {
    fn find(&self, kind: &str, code: &str) -> Option<&'static str> {
        let loc = self.settings.locale;
        if kind == "currency" {
            return loc.lookup(&format!("currency/{code}/name/"));
        }
        let get = |style: &str| loc.lookup(&format!("display/{kind}/{code}/{style}"));
        if kind == "dateTimeField"
            && self.style == "narrow"
            && let Some(name) = get("narrow")
        {
            return Some(name);
        }
        if self.style != "long"
            && kind != "calendar"
            && let Some(name) = get("short")
        {
            return Some(name);
        }
        get("")
    }
    fn name<'a>(&self, kind: &str, code: &'a str) -> Option<&'a str> {
        self.find(kind, code)
            .or_else(|| (self.fallback == "code").then_some(code))
    }
    fn of(&self, code: &str) -> Option<String> {
        if self.kind != "language" {
            return self.name(self.kind, code).map(str::to_owned);
        }
        if self.language == "dialect"
            && let Some(name) = self.find("language", code)
        {
            return Some(name.into());
        }
        let mut fields = code.split('-');
        let base = self.name("language", fields.next()?)?;
        let loc = self.settings.locale;
        let separator = loc.lookup("display/localeSeparator").unwrap_or("{0}, {1}");
        let pattern = loc.lookup("display/localePattern").unwrap_or("{0} ({1})");
        let mut suffix = String::new();
        for part in fields {
            let kind = if locales::region(part) {
                "region"
            } else if locales::script(part) {
                "script"
            } else {
                "variant"
            };
            let name = self.name(kind, part)?;
            if suffix.is_empty() {
                suffix.push_str(name)
            } else {
                suffix = pair(separator, &suffix, name)
            }
        }
        if suffix.is_empty() {
            return Some(base.into());
        }
        // CLDR: avoid nesting parentheses for qualifications in a name.
        let brackets = |s: &str| {
            if pattern.contains('（') {
                s.replace('（', "［").replace('）', "］")
            } else {
                s.replace('(', "[").replace(')', "]")
            }
        };
        Some(pair(pattern, &brackets(base), &brackets(&suffix)))
    }
}

pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let proto = constructor(rt, intl, "DisplayNames", |rt, _, args| {
        let (settings, opts) = Settings::read(rt, args, false)?;
        opts.require_object(rt)?;
        let style = opts.enumerated(rt, "style", "long short narrow", "long")?;
        let kind = opts
            .choice(
                rt,
                "type",
                "language region script currency calendar dateTimeField",
            )?
            .ok_or_else(|| rt.throw_str("TypeError: display name type required"))?;
        let fallback = opts.enumerated(rt, "fallback", "code none", "code")?;
        let language = opts.enumerated(rt, "languageDisplay", "dialect standard", "dialect")?;
        object(
            rt,
            "DisplayNames",
            Service::Display(Names {
                settings,
                style,
                kind,
                fallback,
                language,
            }),
        )
    });
    if let JsVal::Object(c) = rt.heap[proto.0].props["constructor"].value {
        rt.heap[c.0].native_length = 2;
    }
    method(rt, proto, "resolvedOptions", 0, |rt, t, _| {
        let i = instance(rt, &t)?;
        let Service::Display(d) = &i.service else {
            return Err(incompatible(rt));
        };
        let out = d.settings.resolved(rt, false);
        rt.set_prop_raw(out, "style", JsVal::str(d.style));
        rt.set_prop_raw(out, "type", JsVal::str(d.kind));
        rt.set_prop_raw(out, "fallback", JsVal::str(d.fallback));
        if d.kind == "language" {
            rt.set_prop_raw(out, "languageDisplay", JsVal::str(d.language))
        }
        Ok(JsVal::Object(out))
    });
    method(rt, proto, "of", 1, |rt, t, args| {
        let i = instance(rt, &t)?;
        let Service::Display(d) = &i.service else {
            return Err(incompatible(rt));
        };
        let raw = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
        let code = canonical(d.kind, &raw)
            .ok_or_else(|| rt.throw_str("RangeError: invalid display code"))?;
        Ok(d.of(&code).map_or(JsVal::Undefined, JsVal::str))
    });
}
