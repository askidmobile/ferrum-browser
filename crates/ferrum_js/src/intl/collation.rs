//! String collation and locale-aware casing. UCA 18 + CLDR 49.
//! Separate per-language tailoring from the default Unicode element table.
mod casing;
mod keys;
mod table;
use super::*;
use keys::Order;
use locales::identity;
use table::Layer;

pub(super) struct Collator {
    settings: Settings,
    usage: &'static str,
    collation: String,
    order: Order,
}
fn tailoring(loc: Locale, key: &str, usage: &str) -> (Vec<Layer>, u32) {
    let lang = loc.language();
    let standard = if lang == "zh" {
        if loc.name().contains("Hant") {
            "stroke"
        } else {
            "pinyin"
        }
    } else {
        "standard"
    };
    let key = if usage == "search" && lang == "de" {
        "phonebk"
    } else if key == "default" {
        standard
    } else {
        key
    };
    let mut layers = Vec::new();
    let mut flags = 0;
    let mut add = |name: &str, kind: &str| {
        if let Some(layer) = Layer::find(&format!("{name}/{kind}")) {
            flags |= layer.flags;
            layers.push(layer);
        }
    };
    if usage == "search" {
        add(lang, "search")
    }
    if loc.name() != lang {
        add(loc.name(), key)
    }
    add(lang, key);
    if matches!(key, "emoji" | "eor") {
        add("root", key)
    }
    if key != "standard" && standard == "standard" {
        add(lang, "standard")
    }
    layers.push(Layer::root());
    (layers, flags)
}
impl Collator {
    fn create(rt: &mut JsRuntime, a: &[JsVal]) -> Result<Self, JsVal> {
        let requested = locales::requested(rt, a.first())?;
        let opts = Options::new(rt, a.get(1))?;
        let usage = opts.enumerated(rt, "usage", "sort search", "sort")?;
        opts.enumerated(rt, "localeMatcher", "lookup", "best fit")?;
        let option = opts.unicode_type(rt, "collation")?;
        let numeric = opts.boolean(rt, "numeric")?;
        let case = opts.choice(rt, "caseFirst", "upper lower false")?;
        let (locale, matched, raw) = requested
            .iter()
            .find_map(|s| {
                Locale::matched(s).map(|(loc, name)| (loc, name.to_owned(), s.clone()))
            })
            .unwrap_or_else(|| {
                let (loc, name) = default_locale(rt);
                (loc, name.clone(), name)
            });
        let mut tag = matched;
        let locale_collations = identity::collations(locale.name());
        let accepted = |k: &&str| usage != "search" && locale_collations.contains(*k);
        let co = identity::keyword(&raw, "co");
        let choice = option
            .as_deref()
            .filter(accepted)
            .or_else(|| co.as_deref().filter(accepted));
        let key = choice.unwrap_or("default");
        let (layers, flags) = tailoring(locale, key, usage);
        let kn = identity::keyword(&raw, "kn")
            .as_deref()
            .and_then(|v| match v {
                "" => Some(true),
                "false" => Some(false),
                _ => None,
            });
        let numeric = numeric.or(kn).unwrap_or(false);
        let ext = identity::keyword(&raw, "kf");
        let kf = ["lower", "upper", "false"]
            .into_iter()
            .find(|s| Some(*s) == ext.as_deref());
        let case_first = case
            .or(kf)
            .unwrap_or(if flags & 2 != 0 { "upper" } else { "false" });
        let mut suffix = String::new();
        if choice.is_some() && choice == co.as_deref() {
            suffix.push_str("-co-");
            suffix.push_str(key)
        }
        if kf == Some(case_first) {
            suffix.push_str("-kf-");
            suffix.push_str(case_first)
        }
        if kn == Some(numeric) {
            suffix.push_str(if numeric { "-kn" } else { "-kn-false" })
        }
        if !suffix.is_empty() {
            tag.push_str("-u");
            tag.push_str(&suffix);
        }
        let sensitivity =
            opts.enumerated(rt, "sensitivity", "base accent case variant", "variant")?;
        let ignore = opts
            .boolean(rt, "ignorePunctuation")?
            .unwrap_or(locale.language() == "th");
        Ok(Self {
            settings: Settings {
                locale,
                tag,
                system: String::new(),
            },
            usage,
            collation: key.into(),
            order: Order {
                sensitivity,
                ignore,
                numeric,
                case_first,
                flags,
                layers,
                #[cfg(test)]
                shifted_test: false,
            },
        })
    }
    fn resolved(&self, rt: &mut JsRuntime) -> Value {
        let id = self.settings.resolved(rt, false);
        rt.set_prop_raw(id, "usage", JsVal::str(self.usage));
        rt.set_prop_raw(id, "sensitivity", JsVal::str(self.order.sensitivity));
        rt.set_prop_raw(id, "ignorePunctuation", JsVal::Bool(self.order.ignore));
        rt.set_prop_raw(id, "collation", JsVal::str(&self.collation));
        rt.set_prop_raw(id, "numeric", JsVal::Bool(self.order.numeric));
        rt.set_prop_raw(id, "caseFirst", JsVal::str(self.order.case_first));
        Ok(JsVal::Object(id))
    }
    fn compare(
        &self,
        rt: &mut JsRuntime,
        a: &crate::value::JsString,
        b: &crate::value::JsString,
    ) -> Value {
        let order = self
            .order
            .compare(a, b)
            .map_err(|s| rt.throw_str(format!("RangeError: {s}")))?;
        Ok(JsVal::Number(order as i32 as f64))
    }
}
fn compare(rt: &mut JsRuntime, t: JsVal, a: &[JsVal]) -> Value {
    let service = instance(rt, &t)?;
    let Service::Collator(collator) = &service.service else {
        return Err(incompatible(rt));
    };
    let x = rt.checked_text(a.first().unwrap_or(&JsVal::Undefined))?;
    let y = rt.checked_text(a.get(1).unwrap_or(&JsVal::Undefined))?;
    collator.compare(rt, &x, &y)
}
pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let p = constructor(rt, intl, "Collator", |rt, _, a| {
        let c = Collator::create(rt, a)?;
        object(rt, "Collator", Service::Collator(c))
    });
    rt.native_getter(p, "compare", "get compare", |rt, t, _| {
        let s = instance(rt, &t)?;
        if !matches!(s.service, Service::Collator(_)) {
            return Err(incompatible(rt));
        }
        let JsVal::Object(id) = t else { unreachable!() };
        let cmp = s.bound.get().unwrap_or_else(|| {
            let f = rt.bind_intl(id, 2, compare);
            s.bound.set(Some(f));
            f
        });
        Ok(JsVal::Object(cmp))
    });
    method(rt, p, "resolvedOptions", 0, |rt, t, _| {
        let s = instance(rt, &t)?;
        if let Service::Collator(c) = &s.service {
            c.resolved(rt)
        } else {
            Err(incompatible(rt))
        }
    });
    let sp = rt.string_proto;
    method(rt, sp, "localeCompare", 1, |rt, t, args| {
        if t.is_nullish() {
            return Err(rt.throw_str("TypeError: invalid string receiver"));
        }
        let x = rt.checked_text(&t)?;
        let y = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
        let c = Collator::create(rt, args.get(1..).unwrap_or_default())?;
        c.compare(rt, &x, &y)
    });
    method(rt, sp, "toLocaleUpperCase", 0, |rt, t, args| {
        casing::convert(rt, t, args, true)
    });
    method(rt, sp, "toLocaleLowerCase", 0, |rt, t, args| {
        casing::convert(rt, t, args, false)
    });
}
