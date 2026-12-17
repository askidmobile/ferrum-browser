//! Context-sensitive locale mappings from Unicode SpecialCasing.txt.
use super::*;
use ferrum_net::unicode::combining_class;

fn special(text: &str, lang: &str, upper: bool) -> String {
    let turkic = matches!(lang, "tr" | "az");
    let lt = lang == "lt";
    if !lt && !turkic {
        return if upper {
            text.to_uppercase()
        } else {
            text.to_lowercase()
        };
    }
    let mut s = String::new();
    let mut last = None;
    for (i, c) in text.char_indices() {
        let following = || {
            text[i + c.len_utf8()..]
                .chars()
                .find(|&c| matches!(combining_class(c), 0 | 230))
        };
        match c {
            'i' if upper && turkic => s.push('İ'),
            'İ' if !upper && turkic => s.push('i'),
            'I' if !upper && turkic && following() != Some('\u{307}') => s.push('ı'),
            '\u{307}' if !upper && turkic && last == Some('I') => {}
            '\u{307}' if upper && lt && last.is_some_and(crate::regexp::soft_dotted) => {}
            'I' | 'J' | 'Į'
                if !upper && lt && following().is_some_and(|c| combining_class(c) == 230) =>
            {
                s.push(c);
                s.push('\u{307}')
            }
            'Ì' if !upper && lt => s.push_str("i\u{307}\u{300}"),
            'Í' if !upper && lt => s.push_str("i\u{307}\u{301}"),
            'Ĩ' if !upper && lt => s.push_str("i\u{307}\u{303}"),
            _ => s.push(c),
        }
        if matches!(combining_class(c), 0 | 230) {
            last = Some(c)
        }
    }
    if upper {
        s.to_uppercase()
    } else {
        s.to_lowercase()
    }
}
pub(super) fn convert(rt: &mut JsRuntime, t: JsVal, a: &[JsVal], upper: bool) -> Value {
    if t.is_nullish() {
        return Err(rt.throw_str("TypeError: invalid string receiver"));
    }
    let s = rt.checked_text(&t)?;
    let locales = locales::requested(rt, a.first())?;
    let default_lang = rt
        .default_locale()
        .split(['-', '_'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_ascii_lowercase();
    let lang = locales
        .first()
        .and_then(|tag| tag.split('-').next())
        .unwrap_or(&default_lang);
    s.transform(|part| Ok(special(part, lang, upper)))
        .map(JsVal::Str)
        .map_err(|e| rt.throw_str(format!("RangeError: {e}")))
}
