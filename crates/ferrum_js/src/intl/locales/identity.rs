//! Intl.Locale. Store the canonical language tag in an internal slot.
//! The parser separates private use from Unicode extensions so values in
//! an opaque private suffix cannot influence formatters.
use super::super::*;
use super::{base, canonicalize, language, likely, region, script, variant};
use std::collections::{BTreeMap, BTreeSet};

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

#[derive(Debug, PartialEq, Eq, Clone, Default)]
struct Language {
    lang: String,
    script: String,
    region: String,
    variants: String,
}
impl Language {
    fn parse(tag: &str) -> Self {
        let mut p = base(tag).split('-').peekable();
        Self {
            lang: p.next().unwrap_or_default().into(),
            script: p.next_if(|s| script(s)).unwrap_or_default().into(),
            region: p.next_if(|s| region(s)).unwrap_or_default().into(),
            variants: p.collect::<Vec<_>>().join("-"),
        }
    }
    fn name(&self) -> String {
        [&self.lang, &self.script, &self.region, &self.variants]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("-")
    }
    fn maximize(&self) -> Self {
        let l = &self.lang;
        let s = if self.script == "Zzzz" {
            ""
        } else {
            &self.script
        };
        let r = if self.region == "ZZ" {
            ""
        } else {
            &self.region
        };
        let candidates = [
            format!("{l}-{s}-{r}"),
            format!("{l}-{s}"),
            format!("{l}-{r}"),
            l.clone(),
        ];
        let Some(full) = candidates.iter().find_map(|key| likely(key)) else {
            return self.clone();
        };
        let mut new = Self::parse(full);
        if l != "und" {
            new.lang = l.clone()
        }
        if !s.is_empty() {
            new.script = s.into()
        }
        if !r.is_empty() {
            new.region = r.into()
        }
        new.variants = self.variants.clone();
        new
    }
    fn minimize(&self) -> Self {
        let full = self.maximize();
        for (script, region) in [
            ("", ""),
            ("", full.region.as_str()),
            (full.script.as_str(), ""),
        ] {
            let trial = Self {
                lang: full.lang.clone(),
                script: script.into(),
                region: region.into(),
                variants: full.variants.clone(),
            };
            if trial.maximize() == full {
                return trial;
            }
        }
        full
    }
}

