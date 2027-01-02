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
    pub containers: Vec<std::sync::Arc<crate::container::Query>>,
    pub(crate) layer: Option<usize>,
    pub(crate) scope_limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub(crate) struct ScopeLimit {
    pub outer: Option<usize>,
    pub roots: Vec<ComplexSelector>,
    pub stops: Vec<ComplexSelector>,
}

/// Layer names are relative to their enclosing layer. Unnamed blocks each
/// have distinct identity, including when they contain other named layers.
#[derive(Debug, Clone)]
pub(crate) struct Layer {
    pub parent: Option<usize>,
    pub names: Vec<String>,
    pub media: Option<String>,
}

/// A valid `@property` rule. Invalid rules (missing descriptors, bad syntax or
/// initial value) are dropped at parse time like Chrome does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyRule {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial_value: Option<String>,
    pub css_text: String,
    pub media: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFace {
    /// Inclusive range in tenths of a percent, e.g. 625 = 62.5%.
    pub widths: (u16, u16),
    pub family: String,
    pub sources: Vec<String>,
    pub weight: (u16, u16),
    pub italic: bool,
    pub ranges: Vec<(u32, u32)>,
    pub media: Option<String>,
}

impl FontFace {
    fn parse(block: &str, media: Option<&str>) -> Option<Self> {
        let mut face = Self {
            widths: (1000, 1000),
            family: String::new(),
            sources: Vec::new(),
            weight: (400, 400),
            italic: false,
            ranges: Vec::new(),
            media: media.map(str::to_owned),
        };
        for d in parse_declarations_in(block, true) {
            let value = d.value.trim();
            match d.property.as_str() {
                "font-family" => face.family = value.trim_matches(['"', '\'']).to_owned(),
                "font-stretch" | "font-width" => {
                    let mut words = value.split_ascii_whitespace();
                    if let Some(a) = words.next().and_then(crate::FontFeatures::parse_width) {
                        let b = match words.next() {
                            None => a,
                            Some(v) => match crate::FontFeatures::parse_width(v) {
                                Some(n) => n,
                                None => continue,
                            },
                        };
                        if words.next().is_none() {
                            face.widths = (a.min(b), a.max(b));
                        }
                    }
                }
                "src" => {
                    let sources: Vec<_> = crate::values::split_top_level_commas(value)
                        .into_iter().filter_map(extract_css_url_local).take(8).collect();
                    if !sources.is_empty() {face.sources = sources;}
                }
                "font-style" => {
                    face.italic = value.split_ascii_whitespace().next().is_some_and(|v| {
                        v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("oblique")
                    });
                }
                "font-weight" => {
                    let mut values = value.split_ascii_whitespace().filter_map(|v| {
                        match v.to_ascii_lowercase().as_str() {
                            "normal" => Some(400),
                            "bold" => Some(700),
                            _ => v.parse::<u16>().ok().filter(|n| (1..=1000).contains(n)),
                        }
                    });
                    if let Some(a) = values.next() {
                        let b = values.next().unwrap_or(a);
                        face.weight = (a.min(b), a.max(b));
                    }
                }
                "unicode-range" => {
                    face.ranges = value.split(',').filter_map(|v| {
                        let v = v.trim().strip_prefix(['u', 'U'])?.strip_prefix('+')?;
                        let (a,b) = v.split_once('-').unwrap_or((v,v));
                        if a.len()>6 || b.len()>6 {return None;}
                        let lo = u32::from_str_radix(&a.replace('?', "0"),16).ok()?;
                        let hi = u32::from_str_radix(&b.replace('?', "F"),16).ok()?.min(0x10ffff);
                        (lo<=hi).then_some((lo,hi))
                    }).take(512).collect();
                }
                _ => {}
            }
        }
        (!face.family.is_empty() && !face.sources.is_empty()).then_some(face)
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;

    #[test]
    fn width_ranges_are_valid_only_as_font_face_descriptors() {
        for property in ["font-stretch", "font-width"] {
            let value = format!("{property}: 75% 125%");
            let face = FontFace::parse(&format!("font-family: Test; src:url(test.woff2); {value}"), None).unwrap();
            assert_eq!(face.widths, (750, 1250));
            assert!(parse_declarations(&value).is_empty());
            for bad in ["30% broken", "40% 50% 60%", "-1% 50%"] {
                let face = FontFace::parse(&format!("font-family: Test; src:url(test.woff2); {property}:{bad}"), None).unwrap();
                assert_eq!(face.widths, (1000, 1000));
            }
        }
    }
    #[test]
    fn malformed_url_does_not_trigger_font_requests() {
        let sheet = parse_stylesheet(r#"
            @font-face {font-family:Icons;src:url(path("bad.woff", "fallback")) format("woff"),
                url("good(1).woff2"),url(good\(2\).ttf),url(шрифт.woff)}
        "#);
        assert_eq!(sheet.font_faces[0].sources, ["good(1).woff2","good(2).ttf","шрифт.woff"]);
    }

    #[test]
    fn font_descriptors_include_src_order_and_ranges() {
        let sheet=parse_stylesheet(r#"@media screen {
            @font-face {font-family:"Example";font-style:oblique 0deg 16deg;
                font-weight:100 900; src:local("Example"),url("data:font/woff2;base64,AA==") format("woff2"), url(example.ttf);
                unicode-range:U+4??,u+20BD,U+0020-007F}
        }"#);
        let face=&sheet.font_faces[0];
        assert_eq!(face.family,"Example");
        assert_eq!(face.sources,["data:font/woff2;base64,AA==","example.ttf"]);
        assert_eq!(face.weight,(100,900));
        assert_eq!(face.ranges,[(1024,1279),(0x20bd,0x20bd),(32,127)]);
        assert!(face.italic && face.media.is_some());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRule {
    pub url: String,
    /// `None` = unlayered, `Some("")` = anonymous `layer`, `Some(name)` = `layer(name)`.
    pub layer: Option<String>,
    /// Raw condition inside `supports(...)`, if present.
    pub supports: Option<String>,
    /// Evaluated result of `supports(...)` (`true` when `supports` is `None`).
    pub supports_ok: bool,
    /// Optional `<media-query-list>` text.
    pub media: Option<String>,
}

impl ImportRule {
    pub fn is_active(&self, vp: MediaViewport) -> bool {
        self.supports_ok
            && self
                .media
                .as_deref()
                .is_none_or(|m| matches_media_query(m, vp))
    }

    pub fn media_items(&self) -> Vec<String> {
        self.media
            .as_deref()
            .map(|m| {
                crate::values::split_top_level_commas(m)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn css_text(&self) -> String {
        let escaped = self.url.replace('\\', "\\\\").replace('"', "\\\"");
        let mut out = format!("@import url(\"{escaped}\")");
        if let Some(ref l) = self.layer {
            if l.is_empty() {
                out.push_str(" layer");
            } else {
                out.push_str(&format!(" layer({l})"));
            }
        }
        if let Some(ref sup) = self.supports {
            out.push_str(&format!(" supports({sup})"));
        }
        if let Some(ref m) = self.media {
            out.push(' ');
            out.push_str(m);
        }
        out.push(';');
        out
    }

    /// Parses an `@import ...` rule header (without trailing `;`, comments already stripped).
    pub fn parse(header: &str) -> Option<Self> {
        let header = header.trim();
        if !header
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("@import"))
        {
            return None;
        }
        let after_kw = header.get(7..)?;
        if !after_kw.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '"' | '\'')) {
            return None;
        }
        let rest = after_kw.trim_start();
        let (url, after_url) = if rest.starts_with('"') || rest.starts_with('\'') {
            let (u, tail) = crate::values::css_string(rest)?;
            (u, tail)
        } else if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url(")) {
            let close_idx = find_matching_paren(rest, 3)?;
            let u = crate::style::extract_css_url(&rest[..=close_idx])?;
            (u, &rest[close_idx + 1..])
        } else {
            return None;
        };

        let mut rem = after_url.trim();
        let mut layer: Option<String> = None;
        let mut supports: Option<String> = None;
        let mut supports_ok = true;

        if rem
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("layer("))
        {
            let close_idx = find_matching_paren(rem, 5)?;
            let inner = trim_unescaped_ws(&rem[6..close_idx]);
            if let Some(canon_layer) = canonical_layer_name(inner) {
                layer = Some(canon_layer);
                rem = rem[close_idx + 1..].trim();
            }
            // Note: per CSS Cascade 5 & WPT `layer-import-parsing.html`, an invalid `layer(...)`
            // token does not invalidate `@import`; it falls through into `<media-query-list>` as
            // `<general-enclosed>` (which evaluates to `false` as a media query).
        } else if rem
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("layer"))
            && rem
                .as_bytes()
                .get(5)
                .is_none_or(|b| b.is_ascii_whitespace())
        {
            layer = Some(String::new());
            rem = rem[5..].trim();
        }

        if rem
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("supports("))
        {
            let close_idx = find_matching_paren(rem, 8)?;
            let inner = rem[9..close_idx].trim();
            supports_ok = crate::validate::eval_import_supports_arg(inner)?;
            supports = Some(inner.to_owned());
            rem = rem[close_idx + 1..].trim();
        }

        let media = (!rem.is_empty()).then(|| rem.to_owned());
        Some(Self {
            url,
            layer,
            supports,
            supports_ok,
            media,
        })
    }
}

/// Serializes a valid `@property` rule the same way Chrome's CSSOM does.
pub fn serialize_property_rule(
    name: &str,
    syntax: &str,
    inherits: bool,
    initial_value: Option<&str>,
) -> String {
    let escaped = syntax.replace('\\', "\\\\").replace('"', "\\\"");
    match initial_value {
        Some(value) => format!(
            "@property {name} {{ syntax: \"{escaped}\"; inherits: {inherits}; initial-value: {value}; }}"
        ),
        None => format!(
            "@property {name} {{ syntax: \"{escaped}\"; inherits: {inherits}; }}"
        ),
    }
}

fn parse_property_rule(header: &str, block: &str, media: Option<&str>) -> Option<PropertyRule> {
    let h = header.trim();
    if !h.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("@property")) {
        return None;
    }
    if h.as_bytes().get(9).is_some_and(|b| !b.is_ascii_whitespace()) {
        return None;
    }
    let name = h[9..].trim().to_owned();
    if !crate::registered::valid_custom_property_name(&name) || name.contains(char::is_whitespace) {
        return None;
    }
    let mut syntax: Option<String> = None;
    let mut inherits: Option<bool> = None;
    let mut initial: Option<String> = None;
    let mut has_initial = false;
    for d in parse_declarations_in(block, false) {
        match d.property.as_str() {
            "syntax" => {
                let (value, rest) = crate::values::css_string(d.value.trim())?;
                if !rest.trim().is_empty() {
                    return None;
                }
                syntax = Some(crate::registered::canonical_syntax(&value)?);
            }
            "inherits" => {
                let low = d.value.trim().to_ascii_lowercase();
                inherits = Some(match low.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return None,
                });
            }
            "initial-value" => {
                has_initial = true;
                initial = Some(d.value.trim().to_owned());
            }
            _ => {}
        }
    }
    let syntax = syntax?;
    let inherits = inherits?;
    if !has_initial && syntax != "*" {
        return None;
    }
    if let Some(value) = initial.as_deref()
        && (!crate::registered::is_computationally_independent(&syntax, value)
            || crate::registered::compute_value(
                &syntax,
                value,
                crate::values::UnitContext::default(),
            )
            .is_none())
    {
        return None;
    }
    let initial_value = if has_initial { initial } else { None };
    let css_text = serialize_property_rule(&name, &syntax, inherits, initial_value.as_deref());
    Some(PropertyRule {
        name,
        syntax,
        inherits,
        initial_value,
        css_text,
        media: media.map(str::to_owned),
    })
}

