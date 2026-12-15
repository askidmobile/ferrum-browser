//! ECMA-402 services backed by the bundled Unicode CLDR data. Settings
//! belong to the individual formatter. They cannot be changed by assigning
//! similarly named JS properties or by modifying resolvedOptions().
use crate::{
    JsRuntime, JsVal, ObjId,
    value::{NativeFn, ObjectKind},
};
use std::{cell::Cell, rc::Rc};
mod collation;
mod data;
pub(crate) mod dates;
mod display_names;
pub(crate) mod duration;
mod locales;
mod numbers;
mod plural;
mod segmenter;
mod sequences;
pub(crate) mod zones;
use data::{Locale, ROOT};
pub(crate) use numbers::number;

type Value = Result<JsVal, JsVal>;
pub struct Instance {
    service: Service,
    pub(crate) bound: Cell<Option<ObjId>>,
}
enum Service {
    Locale(String),
    Display(display_names::Names),
    Segmenter(Settings, &'static str),
    Segments(Rc<segmenter::Text>),
    SegmentIterator(Rc<segmenter::Text>, Cell<usize>),
    Collator(collation::Collator),
    Date(dates::Format),
    Duration(duration::Format),
    Number(numbers::Format),
    Plural(numbers::Format),
    List(sequences::List),
    Relative(sequences::Relative),
}
fn object(rt: &mut JsRuntime, name: &'static str, service: Service) -> Value {
    let proto = rt.dom_interfaces[name];
    let inst = Instance {
        service,
        bound: Cell::new(None),
    };
    Ok(JsVal::Object(
        rt.alloc_obj(Some(proto), ObjectKind::Intl(Rc::new(inst))),
    ))
}
fn instance(rt: &mut JsRuntime, t: &JsVal) -> Result<Rc<Instance>, JsVal> {
    if let JsVal::Object(id) = *t
        && let ObjectKind::Intl(s) = &rt.heap[id.0].kind
    {
        return Ok(s.clone());
    }
    Err(incompatible(rt))
}
// The symbol is unique to the realm. The first user-created symbol has id 1.
const LEGACY: &str = "@@sym:0:IntlLegacyConstructedSymbol";
fn intl_ctor(name: &str) -> &'static str {
    if name == "NumberFormat" {
        "Intl.NumberFormat"
    } else {
        "Intl.DateTimeFormat"
    }
}
fn legacy(rt: &mut JsRuntime, name: &'static str, service: Service, receiver: JsVal) -> Value {
    let created = object(rt, name, service)?;
    if let JsVal::Object(id) = receiver
        && rt.has_instance(rt.dom_interfaces[intl_ctor(name)], &receiver)?
    {
        rt.intl_legacy_define(id, LEGACY, created)?;
        Ok(receiver)
    } else {
        Ok(created)
    }
}
fn unwrap(rt: &mut JsRuntime, t: JsVal, name: &str) -> Value {
    if let JsVal::Object(id) = t
        && !matches!(rt.heap[id.0].kind, ObjectKind::Intl(_))
        && rt.has_instance(rt.dom_interfaces[intl_ctor(name)], &t)?
    {
        return rt.get_prop(&t, LEGACY);
    }
    Ok(t)
}
fn incompatible(rt: &mut JsRuntime) -> JsVal {
    rt.throw_str("TypeError: incompatible Intl receiver")
}
fn method(rt: &mut JsRuntime, proto: ObjId, name: &'static str, n: u8, f: NativeFn) {
    rt.set_native_method(proto, name, f);
    if let JsVal::Object(id) = rt.heap[proto.0].props[name].value {
        rt.heap[id.0].native_length = n;
    }
}
fn constructor(rt: &mut JsRuntime, intl: ObjId, name: &'static str, ctor: NativeFn) -> ObjId {
    let c = rt.alloc_native_fn(name, ctor);
    let proto = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(name, proto);
    if matches!(name, "NumberFormat" | "DateTimeFormat") {
        rt.dom_interfaces.insert(intl_ctor(name), c);
    }
    rt.set_hidden(c, "prototype", JsVal::Object(proto));
    let slot = rt.heap[c.0].props.get_mut("prototype").unwrap();
    slot.configurable = false;
    slot.writable = false;
    rt.set_hidden(proto, "constructor", JsVal::Object(c));
    rt.set_hidden(proto, "@@toStringTag", JsVal::str(format!("Intl.{name}")));
    rt.heap[proto.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    if name == "Locale" {
        rt.heap[c.0].native_length = 1;
        rt.set_hidden(intl, name, JsVal::Object(c));
        return proto;
    }
    method(rt, c, "supportedLocalesOf", 1, |rt, _, args| {
        let requested = locales::requested(rt, args.first())?;
        let opts = Options::new(rt, args.get(1))?;
        opts.enumerated(rt, "localeMatcher", "lookup best fit", "best fit")?;
        let supported = requested
            .iter()
            .filter(|tag| Locale::resolve(tag).is_some())
            .map(JsVal::str)
            .collect();
        Ok(JsVal::Object(rt.alloc_array(supported)))
    });
    rt.set_hidden(intl, name, JsVal::Object(c));
    proto
}
pub(crate) fn install(rt: &mut JsRuntime, intl: ObjId) {
    rt.set_hidden(intl, "@@toStringTag", JsVal::str("Intl"));
    rt.heap[intl.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    method(rt, intl, "getCanonicalLocales", 1, |rt, _, a| {
        let out = locales::requested(rt, a.first())?
            .iter()
            .map(JsVal::str)
            .collect();
        Ok(JsVal::Object(rt.alloc_array(out)))
    });
    method(rt, intl, "supportedValuesOf", 1, |rt, _, args| {
        let key = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
        let values = match &*key {
            "calendar" => dates::calendar::SUPPORTED.to_vec(),
            "timeZone" => zones::names(None),
            "numberingSystem" | "collation" | "currency" | "unit" => ROOT
                .lookup(&format!("supported/{key}"))
                .unwrap_or("")
                .split_ascii_whitespace()
                .collect(),
            _ => return Err(rt.throw_str("RangeError: invalid Intl key")),
        };
        let result = values.into_iter().map(JsVal::str).collect();
        Ok(JsVal::Object(rt.alloc_array(result)))
    });
    locales::identity::install(rt, intl);
    collation::install(rt, intl);
    dates::install(rt, intl);
    display_names::install(rt, intl);
    duration::install(rt, intl);
    numbers::install(rt, intl);
    sequences::install(rt, intl);
    segmenter::install(rt, intl);
}
struct Options(JsVal);
impl Options {
    fn new(rt: &mut JsRuntime, options: Option<&JsVal>) -> Result<Self, JsVal> {
        if matches!(options, Some(JsVal::Null)) {
            return Err(rt.throw_str("TypeError: null options"));
        }
        Ok(Self(options.cloned().unwrap_or(JsVal::Undefined)))
    }
    fn require_object(&self, rt: &mut JsRuntime) -> Result<(), JsVal> {
        if !matches!(self.0, JsVal::Object(_) | JsVal::Undefined) {
            return Err(rt.throw_str("TypeError: expected an options object"));
        }
        Ok(())
    }
    fn get(&self, rt: &mut JsRuntime, name: &str) -> Value {
        if matches!(self.0, JsVal::Undefined) {
            Ok(JsVal::Undefined)
        } else {
            rt.get_prop(&self.0, name)
        }
    }
    fn string(&self, rt: &mut JsRuntime, name: &str) -> Result<Option<String>, JsVal> {
        let value = self.get(rt, name)?;
        if matches!(value, JsVal::Undefined) {
            Ok(None)
        } else {
            Ok(Some(rt.checked_text(&value)?.to_string()))
        }
    }
    fn choice(
        &self,
        rt: &mut JsRuntime,
        key: &str,
        accepted: &'static str,
    ) -> Result<Option<&'static str>, JsVal> {
        let Some(input) = self.string(rt, key)? else {
            return Ok(None);
        };
        let found = accepted.split_ascii_whitespace().find(|s| *s == input);
        found
            .map(Some)
            .ok_or_else(|| rt.throw_str(format!("RangeError: invalid {key}")))
    }
    fn unicode_type(&self, rt: &mut JsRuntime, key: &str) -> Result<Option<String>, JsVal> {
        let Some(val) = self.string(rt, key)? else {
            return Ok(None);
        };
        if !locales::identity::valid_type(&val) {
            return Err(rt.throw_str(format!("RangeError: invalid {key}")));
        }
        Ok(Some(val.to_ascii_lowercase()))
    }
    fn boolean(&self, rt: &mut JsRuntime, key: &str) -> Result<Option<bool>, JsVal> {
        let value = self.get(rt, key)?;
        Ok((!matches!(value, JsVal::Undefined)).then(|| value.to_bool()))
    }
    fn enumerated(
        &self,
        rt: &mut JsRuntime,
        name: &str,
        choices: &'static str,
        default: &'static str,
    ) -> Result<&'static str, JsVal> {
        let Some(s) = self.string(rt, name)? else {
            return Ok(default);
        };
        if s == default {
            return Ok(default);
        }
        choices
            .split_ascii_whitespace()
            .find(|k| *k == s)
            .ok_or_else(|| rt.throw_str(format!("RangeError: invalid {name}")))
    }
    fn integer(
        &self,
        rt: &mut JsRuntime,
        name: &str,
        min: usize,
        max: usize,
    ) -> Result<Option<usize>, JsVal> {
        let value = self.get(rt, name)?;
        if matches!(value, JsVal::Undefined) {
            return Ok(None);
        }
        let n = rt.number_checked(&value)?;
        if !(min as f64..=max as f64).contains(&n) {
            return Err(rt.throw_str(format!("RangeError: invalid {name}")));
        }
        Ok(Some(n as usize))
    }
}
#[derive(Clone)]
struct Settings {
    locale: Locale,
    tag: String,
    system: String,
}
impl Settings {
    fn select(rt: &mut JsRuntime, args: &[JsVal]) -> Result<(Self, Options, String), JsVal> {
        let requested = locales::requested(rt, args.first())?;
        let opts = Options::new(rt, args.get(1))?;
        if let Some(matcher) = opts.string(rt, "localeMatcher")?
            && !matches!(matcher.as_str(), "best fit" | "lookup")
        {
            return Err(rt.throw_str("RangeError: invalid localeMatcher"));
        }
        let (locale, matched, tag) = requested
            .iter()
            .find_map(|s| Locale::matched(s).map(|(loc, matched)| (loc, matched, s.as_str())))
            .unwrap_or((Locale::direct("ru-RU").unwrap(), "ru-RU", "ru-RU"));
        let system = locale
            .lookup("defaultNumberingSystem")
            .unwrap_or("latn")
            .to_string();
        Ok((
            Self {
                locale,
                tag: matched.to_string(),
                system,
            },
            opts,
            tag.to_owned(),
        ))
    }
    fn numbering(
        &mut self,
        rt: &mut JsRuntime,
        opts: &Options,
        original: &str,
    ) -> Result<(), JsVal> {
        let ext = locales::identity::keyword(original, "nu");
        let extension = ext.as_deref();
        let option = opts.unicode_type(rt, "numberingSystem")?;
        let supported = |s: &&str| ROOT.lookup(&format!("nu/{s}")).is_some();
        if let Some(system) = option
            .as_deref()
            .filter(supported)
            .or_else(|| extension.filter(supported))
        {
            self.system = system.into();
            if extension == Some(system) {
                self.tag.push_str("-u-nu-");
                self.tag.push_str(system)
            }
        }
        Ok(())
    }
    fn read(rt: &mut JsRuntime, args: &[JsVal], numbers: bool) -> Result<(Self, Options), JsVal> {
        let (mut settings, opts, original) = Self::select(rt, args)?;
        if numbers {
            settings.numbering(rt, &opts, &original)?
        }
        Ok((settings, opts))
    }
    fn symbols(&self, name: &str, default: &'static str) -> &'static str {
        self.locale
            .lookup(&format!("sym/{}/{name}", self.system))
            .or_else(|| self.locale.lookup(&format!("sym/latn/{name}")))
            .unwrap_or(default)
    }
    fn translate(&self, s: &str) -> String {
        if self.system == "latn" {
            return s.into();
        }
        let digits = ROOT
            .lookup(&format!("nu/{}", self.system))
            .unwrap_or("0123456789");
        s.chars()
            .map(|c| {
                c.to_digit(10)
                    .and_then(|d| digits.chars().nth(d as usize))
                    .unwrap_or(c)
            })
            .collect()
    }
    fn resolved(&self, rt: &mut JsRuntime, numbers: bool) -> ObjId {
        let id = rt.alloc_plain_obj();
        rt.set_prop_raw(id, "locale", JsVal::str(&self.tag));
        if numbers {
            rt.set_prop_raw(id, "numberingSystem", JsVal::str(&self.system))
        }
        id
    }
}
#[derive(Default, Clone)]
struct Parts(Vec<(&'static str, String)>);
impl Parts {
    fn put(&mut self, key: &'static str, s: impl Into<String>) {
        let text = s.into();
        if text.is_empty() {
            return;
        }
        if key == "literal"
            && let Some(("literal", last)) = self.0.last_mut()
        {
            last.push_str(&text);
        } else {
            self.0.push((key, text))
        }
    }
    fn text(&self) -> String {
        self.0.iter().map(|(_, s)| s.as_str()).collect()
    }
    fn values(&self, rt: &mut JsRuntime, unit: Option<&str>, source: Option<&str>) -> Vec<JsVal> {
        self.labelled(rt, unit, source, false)
    }
    fn labelled(
        &self,
        rt: &mut JsRuntime,
        unit: Option<&str>,
        source: Option<&str>,
        include_literals: bool,
    ) -> Vec<JsVal> {
        self.0
            .iter()
            .map(|(kind, text)| {
                let part = rt.alloc_plain_obj();
                rt.set_prop_raw(part, "type", JsVal::str(*kind));
                rt.set_prop_raw(part, "value", JsVal::str(text));
                if let Some(unit) = unit
                    && (include_literals || *kind != "literal")
                {
                    rt.set_prop_raw(part, "unit", JsVal::str(unit));
                }
                if let Some(source) = source {
                    rt.set_prop_raw(part, "source", JsVal::str(source));
                }
                JsVal::Object(part)
            })
            .collect()
    }
    fn output(self, rt: &mut JsRuntime, parts: bool, unit: Option<&str>) -> Value {
        if parts {
            let values = self.values(rt, unit, None);
            Ok(JsVal::Object(rt.alloc_array(values)))
        } else {
            Ok(JsVal::str(self.text()))
        }
    }
}