#[derive(Default)]
struct Ext<'a> {
    attrs: Vec<&'a str>,
    keywords: BTreeMap<&'a str, String>,
    other: String,
}
impl<'a> Ext<'a> {
    fn parse(tag: &'a str) -> Self {
        let mut ext = Self::default();
        let mut iter = tag[base(tag).len()..]
            .split('-')
            .filter(|s| !s.is_empty())
            .peekable();
        while let Some(part) = iter.next() {
            if part == "x" {
                ext.other.push_str("-x");
                for private in iter {
                    ext.other.push('-');
                    ext.other.push_str(private)
                }
                break;
            }
            if part != "u" {
                ext.other.push('-');
                ext.other.push_str(part);
                continue;
            }
            while let Some(attr) = iter.next_if(|s| s.len() >= 3) {
                ext.attrs.push(attr)
            }
            while let Some(key) = iter.next_if(|s| s.len() == 2) {
                let mut value = Vec::new();
                while let Some(word) = iter.next_if(|s| s.len() >= 3) {
                    value.push(word)
                }
                ext.keywords.insert(key, value.join("-"));
            }
        }
        ext
    }
    fn compose(&self, name: &str) -> Option<String> {
        let mut out = String::from(name);
        if !self.attrs.is_empty() || !self.keywords.is_empty() {
            out.push_str("-u");
            for attr in &self.attrs {
                out.push('-');
                out.push_str(attr)
            }
            for (key, val) in &self.keywords {
                out.push('-');
                out.push_str(key);
                if !val.is_empty() {
                    out.push('-');
                    out.push_str(val)
                }
            }
        }
        out.push_str(&self.other);
        canonicalize(&out)
    }
}
pub(in crate::intl) fn keyword(tag: &str, key: &str) -> Option<String> {
    Ext::parse(tag).keywords.remove(key)
}
pub(in crate::intl) fn internal(rt: &JsRuntime, v: &JsVal) -> Option<String> {
    if let JsVal::Object(id) = v
        && let ObjectKind::Intl(s) = &rt.heap[id.0].kind
        && let Service::Locale(tag) = &s.service
    {
        Some(tag.clone())
    } else {
        None
    }
}
fn value(rt: &mut JsRuntime, t: &JsVal) -> Result<String, JsVal> {
    internal(rt, t).ok_or_else(|| incompatible(rt))
}
pub(in crate::intl) fn valid_type(s: &str) -> bool {
    s.split('-')
        .all(|p| (3..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}
fn valid_variants(s: &str) -> bool {
    s.split('-').all(|p| {
        !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_alphanumeric()) && variant(p)
    })
}
fn construct(rt: &mut JsRuntime, _: JsVal, args: &[JsVal]) -> Value {
    let Some(tag @ (JsVal::Str(_) | JsVal::Object(_))) = args.first() else {
        return Err(rt.throw_str("TypeError: expected a locale or string"));
    };
    let raw = match internal(rt, tag) {
        Some(s) => s,
        None => rt.checked_text(tag)?.to_string(),
    };
    let opts = Options::new(rt, args.get(1))?;
    let error = |rt: &mut JsRuntime| rt.throw_str("RangeError: invalid language tag");
    let tag = canonicalize(&raw).ok_or_else(|| error(rt))?;
    let mut lang = Language::parse(&tag);
    let mut ext = Ext::parse(&tag);
    for (key, slot, valid) in [
        ("language", &mut lang.lang, language as fn(&str) -> bool),
        ("script", &mut lang.script, script),
        ("region", &mut lang.region, region),
        ("variants", &mut lang.variants, valid_variants),
    ] {
        if let Some(val) = opts.string(rt, key)? {
            if !valid(&val) {
                return Err(error(rt));
            }
            *slot = val;
        }
    }
    let name = canonicalize(&lang.name()).ok_or_else(|| error(rt))?;
    for (key, option) in [
        ("ca", "calendar"),
        ("co", "collation"),
        ("fw", "firstDayOfWeek"),
        ("hc", "hourCycle"),
        ("kf", "caseFirst"),
        ("kn", "numeric"),
        ("nu", "numberingSystem"),
    ] {
        let val = if key == "kn" {
            let v = opts.get(rt, option)?;
            if matches!(v, JsVal::Undefined) {
                continue;
            }
            v.to_bool().to_string()
        } else {
            let Some(mut v) = opts.string(rt, option)? else {
                continue;
            };
            if key == "fw"
                && v.len() == 1
                && let Some(d) = v.parse::<usize>().ok().filter(|d| *d <= 7)
            {
                v = DAYS[(d + 6) % 7].into()
            }
            let valid = match key {
                "hc" => matches!(v.as_str(), "h11" | "h12" | "h23" | "h24"),
                "kf" => matches!(v.as_str(), "upper" | "lower" | "false"),
                _ => valid_type(&v),
            };
            if !valid {
                return Err(rt.throw_str(format!("RangeError: invalid {option}")));
            }
            v
        };
        ext.keywords.insert(key, val);
    }
    let tag = ext.compose(&name).ok_or_else(|| error(rt))?;
    object(rt, "Locale", Service::Locale(tag))
}
fn read(rt: &mut JsRuntime, t: JsVal, key: &str) -> Value {
    let tag = value(rt, &t)?;
    let lang = Language::parse(&tag);
    let part = match key {
        "tag" => return Ok(JsVal::str(tag)),
        "baseName" => return Ok(JsVal::str(base(&tag))),
        "language" => lang.lang,
        "script" => lang.script,
        "region" => lang.region,
        "variants" => lang.variants,
        "kn" => {
            return Ok(JsVal::Bool(
                keyword(&tag, key).is_some_and(|s| s.is_empty()),
            ));
        }
        _ => return Ok(keyword(&tag, key).map_or(JsVal::Undefined, JsVal::str)),
    };
    Ok(if part.is_empty() {
        JsVal::Undefined
    } else {
        JsVal::str(part)
    })
}
fn resize(rt: &mut JsRuntime, t: JsVal, max: bool) -> Value {
    let tag = value(rt, &t)?;
    let lang = Language::parse(&tag);
    let mut name = if max {
        lang.maximize()
    } else {
        lang.minimize()
    }
    .name();
    name.push_str(&tag[base(&tag).len()..]);
    object(rt, "Locale", Service::Locale(name))
}

fn prefix_region(s: &str) -> Option<String> {
    let n = if s.as_bytes().first()?.is_ascii_digit() {
        3
    } else {
        2
    };
    let prefix = s.get(..n)?;
    (s.len() > n && region(prefix)).then(|| prefix.to_ascii_uppercase())
}
pub(in crate::intl) fn territory(tag: &str) -> String {
    let lang = Language::parse(tag);
    if let Some(r) = keyword(tag, "rg").as_deref().and_then(prefix_region) {
        return r;
    }
    if !lang.region.is_empty() {
        return lang.region;
    }
    if let Some(r) = keyword(tag, "sd").as_deref().and_then(prefix_region) {
        return r;
    }
    let r = lang.maximize().region;
    if r.is_empty() { "001".into() } else { r }
}
fn regional(kind: &str, territory: &str) -> &'static str {
    ROOT.lookup(&format!("{kind}/{territory}"))
        .or_else(|| ROOT.lookup(&format!("{kind}/001")))
        .unwrap_or_default()
}
pub(in crate::intl) fn hour_cycle(tag: &str) -> &'static str {
    let region = territory(tag);
    let lang = tag.split('-').next().unwrap();
    ROOT.lookup(&format!("hours/{lang}-{region}"))
        .unwrap_or_else(|| regional("hours", &region))
}
pub(in crate::intl) fn collations(tag: &str) -> BTreeSet<&'static str> {
    let mut set: BTreeSet<_> = ROOT
        .lookup("co/root")
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    let mut name = base(tag);
    loop {
        if let Some(available) = ROOT.lookup(&format!("co/{name}")) {
            set.extend(available.split_whitespace());
        }
        if let Some((parent, _)) = name.rsplit_once('-') {
            name = parent
        } else {
            break;
        }
    }
    set
}
fn list(rt: &mut JsRuntime, t: JsVal, key: &str) -> Value {
    let tag = value(rt, &t)?;
    let mut items = Vec::new();
    if let Some(preferred) = keyword(&tag, key).filter(|_| key != "tz") {
        items.push(JsVal::str(preferred))
    } else {
        match key {
            "ca" => items.extend(
                regional("calendars", &territory(&tag))
                    .split_whitespace()
                    .map(JsVal::str),
            ),
            "hc" => items.push(JsVal::str(hour_cycle(&tag))),
            "co" => items.extend(collations(&tag).into_iter().map(JsVal::str)),
            "tz" => {
                let lang = Language::parse(&tag);
                if lang.region.is_empty() {
                    return Ok(JsVal::Undefined);
                }
                items.extend(zones::names(Some(&lang.region)).into_iter().map(JsVal::str));
            }
            _ => {
                let loc = Locale::resolve(&tag).unwrap_or(ROOT);
                let first = loc.lookup("defaultNumberingSystem").unwrap_or("latn");
                items.push(JsVal::str(first));
                for field in ["other/native", "other/traditional", "other/finance"] {
                    if let Some(system) = loc.lookup(field)
                        && system != first
                        && ROOT.lookup(&format!("nu/{system}")).is_some()
                        && !items
                            .iter()
                            .any(|v| matches!(v,JsVal::Str(s) if &**s==system))
                    {
                        items.push(JsVal::str(system));
                    }
                }
            }
        }
    }
    Ok(JsVal::Object(rt.alloc_array(items)))
}
fn info(rt: &mut JsRuntime, t: JsVal, week: bool) -> Value {
    let tag = value(rt, &t)?;
    let id = rt.alloc_plain_obj();
    if week {
        let region = territory(&tag);
        let day = |code: &str| DAYS.iter().position(|s| *s == code).map(|i| i + 1);
        let first = keyword(&tag, "fw")
            .and_then(|s| day(&s))
            .or_else(|| day(regional("firstDay", &region)))
            .unwrap_or(1);
        let start = day(regional("weekendStart", &region)).unwrap_or(6);
        let end = day(regional("weekendEnd", &region)).unwrap_or(7);
        let weekend = (1..=7)
            .filter(|i| {
                if start > end {
                    *i >= start || *i <= end
                } else {
                    (start..=end).contains(i)
                }
            })
            .map(|i| JsVal::Number(i as f64))
            .collect();
        let weekend = rt.alloc_array(weekend);
        rt.set_prop_raw(id, "firstDay", JsVal::Number(first as f64));
        rt.set_prop_raw(id, "weekend", JsVal::Object(weekend))
    } else {
        let lang = Language::parse(&tag);
        let script = if lang.script.is_empty() {
            lang.maximize().script
        } else {
            lang.script
        };
        let direction = ROOT.lookup(&format!("dir/{script}"));
        rt.set_prop_raw(
            id,
            "direction",
            direction.map_or(JsVal::Undefined, JsVal::str),
        )
    }
    Ok(JsVal::Object(id))
}
pub(in crate::intl) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let p = constructor(rt, intl, "Locale", construct);
    macro_rules! accessor {
        ($key:literal,$slot:literal) => {
            rt.native_getter(p, $key, concat!("get ", $key), |rt, t, _| {
                read(rt, t, $slot)
            })
        };
    }
    accessor!("baseName", "baseName");
    accessor!("language", "language");
    accessor!("script", "script");
    accessor!("region", "region");
    accessor!("variants", "variants");
    accessor!("calendar", "ca");
    accessor!("collation", "co");
    accessor!("hourCycle", "hc");
    accessor!("caseFirst", "kf");
    accessor!("numeric", "kn");
    accessor!("numberingSystem", "nu");
    accessor!("firstDayOfWeek", "fw");
    method(rt, p, "toString", 0, |rt, t, _| read(rt, t, "tag"));
    method(rt, p, "maximize", 0, |rt, t, _| resize(rt, t, true));
    method(rt, p, "minimize", 0, |rt, t, _| resize(rt, t, false));
    method(rt, p, "getCalendars", 0, |rt, t, _| list(rt, t, "ca"));
    method(rt, p, "getCollations", 0, |rt, t, _| list(rt, t, "co"));
    method(rt, p, "getHourCycles", 0, |rt, t, _| list(rt, t, "hc"));
    method(rt, p, "getNumberingSystems", 0, |rt, t, _| {
        list(rt, t, "nu")
    });
    method(rt, p, "getTimeZones", 0, |rt, t, _| list(rt, t, "tz"));
    method(rt, p, "getTextInfo", 0, |rt, t, _| info(rt, t, false));
    method(rt, p, "getWeekInfo", 0, |rt, t, _| info(rt, t, true));
}
