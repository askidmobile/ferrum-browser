//! Canonicalize a Unicode locale identifier without consulting the host's
//! user locale. Preserve explicit variants and sort extension sequences.
pub(super) mod identity;
use super::data::ROOT;
use crate::{JsRuntime, JsVal};
use std::collections::{BTreeMap, BTreeSet, HashSet};

fn alpha(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphabetic())
}
fn language(s: &str) -> bool {
    matches!(s.len(), 2 | 3 | 5..=8) && alpha(s)
}
pub(super) fn script(s: &str) -> bool {
    s.len() == 4 && alpha(s)
}
pub(super) fn region(s: &str) -> bool {
    s.len() == 2 && alpha(s) || s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())
}
fn variant(s: &str) -> bool {
    s.len() >= 5 || s.len() == 4 && s.as_bytes()[0].is_ascii_digit()
}
fn alias(name: &str, value: &str) -> Option<&'static str> {
    ROOT.lookup(&format!("{name}Alias/{value}"))
}
// Remove extension sequences without mistaking the first singleton in
// private use for an independent Unicode extension.
pub(super) fn base(tag: &str) -> &str {
    let mut pos = 0usize;
    for part in tag.split('-') {
        if part.len() == 1 {
            return &tag[..pos.saturating_sub(1)];
        }
        pos += part.len() + 1;
    }
    tag
}
pub(super) fn likely(name: &str) -> Option<&'static str> {
    ROOT.lookup(&format!("likely/{name}"))
}
fn language_id(tags: &[&str]) -> Option<String> {
    let mut tags = tags.iter().copied().peekable();
    let mut lang = tags.next()?;
    if !language(lang) {
        return None;
    }
    let mut sc = tags
        .next_if(|t| script(t))
        .map(|s| format!("{}{}", &s[..1].to_ascii_uppercase(), &s[1..]));
    let mut reg = tags.next_if(|t| region(t)).map(str::to_ascii_uppercase);
    let mut variants = BTreeSet::new();
    for tag in tags {
        if !variant(tag) || !variants.insert(tag) {
            return None;
        }
    }
    if let Some(region) = reg.as_deref()
        && let Some(new) = alias("language", &format!("{lang}-{region}"))
    {
        lang = new;
        reg = None;
    }
    if variants.contains("heploc") {
        variants.remove("hepburn");
    }
    variants.retain(|variant| {
        let Some(new) = alias("language", &format!("{lang}-{variant}"))
            .or_else(|| alias("language", &format!("und-{variant}")))
        else {
            return true;
        };
        let mut parts = new.split('-');
        if let Some(preferred) = parts.next().filter(|p| *p != "und") {
            lang = preferred;
        }
        for piece in parts {
            if region(piece) && reg.is_none() {
                reg = Some(piece.to_owned());
            }
        }
        false
    });
    if let Some(replacement) = alias("language", lang) {
        let mut pieces = replacement.split('-');
        lang = pieces.next()?;
        for piece in pieces {
            if script(piece) && sc.is_none() {
                sc = Some(piece.into())
            }
            if region(piece) && reg.is_none() {
                reg = Some(piece.into())
            }
        }
    }
    let mut output = vec![lang.to_string()];
    if let Some(script) = sc {
        output.push(alias("script", &script).unwrap_or(&script).into());
    }
    if let Some(region) = reg {
        let replacement = alias("territory", &region).unwrap_or(&region);
        let mut chosen = replacement.split_whitespace().next()?;
        if replacement.contains(' ')
            && let Some(full) = likely(&output.join("-")).or_else(|| likely(lang))
            && let Some((_, region)) = full.rsplit_once('-')
            && replacement.split_whitespace().any(|item| item == region)
        {
            chosen = region;
        }
        output.push(chosen.into());
    }
    let mut sorted = BTreeSet::new();
    for v in variants {
        let replacement = alias("variant", v).unwrap_or(v);
        if replacement == "swh" || replacement == "hy" || replacement == "hyw" {
            output[0] = replacement.to_string();
        } else {
            sorted.insert(replacement);
        }
    }
    output.extend(sorted.into_iter().map(str::to_string));
    Some(output.join("-"))
}
fn extension(kind: &str, tags: &[&str]) -> Option<String> {
    if !matches!(kind, "u" | "t") {
        return Some(tags.join("-"));
    }
    let mut parts = Vec::new();
    let mut start = 0;
    let transformed = kind == "t";
    if transformed {
        start = tags
            .iter()
            .position(|t| t.len() == 2 && t.as_bytes()[1].is_ascii_digit())
            .unwrap_or(tags.len());
        if start > 0 {
            parts.push(language_id(&tags[..start])?.to_ascii_lowercase());
        }
    } else {
        let mut attributes = BTreeSet::new();
        while start < tags.len() && tags[start].len() >= 3 {
            attributes.insert(tags[start]);
            start += 1;
        }
        parts.extend(attributes.into_iter().map(str::to_owned));
    }
    let mut values = BTreeMap::new();
    while start < tags.len() {
        let key = tags[start];
        if key.len() != 2
            || if transformed {
                !key.as_bytes()[0].is_ascii_alphabetic() || !key.as_bytes()[1].is_ascii_digit()
            } else {
                !key.as_bytes()[1].is_ascii_alphabetic()
            }
        {
            return None;
        }
        let mut end = start + 1;
        while end < tags.len() && tags[end].len() >= 3 {
            end += 1
        }
        let value = tags[start + 1..end].join("-");
        if transformed && value.is_empty() {
            return None;
        }
        values.entry(key).or_insert(value);
        start = end;
    }
    for (key, value) in values {
        parts.push(key.to_string());
        let value = ROOT
            .lookup(&format!("alias/{key}/{value}"))
            .or_else(|| {
                if matches!(key, "rg" | "sd") {
                    alias("subdivision", &value)?
                        .split_whitespace()
                        .next()
                        .filter(|s| s.len() >= 3)
                } else {
                    None
                }
            })
            .unwrap_or(&value);
        if !value.is_empty() && (transformed || value != "true") {
            parts.push(value.into())
        }
    }
    Some(parts.join("-"))
}
pub(super) fn canonicalize(raw: &str) -> Option<String> {
    if raw.len() > 4096 {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let tags: Vec<_> = lower.split('-').collect();
    if tags
        .iter()
        .any(|s| s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return None;
    }
    let mut pos = tags.iter().position(|s| s.len() == 1).unwrap_or(tags.len());
    let mut result = language_id(&tags[..pos])?;
    let mut extensions = BTreeMap::new();
    let mut private = None;
    while pos < tags.len() {
        let kind = tags[pos];
        if kind == "x" {
            if pos + 1 == tags.len() {
                return None;
            }
            private = Some(tags[pos..].join("-"));
            break;
        }
        let mut end = pos + 1;
        while end < tags.len() && tags[end].len() != 1 {
            end += 1
        }
        if pos + 1 == end || extensions.contains_key(kind) {
            return None;
        }
        extensions.insert(kind, extension(kind, &tags[pos + 1..end])?);
        pos = end;
    }
    for (key, value) in extensions {
        result.push('-');
        result.push_str(key);
        result.push('-');
        result.push_str(&value);
    }
    if let Some(x) = private {
        result.push('-');
        result.push_str(&x)
    }
    Some(result)
}
pub(super) fn requested(rt: &mut JsRuntime, value: Option<&JsVal>) -> Result<Vec<String>, JsVal> {
    let mut names = HashSet::new();
    let mut result = Vec::new();
    let mut append = |rt: &mut JsRuntime, locale: JsVal| -> Result<(), JsVal> {
        if !matches!(locale, JsVal::Str(_) | JsVal::Object(_)) {
            return Err(rt.throw_str("TypeError: invalid locale"));
        }
        let raw = match identity::internal(rt, &locale) {
            Some(s) => s,
            None => rt.checked_text(&locale)?.to_string(),
        };
        let Some(name) = canonicalize(&raw) else {
            return Err(rt.throw_str("RangeError: invalid language tag"));
        };
        if names.insert(name.clone()) {
            result.push(name)
        }
        Ok(())
    };
    match value {
        None | Some(JsVal::Undefined) => {}
        Some(JsVal::Null) => return Err(rt.throw_str("TypeError: invalid locale list")),
        Some(v @ JsVal::Str(_)) => append(rt, v.clone())?,
        Some(v) if identity::internal(rt, v).is_some() => append(rt, v.clone())?,
        Some(v) => {
            let id = match v {
                JsVal::Object(id) => *id,
                _ => rt.box_primitive(v.clone()),
            };
            let v = &JsVal::Object(id);
            let length = rt.get_prop(v, "length")?;
            let n = rt.number_checked(&length)? as usize;
            for i in 0..n {
                if i >= 1_000_000 {
                    return Err(rt.throw_str("RangeError: too many locales"));
                }
                let key = i.to_string();
                if rt.has_property(id, &key)? {
                    let entry = rt.get_prop(v, &key)?;
                    append(rt, entry)?;
                }
            }
        }
    }
    Ok(result)
}
