use super::*;
pub(super) struct List {
    settings: Settings,
    kind: &'static str,
    style: &'static str,
}
pub(super) struct Relative {
    settings: Settings,
    style: &'static str,
    numeric: &'static str,
    number: numbers::Format,
}
impl List {
    pub(super) fn units(settings: Settings, style: &'static str) -> Self {
        Self {
            settings,
            kind: "unit",
            style: if style == "digital" { "short" } else { style },
        }
    }
    pub(super) fn separator(&self, i: usize, n: usize) -> &'static str {
        let position = if n == 2 {
            "2"
        } else if i == n - 1 {
            "end"
        } else if i == 1 {
            "start"
        } else {
            "middle"
        };
        self.pattern(position)
            .trim_start_matches("{0}")
            .trim_end_matches("{1}")
    }
    fn pattern(&self, position: &str) -> &'static str {
        let kind = match self.kind {
            "disjunction" => "or",
            "unit" => "unit",
            _ => "standard",
        };
        let loc = self.settings.locale;
        let get = |suffix: &str| loc.lookup(&format!("list/{kind}{suffix}/{position}"));
        let short = || get("-short");
        match self.style {
            "narrow" => get("-narrow").or_else(short),
            "short" => short(),
            _ => None,
        }
        .or_else(|| get(""))
        .or_else(|| loc.lookup(&format!("list/standard/{position}")))
        .unwrap_or("{0}, {1}")
    }
}
fn list(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let inst = instance(rt, &t)?;
    let Service::List(f) = &inst.service else {
        return Err(incompatible(rt));
    };
    let items = match args.first() {
        None | Some(JsVal::Undefined) => vec![],
        Some(value) => rt.collect_string_list(value)?,
    };
    let mut out = Parts::default();
    let n = items.len();
    for (i, value) in items.into_iter().enumerate() {
        let JsVal::Str(s) = value else { unreachable!() };
        if i > 0 {
            out.put("literal", f.separator(i, n));
        }
        out.0.push(("element", s.to_string()));
    }
    out.output(rt, parts, None)
}
impl Relative {
    fn pattern(&self, unit: &str, suffix: &str) -> Option<&'static str> {
        let get = |width: &str| {
            self.settings
                .locale
                .lookup(&format!("rel/{unit}{width}/{suffix}"))
        };
        match self.style {
            "narrow" => get("-narrow").or_else(|| get("-short")),
            "short" => get("-short"),
            _ => None,
        }
        .or_else(|| get(""))
    }
}
fn relative(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let inst = instance(rt, &t)?;
    let Service::Relative(f) = &inst.service else {
        return Err(incompatible(rt));
    };
    let n = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
    let input = rt.checked_text(args.get(1).unwrap_or(&JsVal::Undefined))?;
    if !n.is_finite() {
        return Err(rt.throw_str("RangeError: invalid relative time value"));
    }
    let unit = input.strip_suffix('s').unwrap_or(&input);
    if !matches!(
        unit,
        "year" | "quarter" | "month" | "week" | "day" | "hour" | "minute" | "second"
    ) {
        return Err(rt.throw_str("RangeError: invalid relative time unit"));
    }
    let mut out = Parts::default();
    if f.numeric == "auto"
        && n.fract() == 0.0
        && n.abs() <= 10.0
        && let Some(phrase) = f.pattern(unit, &(n as i32).to_string())
    {
        out.put("literal", phrase);
    } else {
        let time = if n.is_sign_negative() {
            "past"
        } else {
            "future"
        };
        let category = f.number.category(n.abs());
        let pat = f
            .pattern(unit, &format!("{time}/{category}"))
            .or_else(|| f.pattern(unit, &format!("{time}/other")))
            .unwrap_or("{0}");
        if let Some((before, after)) = pat.split_once("{0}") {
            out.put("literal", before);
            out.0.extend(f.number.render(numbers::Input::of(n.abs())).0);
            out.put("literal", after);
        } else {
            out.put("literal", pat)
        }
    }
    out.output(rt, parts, Some(unit))
}
pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let p = constructor(rt, intl, "ListFormat", |rt, _, args| {
        let (settings, opts) = Settings::read(rt, args, false)?;
        opts.require_object(rt)?;
        let kind = opts.enumerated(rt, "type", "conjunction disjunction unit", "conjunction")?;
        let style = opts.enumerated(rt, "style", "short narrow long", "long")?;
        object(
            rt,
            "ListFormat",
            Service::List(List {
                settings,
                kind,
                style,
            }),
        )
    });
    method(rt, p, "format", 1, |rt, t, args| list(rt, t, args, false));
    method(rt, p, "formatToParts", 1, |rt, t, args| {
        list(rt, t, args, true)
    });
    method(rt, p, "resolvedOptions", 0, |rt, t, _| {
        let inst = instance(rt, &t)?;
        let Service::List(f) = &inst.service else {
            return Err(incompatible(rt));
        };
        let id = f.settings.resolved(rt, false);
        rt.set_prop_raw(id, "type", JsVal::str(f.kind));
        rt.set_prop_raw(id, "style", JsVal::str(f.style));
        Ok(JsVal::Object(id))
    });
    let p = constructor(rt, intl, "RelativeTimeFormat", |rt, _, args| {
        let (settings, opts) = Settings::read(rt, args, true)?;
        let style = opts.enumerated(rt, "style", "short narrow long", "long")?;
        let numeric = opts.enumerated(rt, "numeric", "auto always", "always")?;
        let number = numbers::Format::decimal(settings.clone());
        object(
            rt,
            "RelativeTimeFormat",
            Service::Relative(Relative {
                settings,
                style,
                numeric,
                number,
            }),
        )
    });
    method(rt, p, "format", 2, |rt, t, args| {
        relative(rt, t, args, false)
    });
    method(rt, p, "formatToParts", 2, |rt, t, args| {
        relative(rt, t, args, true)
    });
    method(rt, p, "resolvedOptions", 0, |rt, t, _| {
        let inst = instance(rt, &t)?;
        let Service::Relative(f) = &inst.service else {
            return Err(incompatible(rt));
        };
        let id = f.settings.resolved(rt, false);
        rt.set_prop_raw(id, "style", JsVal::str(f.style));
        rt.set_prop_raw(id, "numeric", JsVal::str(f.numeric));
        rt.set_prop_raw(id, "numberingSystem", JsVal::str(&f.settings.system));
        Ok(JsVal::Object(id))
    });
}
