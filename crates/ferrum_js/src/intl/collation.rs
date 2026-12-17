//! String collation and locale-aware casing. UCA 18 + CLDR 49.
//! Separate per-language tailoring from the default Unicode element table.
mod casing;
mod keys;
mod table;
use super::*;
use keys::Order;
use locales::identity;
use std::cell::RefCell;
use table::Layer;

struct DefaultCollatorCache {
    languages: Vec<String>,
    collator: Collator,
}

thread_local! {
    static DEFAULT_COLLATOR: RefCell<Option<DefaultCollatorCache>> = const { RefCell::new(None) };
}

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
    fn compare_default(
        rt: &mut JsRuntime,
        a: &crate::value::JsString,
        b: &crate::value::JsString,
    ) -> Value {
        let order = DEFAULT_COLLATOR.with(|slot| -> Result<Result<std::cmp::Ordering, &'static str>, JsVal> {
            if let Some(entry) = slot.borrow().as_ref()
                && entry.languages.as_slice() == rt.languages.as_slice()
            {
                return Ok(entry.collator.order.compare(a, b));
            }
            let collator = Collator::create(rt, &[])?;
            let order = collator.order.compare(a, b);
            *slot.borrow_mut() = Some(DefaultCollatorCache {
                languages: rt.languages.clone(),
                collator,
            });
            Ok(order)
        })?;
        let ord = order.map_err(|s| rt.throw_str(format!("RangeError: {s}")))?;
        Ok(JsVal::Number(ord as i32 as f64))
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
        let use_default = args.get(1).is_none_or(|v| matches!(v, JsVal::Undefined))
            && args.get(2).is_none_or(|v| matches!(v, JsVal::Undefined));
        if use_default {
            Collator::compare_default(rt, &x, &y)
        } else {
            let c = Collator::create(rt, args.get(1..).unwrap_or_default())?;
            c.compare(rt, &x, &y)
        }
    });
    method(rt, sp, "toLocaleUpperCase", 0, |rt, t, args| {
        casing::convert(rt, t, args, true)
    });
    method(rt, sp, "toLocaleLowerCase", 0, |rt, t, args| {
        casing::convert(rt, t, args, false)
    });
}

