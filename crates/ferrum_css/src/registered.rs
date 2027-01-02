//! Registered custom properties (`@property` and `CSS.registerProperty`).
//!
//! Registration supplies syntax validation, inheritance and an initial value
//! for a custom property. The syntax subset mirrors what the engine can
//! honestly validate and compute: `<length>`, `<length-percentage>`,
//! `<percentage>`, `<number>`, `<integer>`, `<color>`, `<angle>`, `<time>`,
//! `<resolution>`, `<frequency>`, `<url>`, `<image>`, `<string>`,
//! `<custom-ident>`, literal idents and `*`, with `|` alternatives and `+`/`#`
//! multipliers.

use crate::values::{CssColor, LengthVal, UnitContext};

pub const SUPPORTED_SYNTAX_TYPES: &[&str] = &[
    "length",
    "length-percentage",
    "percentage",
    "number",
    "integer",
    "color",
    "angle",
    "time",
    "resolution",
    "frequency",
    "url",
    "image",
    "string",
    "custom-ident",
];

pub fn valid_custom_property_name(name: &str) -> bool {
    if !name.starts_with("--") {
        return false;
    }
    !name.bytes().any(|b| {
        b.is_ascii_whitespace()
            || b < 0x20
            || b == 0x7f
            || matches!(
                b,
                b':' | b';' | b'{' | b'}' | b'(' | b')' | b'[' | b']' | b'"' | b'\'' | b'\\' | b','
            )
    })
}

fn valid_literal_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '-' || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// Validates a `syntax` descriptor value (already unquoted).
pub fn canonical_syntax(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s == "*" {
        return Some("*".to_owned());
    }
    for group in s.split(',') {
        let mut group_ok = false;
        for alt in group.split('|') {
            let alt = alt.trim();
            if alt.is_empty() {
                return None;
            }
            let base = alt
                .strip_suffix('+')
                .or_else(|| alt.strip_suffix('#'))
                .unwrap_or(alt)
                .trim();
            if base.is_empty() {
                return None;
            }
            let ok = if let Some(inner) = base.strip_prefix('<').and_then(|b| b.strip_suffix('>')) {
                SUPPORTED_SYNTAX_TYPES.contains(&inner)
            } else {
                valid_literal_ident(base)
            };
            if !ok {
                return None;
            }
            group_ok = true;
        }
        if !group_ok {
            return None;
        }
    }
    Some(s.to_owned())
}