/// Parses a complete `@property` rule (header and balanced block).
pub fn parse_property_rule_text(raw: &str) -> Option<PropertyRule> {
    let s = raw.trim();
    if !s.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("@property")) {
        return None;
    }
    let open = s.find('{')?;
    let (block, after) = read_balanced_braces(s, open);
    if after != s.len() {
        return None;
    }
    parse_property_rule(&s[..open], block, None)
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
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
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                i = crate::values::advance_css_escape(s, i);
                continue;
            }
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Validates and canonicalizes a CSS Cascade 5 `<layer-name>`: `<ident> [ '.' <ident> ]*`
/// with no unescaped whitespace around `.`, respecting CSS identifier escapes (e.g. `foo\.bar`,
/// `\31 st`) and rejecting CSS-wide keywords.
pub fn canonical_layer_name(s: &str) -> Option<String> {
    layer_name_parts(s).map(|parts| parts.join("."))
}

fn layer_name_parts(s: &str) -> Option<Vec<String>> {
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut segs = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                if i + 1 >= bytes.len() || matches!(bytes[i + 1], b'\n' | b'\r' | 0x0c) {
                    return None;
                }
                i = crate::values::advance_css_escape(s, i);
            }
            b if b.is_ascii_whitespace() => return None,
            b'.' => {
                let raw_seg = &s[seg_start..i];
                if raw_seg.is_empty() {
                    return None;
                }
                segs.push(crate::validate::canonical_custom_ident(raw_seg)?);
                i += 1;
                seg_start = i;
            }
            _ => i += 1,
        }
    }
    let last_seg = &s[seg_start..];
    if last_seg.is_empty() {
        return None;
    }
    segs.push(crate::validate::canonical_custom_ident(last_seg)?);
    Some(segs)
}

pub fn is_valid_layer_name(s: &str) -> bool {
    canonical_layer_name(s).is_some()
}

fn trim_unescaped_ws(s: &str) -> &str {
    let s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let bytes = s.as_bytes();
    let mut last_non_ws_end = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = crate::values::advance_css_escape(s, i);
            last_non_ws_end = i;
        } else {
            if !bytes[i].is_ascii_whitespace() {
                last_non_ws_end = i + 1;
            }
            i += 1;
        }
    }
    &s[..last_non_ws_end]
}

