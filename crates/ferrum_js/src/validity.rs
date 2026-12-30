//! HTML constraint validation. The same computation drives the live
//! ValidityState object, checkValidity and interactive submission.
use crate::forms::{control_kind, disabled, options, owner, selected, value};
use crate::regexp::CompiledRegex;
use crate::value::{JsVal, ObjectKind};
use crate::vm::JsRuntime;
use ferrum_html::{Document, NodeId};

const KEYS: [&str; 10] = [
    "valueMissing",
    "typeMismatch",
    "patternMismatch",
    "tooLong",
    "tooShort",
    "rangeUnderflow",
    "rangeOverflow",
    "stepMismatch",
    "badInput",
    "customError",
];
struct State<'a> {
    flags: [bool; 10],
    message: &'a str,
    candidate: bool,
}
impl State<'_> {
    fn valid(&self) -> bool {
        !self.flags.iter().any(|v| *v)
    }
    fn text(&self) -> &str {
        if !self.candidate {
            return "";
        }
        if !self.message.is_empty() {
            return self.message;
        }
        match self.flags.iter().position(|&v| v) {
            Some(0) => "Заполните это поле.",
            Some(1) => "Проверьте формат введённого значения.",
            Some(2) => "Введите значение в указанном формате.",
            Some(3) => "Сократите текст.",
            Some(4) => "Введите более длинный текст.",
            Some(5) => "Значение меньше допустимого.",
            Some(6) => "Значение больше допустимого.",
            Some(7) => "Выберите допустимое значение.",
            Some(8) => "Введите число.",
            _ => "",
        }
    }
}