/// Returns `false` when a non-universal registration `initial-value` contains
/// computationally dependent units (`em`, `rem`, viewport, container) or
/// substitution functions (`var(`, `env(`).
pub fn is_computationally_independent(syntax: &str, raw: &str) -> bool {
    if syntax.trim() == "*" {
        return true;
    }
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // Skip CSS string literals so `<string>` values like `"10em"` remain valid.
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Skip CSS comments.
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Reject relative dimension tokens (including signed values like `-1em`
        // or `+.5rem`) before scanning identifiers so a leading `-` does not
        // swallow the entire dimension token.
        let sign_len = usize::from(matches!(b, b'+' | b'-'));
        let starts_number = bytes.get(i + sign_len).is_some_and(|&c| {
            c.is_ascii_digit()
                || (c == b'.' && bytes.get(i + sign_len + 1).is_some_and(u8::is_ascii_digit))
        });
        if starts_number {
            i += sign_len;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if bytes.get(i) == Some(&b'.') {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if matches!(bytes.get(i), Some(b'e' | b'E')) {
                let mut exp = i + 1;
                if matches!(bytes.get(exp), Some(b'+' | b'-')) {
                    exp += 1;
                }
                if bytes.get(exp).is_some_and(u8::is_ascii_digit) {
                    i = exp;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            if bytes.get(i).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_' || *c == b'-') {
                let ustart = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                let unit = raw[ustart..i].to_ascii_lowercase();
                if matches!(
                    unit.as_str(),
                    "em" | "rem"
                        | "ex"
                        | "rex"
                        | "ch"
                        | "rch"
                        | "cap"
                        | "rcap"
                        | "ic"
                        | "ric"
                        | "lh"
                        | "rlh"
                        | "vw"
                        | "vh"
                        | "vi"
                        | "vb"
                        | "vmin"
                        | "vmax"
                        | "svw"
                        | "svh"
                        | "svi"
                        | "svb"
                        | "svmin"
                        | "svmax"
                        | "lvw"
                        | "lvh"
                        | "lvi"
                        | "lvb"
                        | "lvmin"
                        | "lvmax"
                        | "dvw"
                        | "dvh"
                        | "dvi"
                        | "dvb"
                        | "dvmin"
                        | "dvmax"
                        | "cqw"
                        | "cqh"
                        | "cqi"
                        | "cqb"
                        | "cqmin"
                        | "cqmax"
                ) {
                    return false;
                }
            }
            continue;
        }
        // Reject var(...) and env(...) function calls.
        if b.is_ascii_alphabetic() || b == b'_' || b == b'-' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            if bytes.get(i) == Some(&b'(') {
                let name = &raw[start..i];
                if name.eq_ignore_ascii_case("var") || name.eq_ignore_ascii_case("env") {
                    return false;
                }
            }
            continue;
        }
        i += 1;
    }
    true
}

/// Computes the canonical value for a registered property, or `None` when
/// `raw` does not match `syntax`.
pub fn compute_value(syntax: &str, raw: &str, ctx: UnitContext) -> Option<String> {
    let syntax = syntax.trim();
    let raw = raw.trim();
    if syntax == "*" {
        return Some(raw.to_owned());
    }
    for group in syntax.split(',') {
        for alt in group.split('|') {
            let alt = alt.trim();
            if alt.is_empty() {
                continue;
            }
            let (base, sep) = if let Some(b) = alt.strip_suffix('+') {
                (b.trim(), Some(' '))
            } else if let Some(b) = alt.strip_suffix('#') {
                (b.trim(), Some(','))
            } else {
                (alt, None)
            };
            if let Some(sep) = sep {
                let parts: Vec<&str> = if sep == ',' {
                    crate::values::split_top_level_commas(raw)
                } else {
                    crate::values::split_top_level_spaces(raw)
                };
                if parts.is_empty() {
                    continue;
                }
                let mut out = Vec::with_capacity(parts.len());
                let mut ok = true;
                for part in parts {
                    match compute_atom(base, part, ctx) {
                        Some(v) => out.push(v),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    return Some(out.join(if sep == ',' { ", " } else { " " }));
                }
            } else if let Some(v) = compute_atom(base, raw, ctx) {
                return Some(v);
            }
        }
    }
    None
}

fn compute_atom(atom: &str, raw: &str, ctx: UnitContext) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    let atom = atom.trim();
    if let Some(ty) = atom.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        return match ty {
            "length" => match crate::values::parse_length(v, ctx)? {
                LengthVal::Px(n) => Some(format_px(n)),
                LengthVal::Ch { fallback, .. } => Some(format_px(fallback)),
                _ => None,
            },
            "percentage" => {
                let n = v.strip_suffix('%')?.trim().parse::<f64>().ok()?;
                n.is_finite().then(|| format!("{}%", format_number(n)))
            }
            "length-percentage" => match crate::values::parse_length(v, ctx)? {
                LengthVal::Px(n) => Some(format_px(n)),
                LengthVal::Ch { fallback, .. } => Some(format_px(fallback)),
                LengthVal::Percent(p) => Some(format!("{}%", format_number(p as f64))),
                _ => None,
            },
            "number" => {
                let n = v.parse::<f64>().ok()?;
                n.is_finite().then(|| format_number(n))
            }
            "integer" => {
                let text = v.strip_prefix('+').unwrap_or(v);
                let n = text.parse::<i64>().ok()?;
                Some(n.to_string())
            }
            "color" => {
                if v.eq_ignore_ascii_case("currentcolor") {
                    Some("currentcolor".to_owned())
                } else {
                    let c = crate::values::parse_color(v, CssColor::BLACK)?;
                    Some(color_text(c))
                }
            }
            "angle" => {
                let deg = parse_angle(v)?;
                Some(format!("{}deg", format_number(deg)))
            }
            "time" => {
                let s = parse_time(v)?;
                Some(format!("{}s", format_number(s)))
            }
            "frequency" => {
                let hz = parse_frequency(v)?;
                Some(format!("{}hz", format_number(hz)))
            }
            "resolution" => {
                let dppx = parse_resolution(v)?;
                Some(format!("{}dppx", format_number(dppx)))
            }
            "url" => {
                let url = extract_url(v)?;
                Some(format_url(&url))
            }
            "image" => {
                if v.eq_ignore_ascii_case("none") {
                    Some("none".to_owned())
                } else if let Some(url) = extract_url(v) {
                    Some(format_url(&url))
                } else if v.contains("gradient(") || v.eq_ignore_ascii_case("url") {
                    Some(v.to_owned())
                } else {
                    None
                }
            }
            "string" => {
                let (s, rest) = crate::values::css_string(v)?;
                rest.trim().is_empty().then(|| format_string(&s))
            }
            "custom-ident" => valid_literal_ident(v).then(|| v.to_owned()),
            _ => None,
        };
    }
    v.eq_ignore_ascii_case(atom).then(|| atom.to_owned())
}