fn split_unescaped_commas(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = crate::values::advance_css_escape(s, i),
            b',' => {
                out.push(&s[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push(&s[start..]);
    out
}

/// Validates and canonicalizes a single CSS rule string passed to `CSSStyleSheet.insertRule`.
/// Returns `None` if `raw` is not a syntactically valid single CSS rule (triggering `SyntaxError`).
pub fn validate_and_canonicalize_inserted_rule(raw: &str) -> Option<String> {
    let clean = without_comments(raw);
    let s = clean.trim();
    if s.is_empty() || !crate::validate::has_balanced_delimiters(s) {
        return None;
    }

    // Locate the first top-level `;` or `{` to ensure there is exactly one rule with no trailing tokens.
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut paren_depth = 0i32;
    let mut first_semi: Option<usize> = None;
    let mut first_brace: Option<usize> = None;
    let mut i = 0usize;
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
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                i = crate::values::advance_css_escape(s, i);
                continue;
            }
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => paren_depth += 1,
            b')' | b']' => paren_depth = (paren_depth - 1).max(0),
            b';' if paren_depth == 0 => {
                first_semi = Some(i);
                break;
            }
            b'{' if paren_depth == 0 => {
                first_brace = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }

    if s.starts_with('@') {
        let low = s.to_ascii_lowercase();
        if low.starts_with("@charset") {
            return None;
        }
        if low.starts_with("@import") {
            let semi = first_semi?;
            if semi + 1 != s.len() {
                return None;
            }
            let imp = ImportRule::parse(&s[..semi])?;
            return Some(imp.css_text());
        }
        if low.starts_with("@layer")
            && s.get(6..7)
                .is_some_and(|c| c == ";" || c == "{" || c.chars().all(char::is_whitespace))
        {
            if let Some(semi) = first_semi {
                if semi + 1 != s.len() {
                    return None;
                }
                let names_raw = trim_unescaped_ws(&s[6..semi]);
                if names_raw.is_empty() {
                    return None;
                }
                let parts = split_unescaped_commas(names_raw);
                let mut names = Vec::with_capacity(parts.len());
                for part in parts {
                    let n = trim_unescaped_ws(part);
                    names.push(canonical_layer_name(n)?);
                }
                return (!names.is_empty()).then(|| format!("@layer {};", names.join(", ")));
            }
            if let Some(open) = first_brace {
                let (inner, after) = read_balanced_braces(s, open);
                if after != s.len() {
                    return None;
                }
                let name_raw = trim_unescaped_ws(&s[6..open]);
                let prefix = if name_raw.is_empty() {
                    "@layer".to_owned()
                } else {
                    format!("@layer {}", canonical_layer_name(name_raw)?)
                };
                if inner.trim().is_empty() {
                    return Some(format!("{prefix} {{\n}}"));
                } else {
                    return Some(format!("{prefix} {{\n  {}\n}}", inner.trim()));
                }
            }
            return None;
        }
        if low.starts_with("@property") {
            let rule = parse_property_rule_text(s)?;
            return Some(rule.css_text);
        }
        if let Some(semi) = first_semi {
            return (semi + 1 == s.len() && low.starts_with("@namespace"))
                .then(|| raw.trim().to_owned());
        }
        if let Some(open) = first_brace {
            let (_, after) = read_balanced_braces(s, open);
            return (after == s.len()).then(|| raw.trim().to_owned());
        }
        return None;
    }

    // Style rule: `<selector-list> { <declarations> }`
    let open = first_brace?;
    let (_, after) = read_balanced_braces(s, open);
    if after != s.len() {
        return None;
    }
    let selector = trim_css_selector(&s[..open]);
    if selector.is_empty() || parse_selector_list(selector).is_err() {
        return None;
    }
    Some(raw.trim().to_owned())
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    /// Tree in which the author sheet was inserted. None denotes the document.
    pub scope: Option<ferrum_html::NodeId>,
    /// Owner element and the original href or @import. An asynchronous
    /// fetch must not apply to a detached, reparented or retargeted link.
    pub owner: Option<(ferrum_html::NodeId, String)>,
    pub rules: Vec<StyleRule>,
    pub(crate) layers: Vec<Layer>,
    pub(crate) scope_limits: Vec<ScopeLimit>,
    pub imports: Vec<String>,
    pub import_rules: Vec<ImportRule>,
    pub font_faces: Vec<FontFace>,
    pub keyframes: Vec<crate::motion::Keyframes>,
    pub property_rules: Vec<PropertyRule>,
}

impl Stylesheet {
    /// Approximate retained size of the parsed stylesheet (for cache budgets).
    pub fn estimated_bytes(&self) -> usize {
        let text_len = |s: &str| s.len().saturating_add(24);
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.owner.as_ref().map_or(0, |(_, href)| href.len().saturating_add(16)));
        for rule in &self.rules {
            bytes = bytes
                .saturating_add(std::mem::size_of::<StyleRule>())
                .saturating_add(selector_list_bytes(&rule.selectors))
                .saturating_add(rule.media_condition.as_ref().map_or(0, |m| text_len(m)))
                .saturating_add(rule.containers.len().saturating_mul(
                    std::mem::size_of::<std::sync::Arc<crate::container::Query>>(),
                ));
            for query in &rule.containers {
                bytes = bytes.saturating_add(query.estimated_bytes());
            }
            for decl in &rule.declarations {
                bytes = bytes
                    .saturating_add(std::mem::size_of::<Declaration>())
                    .saturating_add(text_len(&decl.property))
                    .saturating_add(text_len(&decl.value));
            }
        }
        for layer in &self.layers {
            bytes = bytes
                .saturating_add(std::mem::size_of::<Layer>())
                .saturating_add(layer.media.as_ref().map_or(0, |m| text_len(m)));
            for name in &layer.names {
                bytes = bytes.saturating_add(text_len(name));
            }
        }
        for limit in &self.scope_limits {
            bytes = bytes
                .saturating_add(std::mem::size_of::<ScopeLimit>())
                .saturating_add(selector_list_bytes(&limit.roots))
                .saturating_add(selector_list_bytes(&limit.stops));
        }
        for import in &self.imports {
            bytes = bytes.saturating_add(text_len(import));
        }
        for rule in &self.import_rules {
            bytes = bytes
                .saturating_add(std::mem::size_of::<ImportRule>())
                .saturating_add(text_len(&rule.url))
                .saturating_add(rule.layer.as_ref().map_or(0, |s| text_len(s)))
                .saturating_add(rule.supports.as_ref().map_or(0, |s| text_len(s)))
                .saturating_add(rule.media.as_ref().map_or(0, |s| text_len(s)));
        }
        for face in &self.font_faces {
            bytes = bytes.saturating_add(font_face_bytes(face));
        }
        for rule in &self.property_rules {
            bytes = bytes
                .saturating_add(std::mem::size_of::<PropertyRule>())
                .saturating_add(text_len(&rule.name))
                .saturating_add(text_len(&rule.syntax))
                .saturating_add(rule.initial_value.as_ref().map_or(0, |s| text_len(s)))
                .saturating_add(text_len(&rule.css_text));
        }
        for keyframes in &self.keyframes {
            bytes = bytes
                .saturating_add(std::mem::size_of::<crate::motion::Keyframes>())
                .saturating_add(text_len(&keyframes.name))
                .saturating_add(keyframes.media.as_ref().map_or(0, |m| text_len(m)));
            for frame in keyframes.frames.iter() {
                bytes = bytes
                    .saturating_add(std::mem::size_of::<crate::motion::Frame>())
                    .saturating_add(text_len(&frame.easing));
                for (name, value) in &frame.values {
                    bytes = bytes
                        .saturating_add(text_len(name))
                        .saturating_add(text_len(value));
                }
            }
        }
        bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaViewport {
    pub width: f32,
    pub height: f32,
    pub dark_mode: bool,
    pub reduced_motion: bool,
}

impl Default for MediaViewport {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            dark_mode: false,
            reduced_motion: false,
        }
    }
}

pub fn strip_css_comments(input: &str) -> String {
    without_comments(input).into_owned()
}

#[test]
fn clean_declarations_borrow_input_and_quoted_comments_remain_text() {
    let clean = "content:'текст'; color:blue";
    assert!(matches!(without_comments(clean), std::borrow::Cow::Borrowed(_)));
    let quoted = r#"content:"α\"/*β*/";/*注*/color:blue"#;
    assert_eq!(without_comments(quoted), r#"content:"α\"/*β*/"; color:blue"#);
    assert_eq!(parse_declarations(quoted).len(), 2);
}

fn without_comments(input: &str) -> std::borrow::Cow<'_, str> {
    // Declarations usually come from a stylesheet whose comments were
    // already removed. Avoid copying the whole block a second time.
    if !input.contains("/*") {
        return std::borrow::Cow::Borrowed(input);
    }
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
    std::borrow::Cow::Owned(out)
}

const MAX_SINGLE_SELECTOR_BYTES: usize = 65_536;
const MAX_MEDIA_CONDITION_BYTES: usize = 4096;
const DEFAULT_MAX_STYLESHEET_RULES: usize = 65_536;
const DEFAULT_MAX_MATERIALIZED_BYTES: usize = 32 * 1024 * 1024;

struct ParseBudget {
    nesting_bytes: usize,
    rules_remaining: usize,
    materialized_bytes: usize,
    active_layer: Option<usize>,
    active_limit: Option<usize>,
}

fn register_layer(
    sheet: &mut Stylesheet, budget: &mut ParseBudget, media: Option<&str>, names: Vec<String>,
) -> Option<usize> {
    let cost = names.iter().fold(std::mem::size_of::<Layer>() + media.map_or(0, str::len),
        |n, s| n.saturating_add(64).saturating_add(s.len()));
    budget.materialized_bytes = budget.materialized_bytes.checked_sub(cost)?;
    let index = sheet.layers.len();
    sheet.layers.push(Layer { parent: budget.active_layer, names, media: media.map(str::to_owned) });
    Some(index)
}

fn layer_header(header: &str) -> Option<&str> {
    let rest = header.get(6..)?;
    (header[..6].eq_ignore_ascii_case("@layer")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace)))
        .then(|| trim_unescaped_ws(rest))
}