fn email_ok(s: &str) -> bool {
    let Some((local, domain)) = s.trim().split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_{}|~-`".contains(c))
        && domain.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn radio_missing(doc: &Document, id: NodeId) -> bool {
    let el = doc.as_element(id).unwrap();
    let Some(name) = el.get_attr("name").filter(|n| !n.is_empty()) else {
        return el.get_attr("required").is_some() && !el.checked;
    };
    let form = owner(doc, id);
    let root = doc.ancestors(id).last().copied().unwrap_or(id);
    let mut required = false;
    for other in doc.descendants(root) {
        if let Some(e) = doc.as_element(other)
            && e.tag_name == "input"
            && e.get_attr("type")
                .is_some_and(|v| v.eq_ignore_ascii_case("radio"))
            && e.get_attr("name") == Some(name)
            && owner(doc, other) == form
        {
            if e.checked {
                return false;
            }
            required |= e.get_attr("required").is_some();
        }
    }
    required
}
fn state(doc: &Document, id: NodeId) -> Option<State<'_>> {
    let e = doc.as_element(id)?;
    if !matches!(
        e.tag_name.as_str(),
        "input" | "button" | "textarea" | "select" | "fieldset" | "output"
    ) {
        return None;
    }
    let kind = control_kind(e);
    let has = |name| e.get_attr(name).is_some();
    let candidate = !disabled(doc, id)
        && !matches!(
            kind.as_str(),
            "hidden" | "button" | "reset" | "fieldset" | "output"
        )
        && !(has("readonly")
            && !matches!(
                kind.as_str(),
                "select" | "checkbox" | "radio" | "submit" | "image" | "file" | "range" | "color"
            ))
        && !doc
            .ancestors(id)
            .iter()
            .any(|&p| doc.as_element(p).is_some_and(|a| a.tag_name == "datalist"));
    let text = value(doc, id);
    let required = has("required");
    let textual = matches!(
        kind.as_str(),
        "" | "text" | "password" | "search" | "tel" | "url" | "email"
    );
    let mut flags = [false; 10];
    flags[0] = match kind.as_str() {
        "checkbox" => required && !e.checked,
        "radio" => radio_missing(doc, id),
        "select" if required => {
            let chosen = selected(doc, id);
            chosen.is_empty()
                || (!has("multiple")
                    && e.get_attr("size")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        <= 1
                    && text.is_empty()
                    && options(doc, id).first() == chosen.first()
                    && doc.nodes[chosen[0].0].parent == Some(id))
        }
        "submit" | "image" | "button" | "reset" | "hidden" | "color" | "range" => false,
        _ => required && text.is_empty(),
    };
    if matches!(
        kind.as_str(),
        "number" | "date" | "time" | "datetime-local" | "month" | "week"
    ) && e.bad_input
    {
        flags[8] = true;
    }
    if !text.is_empty() {
        let multiple = has("multiple") && kind == "email";
        flags[1] = match kind.as_str() {
            "email" => {
                if multiple {
                    !text.split(',').all(email_ok)
                } else {
                    !email_ok(&text)
                }
            }
            "url" => ferrum_net::Url::parse(text.trim()).is_err(),
            _ => false,
        };
        if textual
            && let Some(pattern) = e.get_attr("pattern")
            && let Ok(re) = CompiledRegex::compile(&format!("^(?:{pattern})$"), "v")
        {
            flags[2] = if multiple {
                text.split(',').any(|s| re.exec(s.trim(), 0).is_none())
            } else {
                re.exec(&text, 0).is_none()
            };
        }
        if e.user_edited && (textual || kind == "textarea") {
            let len = crate::value::JsString::utf16_len_str(&text);
            let limit = |name| e.get_attr(name).and_then(|s| s.parse::<usize>().ok());
            flags[3] = limit("maxlength").is_some_and(|n| len > n);
            flags[4] = limit("minlength").is_some_and(|n| len < n);
        }
        if kind == "range" {
            let numeric = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite());
            let attr = |name| e.get_attr(name).and_then(numeric);
            if let Some(n) = numeric(&text) {
                let min = attr("min");
                flags[5] = min.is_some_and(|m| n < m);
                flags[6] = attr("max").is_some_and(|m| n > m);
                if !e
                    .get_attr("step")
                    .is_some_and(|s| s.eq_ignore_ascii_case("any"))
                {
                    let step = attr("step").filter(|n| *n > 0.).unwrap_or(1.);
                    let raw_base = min.or_else(|| attr("value")).unwrap_or(0.);
                    let base = ferrum_html::RangeSpec::normalized_step_base(n, raw_base, step);
                    let units = (n - base) / step;
                    flags[7] = units.is_finite() && (units - units.round()).abs() > 1e-8;
                }
            } else {
                flags[8] = true;
            }
        } else if matches!(
            kind.as_str(),
            "number" | "date" | "time" | "datetime-local" | "month" | "week"
        ) {
            if let Some(n) = e.parse_numeric_value(&text) {
                if let Some((min, max)) = e.numeric_bounds() {
                    if kind == "time" && min > max {
                        // `<input type=time>` has a periodic 24-hour domain:
                        // min later than max wraps through midnight, and
                        // Chrome reports both range flags for values outside
                        // the wrapped interval.
                        let outside = !(n >= min || n <= max);
                        flags[5] = outside;
                        flags[6] = outside;
                    } else {
                        flags[5] = n < min;
                        flags[6] = n > max;
                    }
                }
                flags[7] = e.numeric_step_mismatch(n);
            } else {
                flags[1] = true;
            }
        }
    }
    flags[9] = !e.custom_validity.is_empty();
    Some(State {
        flags,
        message: &e.custom_validity,
        candidate,
    })
}
pub fn is_valid(doc: &Document, id: NodeId) -> bool {
    state(doc, id).is_none_or(|v| !v.candidate || v.valid())
}
pub fn get(rt: &mut JsRuntime, id: NodeId, key: &str) -> Option<JsVal> {
    match key {
        "willValidate" => Some(JsVal::Bool(state(&rt.doc, id)?.candidate)),
        "validationMessage" => Some(JsVal::str(state(&rt.doc, id)?.text())),
        "validity" => {
            let el = rt.doc.as_element(id)?;
            if !matches!(
                el.tag_name.as_str(),
                "input" | "button" | "textarea" | "select" | "fieldset" | "output"
            ) {
                return None;
            }
            if let Some(&o) = rt.dom_collections.get(&(id, "validity")) {
                return Some(JsVal::Object(o));
            }
            let obj = rt.alloc_obj(
                Some(rt.dom_interfaces["ValidityState"]),
                ObjectKind::ValidityState(id),
            );
            rt.dom_collections.insert((id, "validity"), obj);
            Some(JsVal::Object(obj))
        }
        _ => None,
    }
}
pub fn property(doc: &Document, id: NodeId, key: &str) -> Option<JsVal> {
    let value = if key == "valid" {
        state(doc, id)?.valid()
    } else {
        let i = KEYS.iter().position(|&k| k == key)?;
        state(doc, id)?.flags[i]
    };
    Some(JsVal::Bool(value))
}