#[cfg(test)]
mod tests {
    use crate::JsRuntime;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};
    use std::time::Instant;

    fn test_runtime() -> JsRuntime {
        JsRuntime::new(
            parse_html("<body></body>"),
            Url::parse("https://collation.example/").unwrap(),
            HttpClient::new(),
        )
    }

    fn eval_str(rt: &mut JsRuntime, code: &str) -> String {
        let val = rt
            .eval_script(code)
            .unwrap_or_else(|e| panic!("JS error: {e}\ncode: {code}"));
        rt.val_to_string(&val)
    }

    #[test]
    fn default_locale_compare_matches_collator_and_tracks_locale_changes() {
        let mut rt = test_runtime();
        let corpus_check = r#"
            (function() {
                const col = new Intl.Collator();
                const samples = [
                    "", "a", "A", "b", "z", "ä", "ö", "å", "é", "e\u0301",
                    "ё", "е\u0308", "a2", "a10", "-a", "/css/a.html", "/css/b.html",
                    "undefined", "\uD800", "\uD800a", "Ω", "α"
                ];
                for (let i = 0; i < samples.length; i++) {
                    for (let j = 0; j < samples.length; j++) {
                        const a = samples[i];
                        const b = samples[j];
                        const want = col.compare(a, b);
                        if (a.localeCompare(b) !== want) return "mismatch1:" + i + ":" + j;
                        if (a.localeCompare(b, undefined) !== want) return "mismatch2:" + i + ":" + j;
                        if (a.localeCompare(b, undefined, undefined) !== want) return "mismatch3:" + i + ":" + j;
                    }
                }
                return "ok";
            })()
        "#;

        for langs in [
            vec!["en-US".into(), "en".into()],
            vec!["sv-SE".into(), "sv".into()],
            vec!["de-DE".into(), "de".into()],
            vec!["ru-RU".into(), "ru".into()],
            vec!["th-TH".into(), "th".into()],
            vec!["en-US".into()],
        ] {
            rt.set_languages(langs.clone());
            assert_eq!(eval_str(&mut rt, corpus_check), "ok", "langs={langs:?}");
        }

        // Verify cache invalidates cleanly across locales with distinct collation rules.
        rt.set_languages(vec!["en-US".into()]);
        assert_eq!(eval_str(&mut rt, "'ä'.localeCompare('z')"), "-1");
        assert_eq!(eval_str(&mut rt, "'-a'.localeCompare('a')"), "-1");

        rt.set_languages(vec!["sv-SE".into()]);
        assert_eq!(eval_str(&mut rt, "'ä'.localeCompare('z')"), "1");

        rt.set_languages(vec!["th-TH".into()]);
        assert_eq!(eval_str(&mut rt, "'-a'.localeCompare('a')"), "0");

        // Non-default locales/options, coercion order, and error checks remain strict.
        rt.set_languages(vec!["en-US".into()]);
        assert_eq!(
            eval_str(
                &mut rt,
                r#"
                const log = [];
                const r = String.prototype.localeCompare.call(
                    { toString() { log.push("this"); return "a"; } },
                    { toString() { log.push("that"); return "b"; } }
                );
                const errs = [];
                for (const fn of [
                    () => String.prototype.localeCompare.call(null, "a"),
                    () => String.prototype.localeCompare.call(undefined, "a"),
                    () => String.prototype.localeCompare.call(Symbol(), "a"),
                    () => "a".localeCompare(Symbol()),
                    () => "a".localeCompare("b", null),
                    () => "a".localeCompare("b", undefined, null),
                    () => "a".localeCompare("b", "bad--tag"),
                    () => "a".localeCompare("b", undefined, { sensitivity: "bogus" })
                ]) {
                    try { fn(); errs.push("none"); } catch (e) { errs.push(e.name); }
                }
                [
                    r,
                    log.join(","),
                    "undefined".localeCompare(),
                    "ä".localeCompare("z", "sv"),
                    "a2".localeCompare("a10", undefined, { numeric: true }),
                    "a".localeCompare("A", undefined, { sensitivity: "base" }),
                    errs.join(",")
                ].join("|")
                "#
            ),
            "-1|this,that|0|1|-1|0|TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,RangeError,RangeError"
        );
    }

    #[test]
    fn default_locale_compare_handles_50k_comparisons_quickly() {
        let mut rt = test_runtime();
        let start = Instant::now();
        let out = eval_str(
            &mut rt,
            r#"
            const paths = [];
            for (let i = 0; i < 4000; i++) {
                paths.push("/css/css-grid/sub-" + (i % 97) + "/test-" + ((i * 7919) % 4000) + ".html");
            }
            let comparisons = 0;
            paths.sort((a, b) => {
                comparisons++;
                return a.localeCompare(b);
            });
            let extra = 0;
            const target = 55000;
            for (let i = 0; comparisons + extra < target; i++) {
                const idx = i % (paths.length - 1);
                if (paths[idx].localeCompare(paths[idx + 1]) > 0) {
                    throw new Error("unsorted at " + idx);
                }
                extra++;
            }
            const col = new Intl.Collator();
            let sortedOk = true;
            for (let i = 0; i < paths.length - 1; i++) {
                if (col.compare(paths[i], paths[i + 1]) > 0) {
                    sortedOk = false;
                    break;
                }
            }
            [sortedOk, comparisons + extra >= 50000].join("|")
            "#,
        );
        let elapsed = start.elapsed();
        assert_eq!(out, "true|true", "elapsed={elapsed:?}");
        assert!(
            elapsed.as_secs() < 30,
            "50k+ default localeCompare calls took too long: {elapsed:?}"
        );
    }
}
