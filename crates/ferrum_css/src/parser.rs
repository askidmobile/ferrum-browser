//! Error-recovering CSS3 Stylesheet, `@media` query, and inline `style="..."` parser.

use crate::selector::{parse_selector_list, ComplexSelector};
use crate::values::{parse_px, UnitContext};

#[derive(Debug, Clone)]
pub struct Declaration {
    pub property: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: Vec<ComplexSelector>,
    pub declarations: Vec<Declaration>,
    pub media_condition: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    pub imports: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct MediaViewport {
    pub width: f32,
    pub height: f32,
    pub dark_mode: bool,
}

impl Default for MediaViewport {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            dark_mode: false,
        }
    }
}

pub fn strip_css_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let ch = input[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                let ch2 = input[i..].chars().next().unwrap();
                out.push(ch2);
                i += ch2.len_utf8();
                continue;
            }
            if bytes[i] == q {
                quote = None;
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn parse_stylesheet(source: &str) -> Stylesheet {
    let clean = strip_css_comments(source);
    let mut sheet = Stylesheet::default();
    parse_rules_into(&clean, None, &mut sheet);
    sheet
}

fn parse_rules_into(src: &str, media: Option<&str>, sheet: &mut Stylesheet) {
    let bytes = src.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        // Skip stray HTML comment delimiters `<!--` / `-->` sometimes found inside old `<style>`
        if src[i..].starts_with("<!--") {
            i += 4;
            continue;
        }
        if src[i..].starts_with("-->") {
            i += 3;
            continue;
        }

        if bytes[i] == b'@' {
            let header_start = i;
            let mut quote: Option<u8> = None;
            while i < bytes.len() {
                if let Some(q) = quote {
                    if bytes[i] == q {
                        quote = None;
                    }
                } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                    quote = Some(bytes[i]);
                } else if bytes[i] == b';' || bytes[i] == b'{' {
                    break;
                }
                i += 1;
            }
            let header = src[header_start..i].trim();
            if i < bytes.len() && bytes[i] == b';' {
                i += 1;
                if let Some(imp) = extract_import_url(header) {
                    sheet.imports.push(imp);
                }
                continue;
            }
            if i < bytes.len() && bytes[i] == b'{' {
                let (block_inner, after_block) = read_balanced_braces(src, i);
                i = after_block;
                let lower_hdr = header.to_ascii_lowercase();
                if let Some(cond) = lower_hdr.strip_prefix("@media") {
                    let cond_trimmed = cond.trim();
                    let combined = match media {
                        Some(prev) => format!("{prev} and {cond_trimmed}"),
                        None => cond_trimmed.to_owned(),
                    };
                    parse_rules_into(block_inner, Some(&combined), sheet);
                } else if lower_hdr.starts_with("@supports") {
                    parse_rules_into(block_inner, media, sheet);
                }
                // `@keyframes`, `@font-face`, `@page` cleanly skipped
                continue;
            }
            break;
        }

        // Regular `selector { declarations }` rule
        let sel_start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            if let Some(q) = quote {
                if bytes[i] == q {
                    quote = None;
                }
            } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                quote = Some(bytes[i]);
            } else if bytes[i] == b'{' {
                break;
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let sel_text = src[sel_start..i].trim();
        let (decl_text, after_block) = read_balanced_braces(src, i);
        i = after_block;

        if let Ok(selectors) = parse_selector_list(sel_text) {
            let declarations = parse_declarations(decl_text);
            if !declarations.is_empty() {
                sheet.rules.push(StyleRule {
                    selectors,
                    declarations,
                    media_condition: media.map(str::to_owned),
                });
            }
        }
    }
}

