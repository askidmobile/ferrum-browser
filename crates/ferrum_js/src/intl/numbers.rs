use super::*;
use crate::vm::numbers::Decimal;
mod render;

pub(super) struct Format {
    settings: Settings,
    kind: &'static str,
    style: &'static str,
    currency: String,
    currency_display: &'static str,
    accounting: bool,
    unit: String,
    unit_display: &'static str,
    notation: &'static str,
    compact: &'static str,
    grouping: &'static str,
    sign: &'static str,
    integer: usize,
    fraction: Option<(usize, usize)>,
    precision: Option<(usize, usize)>,
    priority: &'static str,
    rounding: &'static str,
    increment: usize,
    strip: bool,
}
impl Format {
    fn create(rt: &mut JsRuntime, args: &[JsVal], plural: bool) -> Result<Self, JsVal> {
        let (settings, opts) = Settings::read(rt, args, !plural)?;
        let mut f = Self::decimal(settings);
        let mut places = (0, 3);
        if plural {
            f.kind = opts.enumerated(rt, "type", "cardinal ordinal", "cardinal")?;
            f.notation = opts.enumerated(
                rt,
                "notation",
                "scientific engineering compact standard",
                "standard",
            )?;
            f.compact = opts.enumerated(rt, "compactDisplay", "long short", "short")?;
        } else {
            f.style = opts.enumerated(rt, "style", "decimal currency percent unit", "decimal")?;
            if let Some(currency) = opts.string(rt, "currency")? {
                if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_alphabetic()) {
                    return Err(rt.throw_str("RangeError: invalid currency code"));
                }
                f.currency = currency.to_ascii_uppercase();
            } else if f.style == "currency" {
                return Err(rt.throw_str("TypeError: missing currency"));
            }
            f.currency_display = opts.enumerated(
                rt,
                "currencyDisplay",
                "code name symbol narrowSymbol",
                "symbol",
            )?;
            f.accounting =
                opts.enumerated(rt, "currencySign", "standard accounting", "standard")?
                    == "accounting";
            if let Some(unit) = opts.string(rt, "unit")? {
                let valid = |s: &str| ROOT.lookup(&format!("unit/{s}")).is_some();
                if !valid(&unit)
                    && !unit
                        .split_once("-per-")
                        .is_some_and(|(a, b)| valid(a) && valid(b))
                {
                    return Err(rt.throw_str("RangeError: invalid unit"));
                }
                f.unit = unit;
            } else if f.style == "unit" {
                return Err(rt.throw_str("TypeError: missing unit"));
            }
            f.unit_display = opts.enumerated(rt, "unitDisplay", "long short narrow", "short")?;
            f.notation = opts.enumerated(
                rt,
                "notation",
                "scientific engineering compact standard",
                "standard",
            )?;
            if f.style == "percent" {
                places = (0, 0)
            }
            if f.style == "currency" && f.notation == "standard" {
                let n = ROOT
                    .lookup(&format!("digits/{}", f.currency))
                    .unwrap_or("2")
                    .parse::<usize>()
                    .unwrap_or(2);
                places = (n, n)
            }
        }
        f.integer = opts
            .integer(rt, "minimumIntegerDigits", 1, 21)?
            .unwrap_or(1);
        let min = opts.get(rt, "minimumFractionDigits")?;
        let max = opts.get(rt, "maximumFractionDigits")?;
        let low = opts.get(rt, "minimumSignificantDigits")?;
        let high = opts.get(rt, "maximumSignificantDigits")?;
        f.increment = opts.integer(rt, "roundingIncrement", 1, 5000)?.unwrap_or(1);
        if !matches!(
            f.increment,
            1 | 2 | 5 | 10 | 20 | 25 | 50 | 100 | 200 | 250 | 500 | 1000 | 2000 | 2500 | 5000
        ) {
            return Err(rt.throw_str("RangeError: invalid rounding increment"));
        }
        f.rounding = opts.enumerated(
            rt,
            "roundingMode",
            "ceil floor expand trunc halfCeil halfFloor halfExpand halfTrunc halfEven",
            "halfExpand",
        )?;
        f.priority = opts.enumerated(
            rt,
            "roundingPriority",
            "auto morePrecision lessPrecision",
            "auto",
        )?;
        f.strip = opts.enumerated(rt, "trailingZeroDisplay", "stripIfInteger auto", "auto")?
            == "stripIfInteger";
        let significant = !matches!(low, JsVal::Undefined) || !matches!(high, JsVal::Undefined);
        let fraction = !matches!(min, JsVal::Undefined) || !matches!(max, JsVal::Undefined);
        let get = |rt: &mut JsRuntime,
                   v: &JsVal,
                   min: usize,
                   max: usize|
         -> Result<Option<usize>, JsVal> {
            if matches!(v, JsVal::Undefined) {
                return Ok(None);
            }
            let n = rt.number_checked(v)?;
            if !(min as f64..=max as f64).contains(&n) {
                return Err(rt.throw_str("RangeError: invalid digits option"));
            }
            Ok(Some(n as usize))
        };
        if f.priority != "auto" || significant {
            let n = get(rt, &low, 1, 21)?.unwrap_or(1);
            f.precision = Some((n, get(rt, &high, n, 21)?.unwrap_or(21)));
        }
        if f.increment != 1 {
            places.1 = places.0
        }
        if f.priority != "auto" || (!significant && (fraction || f.notation != "compact")) {
            let a = get(rt, &min, 0, 100)?;
            let b = get(rt, &max, 0, 100)?;
            let a = a.unwrap_or_else(|| places.0.min(b.unwrap_or(100)));
            let b = b.unwrap_or_else(|| places.1.max(a));
            if a > b {
                return Err(rt.throw_str("RangeError: inconsistent fraction digits"));
            }
            f.fraction = Some((a, b));
        } else if !significant {
            f.fraction = Some((0, 0));
            f.precision = Some((1, 2));
            f.priority = "morePrecision";
        } else {
            f.fraction = None;
        }
        if f.increment != 1 {
            if f.precision.is_some() {
                return Err(rt.throw_str("TypeError: inconsistent rounding options"));
            }
            if f.fraction.is_some_and(|(a, b)| a != b) {
                return Err(rt.throw_str("RangeError: rounding increment requires fixed digits"));
            }
        }
        if !plural {
            f.compact = opts.enumerated(rt, "compactDisplay", "long short", "short")?;
            let default = if f.notation == "compact" {
                "min2"
            } else {
                "auto"
            };
            let value = opts.get(rt, "useGrouping")?;
            f.grouping = match value {
                JsVal::Undefined => default,
                JsVal::Bool(true) => "always",
                _ if !value.to_bool() => "never",
                _ => match rt.checked_text(&value)?.as_ref() {
                    "false" | "true" => default,
                    "min2" => "min2",
                    "auto" => "auto",
                    "always" => "always",
                    _ => return Err(rt.throw_str("RangeError: invalid grouping option")),
                },
            };
            f.sign = opts.enumerated(
                rt,
                "signDisplay",
                "auto never always exceptZero negative",
                "auto",
            )?;
        }
        Ok(f)
    }
    // DurationFormat uses intrinsic NumberFormat behaviour without
    // constructing a JS object or consulting user-modified prototypes.
    pub(super) fn duration(
        settings: Settings,
        unit: &str,
        style: &'static str,
        fraction: Option<(usize, usize)>,
        negative: bool,
        value: &str,
    ) -> Parts {
        let mut f = Self::decimal(settings);
        if matches!(style, "numeric" | "2-digit") {
            f.integer = if style == "2-digit" { 2 } else { 1 };
            f.grouping = "never";
        } else {
            f.style = "unit";
            f.unit = unit.into();
            f.unit_display = style;
        }
        f.rounding = "trunc";
        f.fraction = fraction.or(Some((0, 0)));
        f.render(Input::Real(negative, Decimal::raw(value)))
    }
    pub(super) fn decimal(settings: Settings) -> Self {
        Self {
            settings,
            kind: "cardinal",
            style: "decimal",
            currency: String::new(),
            currency_display: "symbol",
            accounting: false,
            unit: String::new(),
            unit_display: "short",
            notation: "standard",
            compact: "short",
            grouping: "auto",
            sign: "auto",
            integer: 1,
            fraction: Some((0, 3)),
            precision: None,
            priority: "auto",
            rounding: "halfExpand",
            increment: 1,
            strip: false,
        }
    }
    fn resolved(&self, rt: &mut JsRuntime, plural: bool) -> Value {
        let id = self.settings.resolved(rt, !plural);
        macro_rules! put {
            ($key:expr,$v:expr) => {
                rt.set_prop_raw(id, $key, JsVal::str($v))
            };
        }
        macro_rules! count {
            ($key:expr,$v:expr) => {
                rt.set_prop_raw(id, $key, JsVal::Number($v as f64))
            };
        }
        if plural {
            put!("type", self.kind);
            put!("notation", self.notation);
            if self.notation == "compact" {
                put!("compactDisplay", self.compact)
            }
        } else {
            put!("style", self.style);
            if self.style == "currency" {
                put!("currency", &self.currency);
                put!("currencyDisplay", self.currency_display);
                put!(
                    "currencySign",
                    if self.accounting {
                        "accounting"
                    } else {
                        "standard"
                    }
                );
            }
            if self.style == "unit" {
                put!("unit", &self.unit);
                put!("unitDisplay", self.unit_display);
            }
        }
        count!("minimumIntegerDigits", self.integer);
        if let Some((a, b)) = self.fraction {
            count!("minimumFractionDigits", a);
            count!("maximumFractionDigits", b);
        }
        if let Some((a, b)) = self.precision {
            count!("minimumSignificantDigits", a);
            count!("maximumSignificantDigits", b);
        }
        if plural {
            let keys = plural::categories(self.settings.locale, self.kind)
                .into_iter()
                .map(JsVal::str)
                .collect();
            let array = rt.alloc_array(keys);
            rt.set_prop_raw(id, "pluralCategories", JsVal::Object(array));
        } else {
            if self.grouping == "never" {
                rt.set_prop_raw(id, "useGrouping", JsVal::Bool(false))
            } else {
                put!("useGrouping", self.grouping)
            }
            put!("notation", self.notation);
            if self.notation == "compact" {
                put!("compactDisplay", self.compact)
            }
            put!("signDisplay", self.sign);
        }
        count!("roundingIncrement", self.increment);
        put!("roundingMode", self.rounding);
        put!("roundingPriority", self.priority);
        put!(
            "trailingZeroDisplay",
            if self.strip { "stripIfInteger" } else { "auto" }
        );
        Ok(JsVal::Object(id))
    }
}