fn layer_statement(
    header: &str, sheet: &mut Stylesheet, budget: &mut ParseBudget, media: Option<&str>,
) {
    let Some(raw) = layer_header(header) else { return };
    if raw.len() > budget.materialized_bytes { return; }
    // Parse the whole statement before recording any order.
    let Some(names) = split_unescaped_commas(raw).into_iter()
        .map(|s| layer_name_parts(trim_unescaped_ws(s))).collect::<Option<Vec<_>>>()
    else { return };
    for parts in names {
        if register_layer(sheet, budget, media, parts).is_none() { break; }
    }
}

fn enter_layer(
    header: &str, sheet: &mut Stylesheet, budget: &mut ParseBudget, media: Option<&str>,
) -> Option<usize> {
    let name = layer_header(header)?;
    if name.len() > budget.materialized_bytes { return None; }
    let parts = if name.is_empty() { vec![String::new()] } else { layer_name_parts(name)? };
    register_layer(sheet, budget, media, parts)
}

fn pseudo_class_bytes(ps: &crate::selector::PseudoClass) -> usize {
    use crate::selector::PseudoClass;
    let base = std::mem::size_of::<PseudoClass>();
    let extra = match ps {
        PseudoClass::Lang(s) | PseudoClass::Unknown(s) => s.len().saturating_add(24),
        PseudoClass::Part(parts) => parts.iter().fold(0usize, |acc, p| {
            acc.saturating_add(std::mem::size_of::<String>())
                .saturating_add(p.len())
                .saturating_add(24)
        }),
        PseudoClass::Not(list)
        | PseudoClass::Is(list)
        | PseudoClass::Where(list)
        | PseudoClass::Host(list)
        | PseudoClass::HostContext(list)
        | PseudoClass::Slotted(list) => selector_list_bytes(list),
        PseudoClass::Has(list) => list.iter().fold(0usize, |acc, r| {
            acc.saturating_add(std::mem::size_of::<crate::selector::RelativeSelector>())
                .saturating_add(complex_selector_bytes(&r.selector))
        }),
        _ => 0,
    };
    base.saturating_add(extra)
}

fn complex_selector_bytes(sel: &ComplexSelector) -> usize {
    use crate::selector::{AttrMatcher, Combinator, CompoundSelector};
    let mut total = std::mem::size_of::<ComplexSelector>()
        .saturating_add(sel.combinators.len().saturating_mul(std::mem::size_of::<Combinator>()));
    for part in &sel.parts {
        total = total.saturating_add(std::mem::size_of::<CompoundSelector>());
        if let Some(tag) = &part.tag {
            total = total.saturating_add(tag.len().saturating_add(24));
        }
        if let Some(id) = &part.id {
            total = total.saturating_add(id.len().saturating_add(24));
        }
        for cls in &part.classes {
            total = total
                .saturating_add(std::mem::size_of::<String>())
                .saturating_add(cls.len())
                .saturating_add(24);
        }
        for attr in &part.attrs {
            total = total
                .saturating_add(std::mem::size_of::<AttrMatcher>())
                .saturating_add(attr.name.len())
                .saturating_add(attr.value.len())
                .saturating_add(48);
        }
        for ps in &part.pseudos {
            total = total.saturating_add(pseudo_class_bytes(ps));
        }
    }
    total
}

fn selector_list_bytes(list: &[ComplexSelector]) -> usize {
    list.iter()
        .fold(std::mem::size_of::<Vec<ComplexSelector>>(), |acc, sel| {
            acc.saturating_add(complex_selector_bytes(sel))
        })
}

fn font_face_bytes(face: &FontFace) -> usize {
    let sources_bytes = face.sources.iter().fold(0usize, |acc, s| {
        acc.saturating_add(std::mem::size_of::<String>())
            .saturating_add(s.len())
            .saturating_add(24)
    });
    std::mem::size_of::<FontFace>()
        .saturating_add(face.family.len().saturating_add(24))
        .saturating_add(sources_bytes)
        .saturating_add(face.ranges.len().saturating_mul(8))
        .saturating_add(face.media.as_ref().map_or(0, |m| m.len().saturating_add(24)))
}

pub fn parse_stylesheet(source: &str) -> Stylesheet {
    let mut budget = DEFAULT_MAX_MATERIALIZED_BYTES;
    parse_stylesheet_with_limits(source, DEFAULT_MAX_STYLESHEET_RULES, &mut budget)
}

pub fn parse_stylesheet_with_limits(
    source: &str,
    max_rules: usize,
    materialized_budget: &mut usize,
) -> Stylesheet {
    let clean = without_comments(source);
    let mut sheet = Stylesheet::default();
    let mut budget = ParseBudget {
        nesting_bytes: MAX_NESTED_SELECTOR_TOTAL_BYTES.min(*materialized_budget),
        rules_remaining: max_rules,
        materialized_bytes: *materialized_budget,
        active_layer: None,
        active_limit: None,
    };
    parse_rules_into(&clean, None, &mut sheet, 0, &mut budget);
    *materialized_budget = budget.materialized_bytes;
    sheet
}