fn read_balanced_braces(s: &str, open_idx: usize) -> (&str, usize) {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = open_idx;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return (&s[open_idx + 1..i], i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    (&s[open_idx + 1..], bytes.len())
}

fn extract_import_url(header: &str) -> Option<String> {
    let rest = header.get(7..)?.trim();
    if let Some(inner) = rest.strip_prefix("url(") {
        let end = inner.find(')')?;
        Some(
            inner[..end]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_owned(),
        )
    } else if rest.starts_with('"') || rest.starts_with('\'') {
        let q = rest.chars().next()?;
        let end = rest[1..].find(q)?;
        Some(rest[1..1 + end].to_owned())
    } else {
        None
    }
}

pub fn parse_declarations(input: &str) -> Vec<Declaration> {
    let clean = strip_css_comments(input);
    let mut out = Vec::new();
    let bytes = clean.as_bytes();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;

    for i in 0..=bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    quote = Some(b);
                    continue;
                }
                b'(' | b'[' => {
                    depth += 1;
                    continue;
                }
                b')' | b']' => {
                    depth = (depth - 1).max(0);
                    continue;
                }
                b';' if depth == 0 => {}
                _ => continue,
            }
        }

        let item = clean[start..i].trim();
        start = i + 1;
        if item.is_empty() {
            continue;
        }
        if let Some((prop, raw_val)) = item.split_once(':') {
            let prop_trimmed = prop.trim();
            if prop_trimmed.is_empty() {
                continue;
            }
            let property = if prop_trimmed.starts_with("--") {
                prop_trimmed.to_owned() // Custom properties are case-sensitive!
            } else {
                prop_trimmed.to_ascii_lowercase()
            };

            let mut val = raw_val.trim();
            let mut important = false;
            if let Some(idx) = val.rfind('!') {
                if val[idx + 1..].trim().eq_ignore_ascii_case("important") {
                    important = true;
                    val = val[..idx].trim();
                }
            }
            if !val.is_empty() {
                out.push(Declaration {
                    property,
                    value: val.to_owned(),
                    important,
                });
            }
        }
    }

    out
}

pub fn matches_media_query(cond: &str, vp: MediaViewport) -> bool {
    // Handle comma-separated OR branches
    for branch in cond.split(',') {
        if eval_media_branch(branch.trim(), vp) {
            return true;
        }
    }
    false
}

fn is_wrapped_in_single_parens(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return false;
    }
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 && i + 1 < bytes.len() {
                return false;
            }
        }
    }
    depth == 0
}

fn split_media_and_parts(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            _ if depth == 0 && s[i..].starts_with("and") => {
                let before_ok = i == 0
                    || bytes[i - 1].is_ascii_whitespace()
                    || bytes[i - 1] == b')';
                let after_ok = i + 3 == bytes.len()
                    || bytes[i + 3].is_ascii_whitespace()
                    || bytes[i + 3] == b'(';
                if before_ok && after_ok {
                    let seg = s[start..i].trim();
                    if !seg.is_empty() {
                        parts.push(seg);
                    }
                    i += 3;
                    start = i;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn eval_media_branch(branch: &str, vp: MediaViewport) -> bool {
    let lower = branch.to_ascii_lowercase();
    if lower == "print" || lower.starts_with("only print") || lower.starts_with("print ") {
        return false;
    }
    if lower.starts_with("not screen") || lower.starts_with("not all") {
        return false;
    }

    let ctx = UnitContext {
        viewport_w: vp.width,
        viewport_h: vp.height,
        ..Default::default()
    };

    for p in split_media_and_parts(&lower) {
        if p.is_empty() || p == "screen" || p == "all" || p == "only screen" || p == "not print" {
            continue;
        }
        if p == "print" || p == "only print" {
            return false;
        }
        let mut inner = p;
        while is_wrapped_in_single_parens(inner) {
            inner = inner[1..inner.len() - 1].trim();
        }
        if let Some((k, v)) = inner.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            match k {
                "min-width" => {
                    if let Some(px) = parse_px(v, ctx) {
                        if vp.width < px {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
                "max-width" => {
                    if let Some(px) = parse_px(v, ctx) {
                        if vp.width > px {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
                "min-height" => {
                    if let Some(px) = parse_px(v, ctx) {
                        if vp.height < px {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
                "max-height" => {
                    if let Some(px) = parse_px(v, ctx) {
                        if vp.height > px {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
                "prefers-color-scheme" => {
                    if v == "dark" && !vp.dark_mode {
                        return false;
                    }
                    if v == "light" && vp.dark_mode {
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    true
}