mod round;
pub(super) use round::Input;
pub(crate) fn number(rt: &mut JsRuntime, value: JsVal, args: &[JsVal]) -> Value {
    let format = Format::create(rt, args, false)?;
    let input = Input::read(rt, &value)?;
    Ok(JsVal::str(format.render(input).text()))
}
fn format(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let service = instance(rt, &t)?;
    let Service::Number(f) = &service.service else {
        return Err(incompatible(rt));
    };
    let input = Input::read(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    f.render(input).output(rt, parts, None)
}
fn endpoints<'a>(rt: &mut JsRuntime, args: &'a [JsVal]) -> Result<(&'a JsVal, &'a JsVal), JsVal> {
    match args {
        [a, b, ..] if !matches!(a, JsVal::Undefined) && !matches!(b, JsVal::Undefined) => {
            Ok((a, b))
        }
        _ => Err(rt.throw_str("TypeError: expected two range values")),
    }
}
/// Collapse an identical outer unit, or an identical pattern with more
/// than one scalar of affix material. A bare sign is never shared.
fn collapse(a: &mut Parts, b: &mut Parts) -> (Parts, Parts, bool) {
    fn bounds(p: &Parts) -> (usize, usize) {
        let numeric = |e: &(&str, String)| {
            matches!(e.0, "integer" | "fraction" | "infinity" | "exponentInteger")
        };
        let start = p.0.iter().position(numeric).unwrap_or(0);
        let end = p.0.iter().rposition(numeric).map_or(p.0.len(), |i| i + 1);
        (start, end)
    }
    let (l, r) = bounds(a);
    let (other_l, other_r) = bounds(b);
    let left = &a.0[..l];
    let right = &a.0[r..];
    let affix = left.iter().chain(right);
    let unit = affix
        .clone()
        .any(|e| matches!(e.0, "currency" | "percentSign" | "unit"));
    if unit
        && left == &b.0[..other_l]
        && right == &b.0[other_r..]
        && affix.map(|e| e.1.chars().count()).sum::<usize>() > 1
    {
        let suffix = Parts(a.0.split_off(r));
        let prefix = Parts(a.0.drain(..l).collect());
        b.0.truncate(other_r);
        b.0.drain(..other_l);
        return (prefix, suffix, false);
    }
    if right == &b.0[other_r..]
        && right.iter().any(|e| e.0 == "unit")
        && right.iter().map(|e| e.1.chars().count()).sum::<usize>() > 1
    {
        let suffix = Parts(a.0.split_off(r));
        b.0.truncate(other_r);
        return (Parts::default(), suffix, l > 0 || other_l > 0);
    }
    (
        Parts::default(),
        Parts::default(),
        l > 0 || other_l > 0 || r < a.0.len() || other_r < b.0.len(),
    )
}
fn range(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let service = instance(rt, &t)?;
    let Service::Number(f) = &service.service else {
        return Err(incompatible(rt));
    };
    let (start, end) = endpoints(rt, args)?;
    let a = Input::read(rt, start)?;
    let b = Input::read(rt, end)?;
    if matches!(a, Input::Nan) || matches!(b, Input::Nan) {
        return Err(rt.throw_str("RangeError: NaN range"));
    }
    let mut a = f.render(a);
    let mut b = f.render(b);
    let locale = f.settings.locale;
    let mut result = Vec::new();
    let mut text = String::new();
    let mut emit = |part: Parts, source: &str| {
        if parts {
            result.extend(part.values(rt, None, Some(source)))
        } else {
            text.push_str(&part.text())
        }
    };
    if a.0 == b.0 {
        let mut out = Parts::default();
        out.put(
            "approximatelySign",
            f.settings.symbols("approximatelySign", "~"),
        );
        out.0.extend(a.0);
        emit(out, "shared")
    } else {
        let mut separator = Parts::default();
        let pat = locale.lookup("misc/range").unwrap_or("{0}–{1}");
        let (prefix, suffix, spaced) = collapse(&mut a, &mut b);
        let middle = pat.replace("{0}", "").replace("{1}", "");
        separator.put(
            "literal",
            if spaced && middle == "–" {
                " – ".to_string()
            } else {
                middle
            },
        );
        emit(prefix, "shared");
        emit(a, "startRange");
        emit(separator, "shared");
        emit(b, "endRange");
        emit(suffix, "shared");
    }
    if parts {
        Ok(JsVal::Object(rt.alloc_array(result)))
    } else {
        Ok(JsVal::str(text))
    }
}
pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let proto = constructor(rt, intl, "NumberFormat", |rt, t, args| {
        let f = Format::create(rt, args, false)?;
        legacy(rt, "NumberFormat", Service::Number(f), t)
    });
    rt.native_getter(proto, "format", "get format", |rt, t, _| {
        let t = unwrap(rt, t, "NumberFormat")?;
        let service = instance(rt, &t)?;
        let Service::Number(_) = service.service else {
            return Err(incompatible(rt));
        };
        let JsVal::Object(id) = t else { unreachable!() };
        let f = service.bound.get().unwrap_or_else(|| {
            let call = rt.bind_intl(id, 1, |rt, t, args| format(rt, t, args, false));
            service.bound.set(Some(call));
            call
        });
        Ok(JsVal::Object(f))
    });
    method(rt, proto, "formatToParts", 1, |rt, t, args| {
        format(rt, t, args, true)
    });
    method(rt, proto, "formatRange", 2, |rt, t, args| {
        range(rt, t, args, false)
    });
    method(rt, proto, "formatRangeToParts", 2, |rt, t, args| {
        range(rt, t, args, true)
    });
    method(rt, proto, "resolvedOptions", 0, |rt, t, _| {
        let t = unwrap(rt, t, "NumberFormat")?;
        let s = instance(rt, &t)?;
        if let Service::Number(f) = &s.service {
            f.resolved(rt, false)
        } else {
            Err(incompatible(rt))
        }
    });
    let proto = constructor(rt, intl, "PluralRules", |rt, _, args| {
        if let Some(v) = args.get(1)
            && !matches!(v, JsVal::Object(_) | JsVal::Undefined)
        {
            return Err(rt.throw_str("TypeError: invalid options"));
        }
        let f = Format::create(rt, args, true)?;
        object(rt, "PluralRules", Service::Plural(f))
    });
    method(rt, proto, "select", 1, |rt, t, args| {
        let s = instance(rt, &t)?;
        let Service::Plural(f) = &s.service else {
            return Err(incompatible(rt));
        };
        let n = rt.number_checked(args.first().unwrap_or(&JsVal::Undefined))?;
        Ok(JsVal::str(f.category(n)))
    });
    method(rt, proto, "selectRange", 2, |rt, t, args| {
        let s = instance(rt, &t)?;
        let Service::Plural(f) = &s.service else {
            return Err(incompatible(rt));
        };
        let (a, b) = endpoints(rt, args)?;
        let a = rt.number_checked(a)?;
        let b = rt.number_checked(b)?;
        if a.is_nan() || b.is_nan() {
            return Err(rt.throw_str("RangeError: NaN range"));
        }
        Ok(JsVal::str(plural::range(
            f.settings.locale,
            f.category(a),
            f.category(b),
        )))
    });
    method(rt, proto, "resolvedOptions", 0, |rt, t, _| {
        let s = instance(rt, &t)?;
        if let Service::Plural(f) = &s.service {
            f.resolved(rt, true)
        } else {
            Err(incompatible(rt))
        }
    });
}