pub fn format_number(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".to_owned();
    }
    let r = (v * 1_000_000.0).round() / 1_000_000.0;
    if r == 0.0 {
        return "0".to_owned();
    }
    if r.fract() == 0.0 && r.abs() < 1e15 {
        return format!("{}", r as i64);
    }
    format!("{r}")
}

pub fn format_px(n: f32) -> String {
    format!("{}px", format_number(n as f64))
}

pub fn color_text(c: CssColor) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let alpha = ((c.a as f32 * 1000.0 / 255.0).round() / 1000.0) as f64;
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, format_number(alpha))
    }
}

fn parse_unit_value(raw: &str, units: &[(&str, f64)]) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.parse::<f64>().ok() == Some(0.0) {
        return Some(0.0);
    }
    for &(suffix, factor) in units {
        if let Some(num) = s.strip_suffix(suffix) {
            let v = num.trim().parse::<f64>().ok()?;
            let out = v * factor;
            return out.is_finite().then_some(out);
        }
    }
    None
}

fn parse_angle(raw: &str) -> Option<f64> {
    parse_unit_value(
        raw,
        &[("deg", 1.0), ("grad", 0.9), ("rad", 180.0 / std::f64::consts::PI), ("turn", 360.0)],
    )
}

fn parse_time(raw: &str) -> Option<f64> {
    parse_unit_value(raw, &[("ms", 0.001), ("s", 1.0)])
}

fn parse_frequency(raw: &str) -> Option<f64> {
    parse_unit_value(raw, &[("khz", 1000.0), ("hz", 1.0)])
}

fn parse_resolution(raw: &str) -> Option<f64> {
    parse_unit_value(
        raw,
        &[
            ("dppx", 1.0),
            ("dpi", 1.0 / 96.0),
            ("dpcm", 2.54 / 96.0),
        ],
    )
}

pub fn extract_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !s.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url(")) {
        return None;
    }
    let inner = s[4..].strip_suffix(')')?.trim();
    let value = if inner.starts_with('"') || inner.starts_with('\'') {
        let (v, rest) = crate::values::css_string(inner)?;
        if !rest.trim().is_empty() {
            return None;
        }
        v
    } else {
        inner.to_owned()
    };
    Some(value)
}

pub fn format_url(url: &str) -> String {
    let escaped = url.replace('\\', "\\\\").replace('"', "\\\"");
    format!("url(\"{escaped}\")")
}

pub fn format_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\a "),
            '\r' => out.push_str("\\d "),
            '\x0c' => out.push_str("\\c "),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_validation_and_computation() {
        assert_eq!(canonical_syntax("<length>").as_deref(), Some("<length>"));
        assert_eq!(canonical_syntax("*").as_deref(), Some("*"));
        assert!(canonical_syntax("<bogus>").is_none());
        assert!(canonical_syntax("").is_none());
        let ctx = UnitContext::default();
        assert_eq!(compute_value("<length>", "2em", ctx).as_deref(), Some("32px"));
        assert_eq!(compute_value("<length>", "5%", ctx), None);
        assert_eq!(
            compute_value("<length-percentage>", "12.5%", ctx).as_deref(),
            Some("12.5%")
        );
        assert_eq!(compute_value("<number>", "2.5", ctx).as_deref(), Some("2.5"));
        assert_eq!(compute_value("<percentage>", "2", ctx), None);
        assert_eq!(
            compute_value("<color>", "red", ctx).as_deref(),
            Some("rgb(255, 0, 0)")
        );
        assert_eq!(compute_value("<length>", "bogus", ctx), None);
        assert_eq!(compute_value("*", "anything here", ctx).as_deref(), Some("anything here"));
        assert_eq!(
            compute_value("<string>", r#""Hello""#, ctx).as_deref(),
            Some(r#""Hello""#)
        );
        assert_eq!(
            compute_value("<string>", r#""a\"b""#, ctx).as_deref(),
            Some(r#""a\"b""#)
        );
    }
}