fn parse_rules_into(
    src: &str,
    media: Option<&str>,
    sheet: &mut Stylesheet,
    depth: u8,
    budget: &mut ParseBudget,
) {
    if depth >= 48 || budget.rules_remaining == 0 || budget.materialized_bytes == 0 {
        return;
    }
    let bytes = src.as_bytes();
    let mut i = 0usize;
    // CSS Cascade 4/5 §2.1: `@import` rules are only valid at top level before any rules
    // other than `@charset` and statement `@layer <names>;` rules.
    let mut imports_allowed = depth == 0;

    while i < bytes.len() && budget.rules_remaining > 0 && budget.materialized_bytes > 0 {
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
            let mut paren_depth = 0i32;
            while i < bytes.len() {
                if let Some(q) = quote {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        quote = None;
                    }
                } else {
                    match bytes[i] {
                        b'\\' => {
                            i = crate::values::advance_css_escape(src, i);
                            continue;
                        }
                        b'"' | b'\'' => quote = Some(bytes[i]),
                        b'(' | b'[' => paren_depth += 1,
                        b')' | b']' => paren_depth = (paren_depth - 1).max(0),
                        b';' | b'{' if paren_depth == 0 => break,
                        _ => {}
                    }
                }
                i += 1;
            }
            let header = trim_unescaped_ws(&src[header_start..i]);
            // CSS Syntax: EOF also terminates an at-rule without a block.
            if i == bytes.len() || bytes[i] == b';' {
                if i < bytes.len() {
                    i += 1;
                }
                let low_hdr = header.to_ascii_lowercase();
                if low_hdr.starts_with("@layer") {
                    layer_statement(header, sheet, budget, media);
                    continue;
                }
                if low_hdr.starts_with("@charset") {
                    continue;
                }
                if let Some(mut imp) = ImportRule::parse(header) {
                    if imports_allowed {
                        if let Some(enclosing_media) = media {
                            imp.media = Some(match imp.media {
                                Some(m) => format!("({enclosing_media}) and ({m})"),
                                None => enclosing_media.to_owned(),
                            });
                        }
                        let cost = imp.url.len().saturating_add(96);
                        if let Some(rem) = budget.materialized_bytes.checked_sub(cost) {
                            budget.materialized_bytes = rem;
                            if imp.supports_ok {
                                sheet.imports.push(imp.url.clone());
                            }
                            sheet.import_rules.push(imp);
                        } else {
                            budget.materialized_bytes = 0;
                        }
                    }
                } else {
                    imports_allowed = false;
                }
                continue;
            }
            if i < bytes.len() && bytes[i] == b'{' {
                imports_allowed = false;
                let (block_inner, after_block) = read_balanced_braces(src, i);
                i = after_block;
                let lower_hdr = header.to_ascii_lowercase();
                if let Some(cond) = lower_hdr.strip_prefix("@media") {
                    let cond_trimmed = cond.trim();
                    let combined = match media {
                        Some(prev) => format!("{prev} and {cond_trimmed}"),
                        None => cond_trimmed.to_owned(),
                    };
                    if combined.len() <= MAX_MEDIA_CONDITION_BYTES {
                        parse_rules_into(block_inner, Some(&combined), sheet, depth + 1, budget);
                    }
                } else if let Some(cond) = lower_hdr.strip_prefix("@container")
                    && cond.starts_with(|c:char| c.is_ascii_whitespace() || c == '(') {
                    // Preserve case in names and custom property values.
                    if let Some(query) = crate::container::Query::parse(&header["@container".len()..]) {
                        let first = sheet.rules.len();
                        parse_rules_into(block_inner, media, sheet, depth + 1, budget);
                        for rule in &mut sheet.rules[first..] {
                            let Some(rem) = budget.materialized_bytes.checked_sub(16) else {
                                budget.materialized_bytes = 0;
                                break;
                            };
                            budget.materialized_bytes = rem;
                            rule.containers.push(query.clone());
                        }
                    }
                } else if lower_hdr.starts_with("@supports") {
                    let cond = header["@supports".len()..].trim();
                    if crate::validate::eval_supports_condition(cond) {
                        parse_rules_into(block_inner, media, sheet, depth + 1, budget);
                    }
                } else if lower_hdr.starts_with("@keyframes") || lower_hdr.starts_with("@-webkit-keyframes") {
                    if let Some((_, name)) = header.split_once(char::is_whitespace)
                        && let Some(frames) = parse_keyframes(name, block_inner, media, budget)
                    {
                        sheet.keyframes.push(frames);
                    }
                } else if lower_hdr.starts_with("@layer") {
                    if let Some(layer) = enter_layer(header, sheet, budget, media) {
                        let outer = budget.active_layer.replace(layer);
                        parse_rules_into(block_inner, media, sheet, depth + 1, budget);
                        budget.active_layer = outer;
                    }
                } else if lower_hdr.starts_with("@scope") {
                    parse_scoped_block(header, block_inner, None, media, sheet, depth + 1, budget);
                } else if lower_hdr.starts_with("@property") {
                    if let Some(rule) = parse_property_rule(&header, block_inner, media) {
                        let cost = rule.name.len()
                            + rule.syntax.len()
                            + rule.initial_value.as_ref().map_or(0, String::len)
                            + rule.css_text.len()
                            + 64;
                        if let Some(rem) = budget.materialized_bytes.checked_sub(cost) {
                            budget.materialized_bytes = rem;
                            sheet.property_rules.push(rule);
                        } else {
                            budget.materialized_bytes = 0;
                        }
                    }
                } else if lower_hdr.starts_with("@font-face") {
                    if let Some(face) = FontFace::parse(block_inner, media) {
                        let cost = font_face_bytes(&face);
                        if let Some(rem) = budget.materialized_bytes.checked_sub(cost) {
                            budget.materialized_bytes = rem;
                            sheet.font_faces.push(face);
                        } else {
                            budget.materialized_bytes = 0;
                        }
                    }
                }
                continue;
            }
            break;
        }

        // Regular `selector { declarations / nested rules }` rule
        let sel_start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            if let Some(q) = quote {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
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
        let sel_text = trim_css_selector(&src[sel_start..i]);
        let (decl_text, after_block) = read_balanced_braces(src, i);
        i = after_block;
        imports_allowed = false;

        parse_style_block(decl_text, sel_text, media, sheet, depth + 1, budget);
    }
}

fn parse_scoped_block(
    header: &str, block: &str, parent: Option<&str>, media: Option<&str>,
    sheet: &mut Stylesheet, depth: u8, budget: &mut ParseBudget,
) {
    let mut rest = header["@scope".len()..].trim();
    let root = if rest.starts_with('(') {
        let Some(end) = find_matching_paren(rest, 0) else { return; };
        let selector = rest[1..end].trim();
        if selector.is_empty() || selector.len() > MAX_SINGLE_SELECTOR_BYTES { return; }
        rest = rest[end+1..].trim();
        Some(selector)
    } else { None };
    let combined;
    let root = if let Some(parent) = parent {
        combined = match root {
            Some(selector) => {
                let Some(s) = resolve_nested_selector(parent, selector) else { return; };
                s
            }
            None => parent.to_owned(),
        };
        let Some(left) = budget.nesting_bytes.checked_sub(combined.len().max(1)) else { return; };
        budget.nesting_bytes = left;
        Some(combined.as_str())
    } else { root };
    let outer = budget.active_limit;
    if !rest.is_empty() {
        if !rest.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("to")) { return; }
        let limit = rest[2..].trim();
        if limit.len() > MAX_SINGLE_SELECTOR_BYTES || find_matching_paren(limit, 0) != limit.len().checked_sub(1)
            || limit.len() < 3 { return; }
        let raw = &limit[1..limit.len()-1];
        let replaced = replace_unquoted_ampersand(raw, ":scope", MAX_SINGLE_SELECTOR_BYTES);
        let stops = match &replaced {
            AmpReplace::NotFound => raw,
            AmpReplace::Replaced(s) => s.as_str(),
            AmpReplace::Overflow => return,
        };
        let Some(stops) = crate::selector::parse_scope_limits(stops) else { return; };
        let roots = if let Some(raw) = root {
            let Ok(roots) = parse_selector_list(raw) else { return; };
            roots
        } else { Vec::new() };
        if stops.is_empty() || roots.iter().chain(&stops).any(|s| s.pseudo_element.is_some()) {
            return;
        }
        let cost = selector_list_bytes(&stops).saturating_add(selector_list_bytes(&roots))
            .saturating_add(std::mem::size_of::<ScopeLimit>());
        let Some(bytes) = budget.materialized_bytes.checked_sub(cost) else { return; };
        budget.materialized_bytes = bytes;
        budget.active_limit = Some(sheet.scope_limits.len());
        sheet.scope_limits.push(ScopeLimit { outer, roots, stops });
    }
    if let Some(root) = root {
        let scoped = block.contains(":scope").then(|| block.replace(":scope", "&"));
        // A limited scope already retains its root selector list. Keep a
        // single binding in the rule body instead of substituting every
        // possible root and losing which instance matched the selector.
        let anchor = if budget.active_limit != outer { ":scope" } else { root };
        parse_style_block(scoped.as_deref().unwrap_or(block), anchor, media, sheet, depth, budget);
    } else {
        parse_rules_into(block, media, sheet, depth, budget);
    }
    budget.active_limit = outer;
}

fn split_selector_commas(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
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
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = (depth - 1).max(0),
                b',' if depth == 0 => {
                    let part = trim_css_selector(&s[start..i]);
                    if !part.is_empty() {
                        out.push(part);
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = trim_css_selector(&s[start..]);
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

const MAX_EXPANDED_SELECTOR_BYTES: usize = 8192;
const MAX_NESTED_SELECTOR_TOTAL_BYTES: usize = 2 * 1024 * 1024;

enum AmpReplace {
    NotFound,
    Replaced(String),
    Overflow,
}

fn replace_unquoted_ampersand(child: &str, parent: &str, max_bytes: usize) -> AmpReplace {
    let bytes = child.as_bytes();
    let mut found = false;
    let init_cap = child.len().saturating_add(parent.len()).min(max_bytes);
    let mut out = String::with_capacity(init_cap);
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch1 = child[i..].chars().next().unwrap();
                let ch2 = child[i + ch1.len_utf8()..].chars().next().unwrap();
                if out
                    .len()
                    .saturating_add(ch1.len_utf8())
                    .saturating_add(ch2.len_utf8())
                    > max_bytes
                {
                    return AmpReplace::Overflow;
                }
                out.push(ch1);
                out.push(ch2);
                i += ch1.len_utf8() + ch2.len_utf8();
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = child[i..].chars().next().unwrap();
            if out.len().saturating_add(ch.len_utf8()) > max_bytes {
                return AmpReplace::Overflow;
            }
            out.push(ch);
            i += ch.len_utf8();
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            if out.len().saturating_add(1) > max_bytes {
                return AmpReplace::Overflow;
            }
            out.push(b as char);
            i += 1;
        } else if b == b'\\' {
            let next = crate::values::advance_css_escape(child, i);
            if out.len().saturating_add(next - i) > max_bytes {
                return AmpReplace::Overflow;
            }
            out.push_str(&child[i..next]);
            i = next;
        } else if b == b'&' {
            found = true;
            if out.len().saturating_add(parent.len()) > max_bytes {
                return AmpReplace::Overflow;
            }
            out.push_str(parent);
            i += 1;
        } else {
            let ch = child[i..].chars().next().unwrap();
            if out.len().saturating_add(ch.len_utf8()) > max_bytes {
                return AmpReplace::Overflow;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if found {
        AmpReplace::Replaced(out)
    } else {
        AmpReplace::NotFound
    }
}

fn resolve_nested_selector(parent_sel: &str, child_sel: &str) -> Option<String> {
    if parent_sel.len() > MAX_EXPANDED_SELECTOR_BYTES
        || child_sel.len() > MAX_EXPANDED_SELECTOR_BYTES
    {
        return None;
    }
    let parents = split_selector_commas(parent_sel);
    let children = split_selector_commas(child_sel);
    let mut combined = Vec::new();
    let mut remaining = MAX_EXPANDED_SELECTOR_BYTES;
    for p in &parents {
        for c in &children {
            if combined.len() >= 64 {
                break;
            }
            let sep = if combined.is_empty() { 0 } else { 2 };
            let Some(budget) = remaining.checked_sub(sep) else {
                return None;
            };
            match replace_unquoted_ampersand(c, p, budget) {
                AmpReplace::Replaced(replaced) => {
                    remaining = budget - replaced.len();
                    combined.push(replaced);
                }
                AmpReplace::NotFound => {
                    let needed = p.len().saturating_add(1).saturating_add(c.len());
                    if needed > budget {
                        return None;
                    }
                    remaining = budget - needed;
                    combined.push(format!("{p} {c}"));
                }
                AmpReplace::Overflow => return None,
            }
        }
    }
    (!combined.is_empty()).then(|| combined.join(", "))
}

fn flush_style_decls(
    parsed_sel: &mut Option<Vec<ComplexSelector>>,
    sel_bytes: usize,
    decls: &mut Vec<Declaration>,
    media: Option<&str>,
    sheet: &mut Stylesheet,
    budget: &mut ParseBudget,
    is_final: bool,
) {
    if decls.is_empty() {
        return;
    }
    if parsed_sel.is_none() || budget.rules_remaining == 0 || budget.materialized_bytes == 0 {
        decls.clear();
        return;
    }
    let decl_bytes = decls.iter().fold(0usize, |acc, d| {
        acc.saturating_add(std::mem::size_of::<Declaration>())
            .saturating_add(d.property.len())
            .saturating_add(d.value.len())
            .saturating_add(48)
    });
    let media_bytes = media.map_or(0, |m| m.len().saturating_add(24));
    let rule_cost = sel_bytes
        .saturating_add(decl_bytes)
        .saturating_add(media_bytes)
        .saturating_add(std::mem::size_of::<StyleRule>());
    let Some(rem) = budget.materialized_bytes.checked_sub(rule_cost) else {
        decls.clear();
        budget.materialized_bytes = 0;
        return;
    };
    let Some(selectors) = (if is_final {
        parsed_sel.take()
    } else {
        parsed_sel.clone()
    }) else {
        decls.clear();
        return;
    };
    budget.materialized_bytes = rem;
    budget.rules_remaining -= 1;
    sheet.rules.push(StyleRule {
        selectors,
        declarations: std::mem::take(decls),
        media_condition: media.map(str::to_owned),
        containers: Vec::new(),
        layer: budget.active_layer,
        scope_limit: budget.active_limit,
    });
}

fn parse_style_block(
    block: &str,
    sel_text: &str,
    media: Option<&str>,
    sheet: &mut Stylesheet,
    depth: u8,
    budget: &mut ParseBudget,
) {
    if depth >= 48 || budget.rules_remaining == 0 || budget.materialized_bytes == 0 {
        return;
    }
    let mut parsed_sel = if sel_text.len() <= MAX_SINGLE_SELECTOR_BYTES
        && sel_text.len() <= budget.materialized_bytes
    {
        parse_selector_list(sel_text).ok()
    } else {
        None
    };
    let sel_bytes = parsed_sel.as_deref().map_or(0, selector_list_bytes);
    if sel_bytes > budget.materialized_bytes {
        parsed_sel = None;
    }
    let bytes = block.as_bytes();
    let mut i = 0usize;
    let mut decl_buf: Vec<Declaration> = Vec::new();

    while i < bytes.len() && budget.rules_remaining > 0 && budget.materialized_bytes > 0 {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut paren_depth = 0i32;
        let mut quote: Option<u8> = None;
        let mut hit_brace = false;
        let mut hit_semi = false;
        let is_custom_prop = block[start..].starts_with("--");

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
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    quote = Some(b);
                    i += 1;
                }
                b'\\' if i + 1 < bytes.len() => {
                    i += 2;
                }
                b'(' | b'[' => {
                    paren_depth += 1;
                    i += 1;
                }
                b')' | b']' => {
                    paren_depth = (paren_depth - 1).max(0);
                    i += 1;
                }
                b';' if paren_depth == 0 => {
                    hit_semi = true;
                    break;
                }
                b'{' if paren_depth == 0 => {
                    if is_custom_prop {
                        let (_, after) = read_balanced_braces(block, i);
                        i = after;
                    } else {
                        hit_brace = true;
                        break;
                    }
                }
                _ => i += 1,
            }
        }

        if hit_brace {
            let header = trim_css_selector(&block[start..i]);
            let (inner, after) = read_balanced_braces(block, i);
            i = after;
            if inner.trim().is_empty() && layer_header(header).is_none() {
                continue;
            }
            if header.starts_with('@') {
                let lower_hdr = header.to_ascii_lowercase();
                if let Some(cond) = lower_hdr.strip_prefix("@media") {
                    let cond_trimmed = cond.trim();
                    let combined = match media {
                        Some(prev) => format!("{prev} and {cond_trimmed}"),
                        None => cond_trimmed.to_owned(),
                    };
                    if combined.len() <= MAX_MEDIA_CONDITION_BYTES
                        && let Some(rem) = budget.nesting_bytes.checked_sub(sel_text.len().max(1))
                    {
                        flush_style_decls(
                            &mut parsed_sel,
                            sel_bytes,
                            &mut decl_buf,
                            media,
                            sheet,
                            budget,
                            false,
                        );
                        budget.nesting_bytes = rem;
                        parse_style_block(
                            inner,
                            sel_text,
                            Some(&combined),
                            sheet,
                            depth + 1,
                            budget,
                        );
                    }
                } else if let Some(cond) = lower_hdr.strip_prefix("@container")
                    && cond.starts_with(|c: char| c.is_ascii_whitespace() || c == '(')
                {
                    if let Some(query) =
                        crate::container::Query::parse(&header["@container".len()..])
                        && let Some(rem) = budget.nesting_bytes.checked_sub(sel_text.len().max(1))
                    {
                        flush_style_decls(
                            &mut parsed_sel,
                            sel_bytes,
                            &mut decl_buf,
                            media,
                            sheet,
                            budget,
                            false,
                        );
                        budget.nesting_bytes = rem;
                        let first = sheet.rules.len();
                        parse_style_block(inner, sel_text, media, sheet, depth + 1, budget);
                        for rule in &mut sheet.rules[first..] {
                            let Some(mrem) = budget.materialized_bytes.checked_sub(16) else {
                                budget.materialized_bytes = 0;
                                break;
                            };
                            budget.materialized_bytes = mrem;
                            rule.containers.push(query.clone());
                        }
                    }
                } else if lower_hdr.starts_with("@supports") {
                    let cond = header["@supports".len()..].trim();
                    if crate::validate::eval_supports_condition(cond)
                        && let Some(rem) = budget.nesting_bytes.checked_sub(sel_text.len().max(1))
                    {
                        flush_style_decls(
                            &mut parsed_sel,
                            sel_bytes,
                            &mut decl_buf,
                            media,
                            sheet,
                            budget,
                            false,
                        );
                        budget.nesting_bytes = rem;
                        parse_style_block(inner, sel_text, media, sheet, depth + 1, budget);
                    }
                } else if lower_hdr.starts_with("@layer") {
                    if let Some(rem) = budget.nesting_bytes.checked_sub(sel_text.len().max(1))
                        && let Some(layer) = enter_layer(header, sheet, budget, media)
                    {
                        flush_style_decls(
                            &mut parsed_sel,
                            sel_bytes,
                            &mut decl_buf,
                            media,
                            sheet,
                            budget,
                            false,
                        );
                        budget.nesting_bytes = rem;
                        let outer = budget.active_layer.replace(layer);
                        parse_style_block(inner, sel_text, media, sheet, depth + 1, budget);
                        budget.active_layer = outer;
                    }
                } else if lower_hdr.starts_with("@scope") {
                    flush_style_decls(&mut parsed_sel, sel_bytes, &mut decl_buf, media, sheet, budget, false);
                    parse_scoped_block(header, inner, Some(sel_text), media, sheet, depth + 1, budget);
                }
            } else if !header.is_empty() && !sel_text.is_empty() {
                if let Some(combined_sel) = resolve_nested_selector(sel_text, header)
                    && let Some(rem) = budget.nesting_bytes.checked_sub(combined_sel.len().max(1))
                {
                    flush_style_decls(
                        &mut parsed_sel,
                        sel_bytes,
                        &mut decl_buf,
                        media,
                        sheet,
                        budget,
                        false,
                    );
                    budget.nesting_bytes = rem;
                    parse_style_block(inner, &combined_sel, media, sheet, depth + 1, budget);
                }
            }
            continue;
        }

        let item = block[start..i].trim();
        if hit_semi {
            i += 1;
        }
        if item.starts_with('@') && layer_header(item).is_some() {
            layer_statement(item, sheet, budget, media);
            continue;
        }
        if parsed_sel.is_some()
            && let Some(decl) = parse_single_declaration(item)
        {
            decl_buf.push(decl);
        }
    }

    flush_style_decls(
        &mut parsed_sel,
        sel_bytes,
        &mut decl_buf,
        media,
        sheet,
        budget,
        true,
    );
}

fn trim_css_selector(s: &str) -> &str {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        // Count preceding backslashes: if odd, this single whitespace char is CSS-escaped (e.g. `#\ `)
        let mut bs = 0usize;
        let mut j = end - 1;
        while j > 0 && bytes[j - 1] == b'\\' {
            bs += 1;
            j -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

fn extract_css_url_local(val: &str) -> Option<String> {
    crate::style::extract_css_url(val)
}

fn parse_keyframes(
    name: &str,
    block: &str,
    media: Option<&str>,
    parse_budget: &mut ParseBudget,
) -> Option<crate::motion::Keyframes> {
    use crate::motion::{Frame, Keyframes};
    let name = name.trim().trim_matches(['\'', '"']);
    if name.is_empty() || name == "none" { return None; }
    let mut frames = Vec::new();
    let mut rest = block;
    let mut budget = 1_048_576usize.min(parse_budget.materialized_bytes);
    let initial_budget = budget;
    while let Some(open) = rest.find('{') {
        let header = &rest[..open];
        let (body, end) = read_balanced_braces(rest, open);
        let declarations = parse_declarations(body);
        for selector in header.split(',').take(256) {
            let offset = match selector.trim().to_ascii_lowercase().as_str() {
                "from" => 0.,
                "to" => 1.,
                raw => {
                    let Some(p) = raw.strip_suffix('%').and_then(|s| s.parse::<f64>().ok()) else { continue };
                    if !(0.0..=100.).contains(&p) { continue; }
                    p / 100.
                }
            };
            let cost = body.len().saturating_add(128);
            budget = match budget.checked_sub(cost) {
                Some(rem) => rem,
                None => {
                    parse_budget.materialized_bytes =
                        parse_budget.materialized_bytes.saturating_sub(initial_budget);
                    return None;
                }
            };
            if frames.len() >= 4096 {
                let used = initial_budget.saturating_sub(budget);
                parse_budget.materialized_bytes = parse_budget.materialized_bytes.saturating_sub(used);
                return None;
            }
            let mut frame = Frame::new(offset);
            for d in &declarations {
                if d.important { continue; }
                if d.property == "animation-timing-function" {
                    frame.easing.clone_from(&d.value);
                } else {
                    frame.values.push((d.property.clone(), d.value.clone()));
                }
            }
            frames.push(frame);
        }
        rest = &rest[end..];
    }
    let used = initial_budget.saturating_sub(budget);
    parse_budget.materialized_bytes = parse_budget.materialized_bytes.saturating_sub(used);
    frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    Some(Keyframes { name: name.into(), media: media.map(str::to_owned), frames: frames.into() })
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
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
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

fn parse_single_declaration(item: &str) -> Option<Declaration> {
    parse_declaration_in(item, false)
}

fn parse_declaration_in(item: &str, font_face: bool) -> Option<Declaration> {
    if item.is_empty() {
        return None;
    }
    let (prop, raw_val) = item.split_once(':')?;
    let prop_trimmed = prop.trim();
    if prop_trimmed.is_empty() {
        return None;
    }
    let property = if prop_trimmed.starts_with("--") {
        prop_trimmed.to_owned() // Custom properties are case-sensitive!
    } else {
        prop_trimmed.to_ascii_lowercase()
    };

    let mut val = raw_val.trim();
    let mut important = false;
    if let Some(idx) = val.rfind('!') {
        let after = val[idx + 1..].trim();
        if after.eq_ignore_ascii_case("important") {
            important = true;
            val = val[..idx].trim();
        } else if !val.contains("url(") && !val.contains('"') && !val.contains('\'') {
            // CSS2.1: `!` followed by anything other than `important` invalidates the declaration
            return None;
        }
    }
    if val.is_empty() {
        return None;
    }
    let canonical = if font_face && matches!(property.as_str(), "font-stretch" | "font-width") {
        // The descriptor accepts a range. The element property accepts
        // one value only. Both use the same numeric and keyword grammar.
        let mut words = val.split_ascii_whitespace();
        crate::FontFeatures::parse_width(words.next()?)?;
        if let Some(high) = words.next() {
            crate::FontFeatures::parse_width(high)?;
        }
        if words.next().is_some() { return None; }
        val.to_owned()
    } else {
        crate::validate::validate_property_value(&property, val)?
    };
    Some(Declaration {
        property,
        value: canonical,
        important,
    })
}

pub fn parse_declarations(input: &str) -> Vec<Declaration> {
    parse_declarations_in(input, false)
}

fn parse_declarations_in(input: &str, font_face: bool) -> Vec<Declaration> {
    let clean = without_comments(input);
    let mut out = Vec::new();
    let bytes = clean.as_bytes();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;

    while i <= bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    quote = Some(b);
                    i += 1;
                    continue;
                }
                b'\\' if i + 1 < bytes.len() => {
                    i += 2;
                    continue;
                }
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    i += 1;
                    continue;
                }
                b')' | b']' | b'}' => {
                    depth = (depth - 1).max(0);
                    i += 1;
                    continue;
                }
                b';' if depth == 0 => {}
                _ => {
                    i += 1;
                    continue;
                }
            }
        }

        let item = clean[start..i].trim();
        i += 1;
        start = i;
        if let Some(decl) = parse_declaration_in(item, font_face) {
            out.push(decl);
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
            _ if depth == 0 && bytes[i..].starts_with(b"and") => {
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
    let lower = branch.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }

    let parts = split_media_and_parts(&lower);
    if parts.is_empty() {
        return false;
    }

    let mut negated = false;
    let mut start_idx = 0usize;
    let first = parts[0].trim();

    if !first.starts_with('(') {
        let mut tokens: Vec<&str> = first.split_whitespace().collect();
        if tokens.is_empty() {
            return false;
        }
        if tokens[0] == "not" {
            negated = true;
            tokens.remove(0);
        } else if tokens[0] == "only" {
            tokens.remove(0);
        }
        if tokens.len() != 1 {
            return false;
        }
        let media_type = tokens[0];
        let type_matches = match media_type {
            "all" | "screen" => true,
            "print" | "speech" | "aural" | "braille" | "embossed" | "handheld" | "projection"
            | "tty" | "tv" => false,
            _ => return false,
        };
        if !type_matches {
            // Still verify syntax of subsequent parts; if syntax valid, `!type_matches` negated is true!
            let all_syntax_ok = parts[1..]
                .iter()
                .all(|p| eval_media_feature(p.trim(), vp).is_some());
            return negated && all_syntax_ok;
        }
        start_idx = 1;
    }

    let mut all_match = true;
    for p in &parts[start_idx..] {
        match eval_media_feature(p.trim(), vp) {
            Some(true) => {}
            Some(false) => {
                all_match = false;
            }
            None => {
                // Unknown or malformed media feature invalidates the whole branch (even with `not`)!
                return false;
            }
        }
    }

    if negated { !all_match } else { all_match }
}

/// Evaluates a single parenthesized media feature `(feature)` or `(feature: value)`.
/// Returns `None` if malformed (missing parens) or unrecognized feature name (per Media Queries 3/4).
fn eval_media_feature(p: &str, vp: MediaViewport) -> Option<bool> {
    if !is_wrapped_in_single_parens(p) {
        return None;
    }
    let mut inner = p;
    while is_wrapped_in_single_parens(inner) {
        inner = inner[1..inner.len() - 1].trim();
    }
    if inner.is_empty() {
        return None;
    }

    let ctx = UnitContext {
        font_size: 16.0,
        root_font_size: 16.0,
        viewport_w: vp.width,
        viewport_h: vp.height,
        container: None,
    };

    if let Some((k_raw, v_raw)) = inner.split_once(':') {
        let k = k_raw.trim();
        let v = v_raw.trim();
        match k {
            "min-width" => parse_px(v, ctx).map(|px| vp.width >= px),
            "max-width" => parse_px(v, ctx).map(|px| vp.width <= px),
            "width" => parse_px(v, ctx).map(|px| (vp.width - px).abs() < 0.5),
            "min-height" => parse_px(v, ctx).map(|px| vp.height >= px),
            "max-height" => parse_px(v, ctx).map(|px| vp.height <= px),
            "height" => parse_px(v, ctx).map(|px| (vp.height - px).abs() < 0.5),
            "min-color" => v.parse::<i32>().ok().map(|n| 8 >= n),
            "max-color" => v.parse::<i32>().ok().map(|n| 8 <= n),
            "color" => v.parse::<i32>().ok().map(|n| 8 == n),
            "min-monochrome" => v.parse::<i32>().ok().map(|n| 0 >= n),
            "max-monochrome" => v.parse::<i32>().ok().map(|n| 0 <= n),
            "monochrome" => v.parse::<i32>().ok().map(|n| 0 == n),
            "min-device-pixel-ratio" | "-webkit-min-device-pixel-ratio" => {
                v.parse::<f32>().ok().map(|n| 1.0 >= n)
            }
            "max-device-pixel-ratio" | "-webkit-max-device-pixel-ratio" => {
                v.parse::<f32>().ok().map(|n| 1.0 <= n)
            }
            "prefers-color-scheme" => match v {
                "dark" => Some(vp.dark_mode),
                "light" => Some(!vp.dark_mode),
                _ => Some(false),
            },
            "prefers-reduced-motion" => match v {
                "reduce" => Some(vp.reduced_motion),
                "no-preference" => Some(!vp.reduced_motion),
                _ => Some(false),
            },
            "any-hover" | "hover" => match v {
                "hover" => Some(true),
                "none" => Some(false),
                _ => Some(false),
            },
            "any-pointer" | "pointer" => match v {
                "fine" => Some(true),
                "coarse" | "none" => Some(false),
                _ => Some(false),
            },
            "orientation" => match v {
                "landscape" => Some(vp.width > vp.height),
                "portrait" => Some(vp.height >= vp.width),
                _ => Some(false),
            },
            _ => None,
        }
    } else {
        // Boolean media features without `: value`
        match inner {
            "color" => Some(true),
            "monochrome" => Some(false),
            "prefers-reduced-motion" => Some(vp.reduced_motion),
            "grid" => Some(false),
            "any-hover" | "hover" => Some(true),
            "any-pointer" | "pointer" => Some(true),
            _ => None,
        }
    }
}
