//! Full CSS3 Selector Parser & Matcher (`querySelector`, `querySelectorAll`, cascade matching).

use crate::values::split_top_level_commas;
use ferrum_html::{Document, ElementData, NodeId, NodeKind};
use std::collections::{HashMap, HashSet};
mod relative;
pub use relative::RelativeSelector;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Specificity(pub u32, pub u32, pub u32);

impl Specificity {
    pub fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0, self.1 + rhs.1, self.2 + rhs.2)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractionState {
    pub hovered: HashSet<NodeId>,
    pub active: Option<NodeId>,
    pub focused: Option<NodeId>,
    pub visited_hrefs: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoElement {
    Before,
    After,
    Placeholder,
    WebkitScrollbar,
    WebkitProgressBar,
    WebkitProgressValue,
    WebkitMeterBar,
    WebkitMeterOptimumValue,
    WebkitMeterSuboptimumValue,
    WebkitMeterEvenLessGoodValue,
    FirstLetter,
    FirstLine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone)]
pub struct AttrMatcher {
    pub name: String,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
}

#[derive(Debug, Clone)]
pub enum PseudoClass {
    Root,
    Scope,
    Hover,
    Active,
    Focus,
    FocusWithin,
    Fullscreen,
    Modal,
    Open,
    PopoverOpen,
    Defined,
    Dir(bool),
    Link,
    Visited,
    PlaceholderShown,
    Checked,
    Disabled,
    Enabled,
    Valid,
    Invalid,
    Required,
    Optional,
    InRange,
    OutOfRange,
    Indeterminate,
    Empty,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Lang(String),
    Not(Vec<ComplexSelector>),
    Is(Vec<ComplexSelector>),
    Where(Vec<ComplexSelector>),
    Host(Vec<ComplexSelector>),
    HostContext(Vec<ComplexSelector>),
    Slotted(Vec<ComplexSelector>),
    Part(Vec<String>),
    Has(std::sync::Arc<[RelativeSelector]>),
    Unknown(String),
}

#[derive(Debug, Clone, Default)]
pub struct CompoundSelector {
    pub universal: bool,
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrMatcher>,
    pub pseudos: Vec<PseudoClass>,
}

#[derive(Debug, Clone)]
pub struct ComplexSelector {
    /// Stored left-to-right: `parts[0]` --`combinators[0]`--> `parts[1]` ...
    pub parts: Vec<CompoundSelector>,
    pub combinators: Vec<Combinator>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: Specificity,
}

pub fn parse_selector_list(input: &str) -> Result<Vec<ComplexSelector>, String> {
    parse_list(input, 0)
}

/// Each selector in a scope limit is relative to its root unless it already
/// names the root. Inspect parsed pseudos so a quoted ":scope" is just data.
pub(crate) fn parse_scope_limits(input: &str) -> Option<Vec<ComplexSelector>> {
    fn anchored(selector: &ComplexSelector) -> bool {
        selector.parts.iter().any(|part| part.pseudos.iter().any(|pseudo| match pseudo {
            PseudoClass::Scope => true,
            PseudoClass::Is(list) | PseudoClass::Where(list) | PseudoClass::Not(list)
            | PseudoClass::Host(list) | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => list.iter().any(anchored),
            PseudoClass::Has(list) => list.iter().any(|r| anchored(&r.selector)),
            _ => false,
        }))
    }
    let mut limits = Vec::new();
    for raw in crate::values::split_top_level_char(input, b',') {
        let mut selector = if raw.starts_with(['>', '+', '~']) {
            parse_complex_selector(&format!(":scope {raw}"), 0).ok()?
        } else {
            parse_complex_selector(raw, 0).ok()?
        };
        if !anchored(&selector) {
            selector.parts.insert(0, CompoundSelector {
                pseudos: vec![PseudoClass::Scope],
                ..CompoundSelector::default()
            });
            selector.combinators.insert(0, Combinator::Descendant);
        }
        limits.push(selector);
    }
    Some(limits)
}

fn is_supported_complex_selector(sel: &ComplexSelector) -> bool {
    sel.parts.iter().all(|part| {
        part.pseudos.iter().all(|ps| match ps {
            PseudoClass::Unknown(_) => false,
            PseudoClass::Not(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => {
                !list.is_empty() && list.iter().all(is_supported_complex_selector)
            }
            PseudoClass::Host(list) => list.iter().all(is_supported_complex_selector),
            PseudoClass::Has(list) => list
                .iter()
                .all(|r| is_supported_complex_selector(&r.selector)),
            // `:is()` and `:where()` take forgiving selector lists per Selectors 4.
            PseudoClass::Is(_) | PseudoClass::Where(_) => true,
            _ => true,
        })
    })
}

/// Evaluates a CSS Conditional Rules 4 `selector(<complex-selector>)` query.
/// Rejects selector lists (top-level commas) and unsupported pseudo-classes /
/// pseudo-elements that parse as `PseudoClass::Unknown`.
pub fn is_supported_selector(input: &str) -> bool {
    parse_complex_selector(input, 0).is_ok_and(|sel| is_supported_complex_selector(&sel))
}

fn parse_list(input: &str, depth: u8) -> Result<Vec<ComplexSelector>, String> {
    if depth > 32 {
        return Err("Too many nested selector functions".into());
    }
    let mut list = Vec::new();
    for part in split_top_level_commas(input) {
        if part.is_empty() {
            continue;
        }
        list.push(parse_complex_selector(part, depth)?);
    }
    if list.is_empty() {
        Err(String::from("Empty CSS selector"))
    } else {
        Ok(list)
    }
}

fn parse_forgiving_list(input: &str, depth: u8) -> Result<Vec<ComplexSelector>, String> {
    if depth > 32 {
        return Err("Too many nested selector functions".into());
    }
    let mut list = Vec::new();
    for part in split_top_level_commas(input) {
        if part.is_empty() {
            continue;
        }
        if let Ok(sel) = parse_complex_selector(part, depth) {
            list.push(sel);
        }
    }
    Ok(list)
}

fn trim_selector_keep_escaped_ws(s: &str) -> &str {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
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

fn parse_complex_selector(raw: &str, depth: u8) -> Result<ComplexSelector, String> {
    let s = trim_selector_keep_escaped_ws(raw);
    if s.is_empty() {
        return Err(String::from("Empty selector"));
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut parts = Vec::new();
    let mut combinators = Vec::new();
    let mut pseudo_element = None;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        if parts.len() >= 128 {return Err("Selector is too long".into())}
        let (compound, pe, next_i) = parse_compound(s, i, depth)?;
        if pe.is_some() {
            pseudo_element = pe;
        }
        parts.push(compound);
        i = next_i;

        let mut saw_space = false;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            saw_space = true;
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let comb = match bytes[i] {
            b'>' => {
                i += 1;
                Combinator::Child
            }
            b'+' => {
                i += 1;
                Combinator::NextSibling
            }
            b'~' => {
                i += 1;
                Combinator::SubsequentSibling
            }
            _ if saw_space => Combinator::Descendant,
            _ => return Err(format!("Unexpected token in selector: '{}'", &s[i..])),
        };
        combinators.push(comb);
    }

    if parts.is_empty() || parts.len() != combinators.len() + 1 {
        return Err(format!("Malformed selector: '{raw}'"));
    }

    let mut spec = Specificity::default();
    for p in &parts {
        spec = spec.add(compound_specificity(p));
    }
    if pseudo_element.is_some() {
        spec.2 += 1;
    }

    Ok(ComplexSelector {
        parts,
        combinators,
        pseudo_element,
        specificity: spec,
    })
}

fn compound_specificity(c: &CompoundSelector) -> Specificity {
    let mut a = if c.id.is_some() { 1 } else { 0 };
    let mut b = (c.classes.len() + c.attrs.len()) as u32;
    let mut d = if c.tag.is_some() { 1 } else { 0 };

    for ps in &c.pseudos {
        match ps {
            PseudoClass::Where(_) => {}
            PseudoClass::Part(_) => d += 1,
            PseudoClass::Host(inner) | PseudoClass::HostContext(inner) | PseudoClass::Slotted(inner) => {
                if matches!(ps, PseudoClass::Slotted(_)) { d += 1 } else { b += 1 }
                if let Some(max_s) = inner.iter().map(|x| x.specificity).max(){
                    a += max_s.0;
                    b += max_s.1;
                    d += max_s.2;
                }
            }
            PseudoClass::Has(inner) => {
                if let Some(max_s) = inner.iter().map(|x| x.selector.specificity).max() {
                    a += max_s.0;
                    b += max_s.1;
                    d += max_s.2;
                }
            }
            PseudoClass::Not(inner) | PseudoClass::Is(inner) => {
                if let Some(max_s) = inner.iter().map(|x| x.specificity).max() {
                    a += max_s.0;
                    b += max_s.1;
                    d += max_s.2;
                }
            }
            _ => b += 1,
        }
    }
    Specificity(a, b, d)
}

fn parse_compound(
    s: &str,
    mut i: usize,
    depth: u8,
) -> Result<(CompoundSelector, Option<PseudoElement>, usize), String> {
    let bytes = s.as_bytes();
    let start_i = i;
    let nested = |value: &str| parse_list(value, depth+1);
    let argument = |value: &str| {
        let selectors = nested(value)?;
        if selectors.len() != 1 || selectors[0].parts.len() != 1 || selectors[0].pseudo_element.is_some() {
            return Err(String::from("Expected a compound selector"));
        }
        Ok(selectors)
    };
    let mut comp = CompoundSelector::default();
    let mut pseudo_el = None;

    if i < bytes.len() && bytes[i] == b'*' {
        comp.universal = true;
        i += 1;
    } else if i < bytes.len() && is_ident_start(bytes[i]) {
        let (ident, next) = read_ident(s, i);
        comp.tag = Some(ident.to_ascii_lowercase());
        i = next;
    }

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                i += 1;
                let (id, next) = read_ident(s, i);
                if id.is_empty() {
                    return Err(String::from("Empty #id selector"));
                }
                comp.id = Some(id);
                i = next;
            }
            b'.' => {
                i += 1;
                let (cls, next) = read_ident(s, i);
                if cls.is_empty() {
                    return Err(String::from("Empty .class selector"));
                }
                comp.classes.push(cls);
                i = next;
            }
            b'[' => {
                i += 1;
                let attr_start = i;
                let mut quote: Option<u8> = None;
                let mut found_close = None;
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
                    } else if b == b'"' || b == b'\'' {
                        quote = Some(b);
                    } else if b == b']' {
                        found_close = Some(i);
                        break;
                    }
                    i += 1;
                }
                let close_pos = found_close
                    .ok_or_else(|| String::from("Unclosed attribute selector '['"))?;
                let inner = s[attr_start..close_pos].trim();
                i = close_pos + 1;
                comp.attrs.push(parse_attr_matcher(inner)?);
            }
            b':' => {
                let double_colon = i + 1 < bytes.len() && bytes[i + 1] == b':';
                i += if double_colon { 2 } else { 1 };
                let (name, mut next) = read_ident(s, i);
                let lname = name.to_ascii_lowercase();

                if double_colon && matches!(lname.as_str(), "placeholder" | "-webkit-input-placeholder" | "-moz-placeholder") {
                    pseudo_el = Some(PseudoElement::Placeholder);
                    i = next;
                    continue;
                }
                if double_colon && lname == "-webkit-scrollbar" && next == s.len() && pseudo_el.is_none() {
                    pseudo_el = Some(PseudoElement::WebkitScrollbar);
                    i = next;
                    continue;
                }
                if double_colon {
                    let form_pseudo = match lname.as_str() {
                        "-webkit-progress-bar" => Some(PseudoElement::WebkitProgressBar),
                        "-webkit-progress-value" => Some(PseudoElement::WebkitProgressValue),
                        "-webkit-meter-bar" => Some(PseudoElement::WebkitMeterBar),
                        "-webkit-meter-optimum-value" => Some(PseudoElement::WebkitMeterOptimumValue),
                        "-webkit-meter-suboptimum-value" => Some(PseudoElement::WebkitMeterSuboptimumValue),
                        "-webkit-meter-even-less-good-value" => Some(PseudoElement::WebkitMeterEvenLessGoodValue),
                        _ => None,
                    };
                    if let Some(pe) = form_pseudo {
                        pseudo_el = Some(pe);
                        i = next;
                        continue;
                    }
                }
                if lname == "before" {
                    pseudo_el = Some(PseudoElement::Before);
                    i = next;
                    continue;
                }
                if lname == "after" {
                    pseudo_el = Some(PseudoElement::After);
                    i = next;
                    continue;
                }
                if lname == "first-letter" {
                    pseudo_el = Some(PseudoElement::FirstLetter);
                    i = next;
                    continue;
                }
                if lname == "first-line" {
                    pseudo_el = Some(PseudoElement::FirstLine);
                    i = next;
                    continue;
                }
                if double_colon && matches!(lname.as_str(),"slotted"|"part") && bytes.get(next) == Some(&b'(') {
                    let (inner,after)=read_balanced_parens(s,next)?;
                    i=after;
                    if lname=="slotted"{
                        comp.pseudos.push(PseudoClass::Slotted(argument(inner)?));
                    }else{
                        let names: Vec<_> = inner.split_ascii_whitespace().map(str::to_owned).collect();
                        if names.is_empty() {return Err("Expected a part name".into())}
                        comp.pseudos.push(PseudoClass::Part(names));
                    }
                    continue;
                }
                if double_colon {
                    // Unsupported pseudo-elements must not match the originating element.
                    comp.pseudos.push(PseudoClass::Unknown(lname));
                    if next < bytes.len() && bytes[next] == b'(' {
                        let (_, after_paren) = read_balanced_parens(s, next)?;
                        next = after_paren;
                    }
                    i = next;
                    continue;
                }

                let arg = if next < bytes.len() && bytes[next] == b'(' {
                    let (inner, after) = read_balanced_parens(s, next)?;
                    next = after;
                    Some(inner)
                } else {
                    None
                };
                i = next;

                let pc = match (lname.as_str(), arg) {
                    ("root", None) => PseudoClass::Root,
                    ("scope", None) => PseudoClass::Scope,
                    ("host",None)=>PseudoClass::Host(Vec::new()),
                    ("host",Some(inner))=>PseudoClass::Host(argument(inner)?),
                    ("host-context",Some(inner))=>PseudoClass::HostContext(argument(inner)?),
                    ("hover", None) => PseudoClass::Hover,
                    ("active", None) => PseudoClass::Active,
                    ("focus" | "focus-visible", None) => PseudoClass::Focus,
                    ("focus-within", None) => PseudoClass::FocusWithin,
                    ("fullscreen", None) => PseudoClass::Fullscreen,
                    ("modal", None) => PseudoClass::Modal,
                    ("open", None) => PseudoClass::Open,
                    ("popover-open", None) => PseudoClass::PopoverOpen,
                    ("defined", None) => PseudoClass::Defined,
                    ("dir", Some(expr)) => {
                        let d = expr.trim().to_ascii_lowercase();
                        match d.as_str() {
                            "rtl" => PseudoClass::Dir(true),
                            "ltr" => PseudoClass::Dir(false),
                            _ => PseudoClass::Unknown(format!("dir({d})")),
                        }
                    }
                    ("link", None) | ("any-link", None) => PseudoClass::Link,
                    ("visited", None) => PseudoClass::Visited,
                    ("placeholder-shown", None) => PseudoClass::PlaceholderShown,
                    ("checked", None) => PseudoClass::Checked,
                    ("disabled", None) => PseudoClass::Disabled,
                    ("enabled", None) => PseudoClass::Enabled,
                    ("valid", None) => PseudoClass::Valid,
                    ("invalid", None) => PseudoClass::Invalid,
                    ("required", None) => PseudoClass::Required,
                    ("optional", None) => PseudoClass::Optional,
                    ("in-range", None) => PseudoClass::InRange,
                    ("out-of-range", None) => PseudoClass::OutOfRange,
                    ("indeterminate", None) => PseudoClass::Indeterminate,
                    ("empty", None) => PseudoClass::Empty,
                    ("first-child", None) => PseudoClass::FirstChild,
                    ("last-child", None) => PseudoClass::LastChild,
                    ("only-child", None) => PseudoClass::OnlyChild,
                    ("first-of-type", None) => PseudoClass::FirstOfType,
                    ("last-of-type", None) => PseudoClass::LastOfType,
                    ("only-of-type", None) => PseudoClass::OnlyOfType,
                    ("nth-child", Some(expr)) => {
                        let (a, b) = parse_nth_expr(expr)?;
                        PseudoClass::NthChild(a, b)
                    }
                    ("nth-last-child", Some(expr)) => {
                        let (a, b) = parse_nth_expr(expr)?;
                        PseudoClass::NthLastChild(a, b)
                    }
                    ("nth-of-type", Some(expr)) => {
                        let (a, b) = parse_nth_expr(expr)?;
                        PseudoClass::NthOfType(a, b)
                    }
                    ("nth-last-of-type", Some(expr)) => {
                        let (a, b) = parse_nth_expr(expr)?;
                        PseudoClass::NthLastOfType(a, b)
                    }
                    ("lang", Some(expr)) => {
                        let lang = expr
                            .trim()
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_ascii_lowercase();
                        PseudoClass::Lang(lang)
                    }
                    ("not", Some(inner)) => PseudoClass::Not(nested(inner)?),
                    ("is" | "matches" | "-webkit-any" | "-moz-any", Some(inner)) => {
                        PseudoClass::Is(parse_forgiving_list(inner, depth + 1)?)
                    }
                    ("where", Some(inner)) => {
                        PseudoClass::Where(parse_forgiving_list(inner, depth + 1)?)
                    }
                    ("has", Some(inner)) => PseudoClass::Has(relative::parse(inner,depth+1)?),
                    _ => PseudoClass::Unknown(lname),
                };
                comp.pseudos.push(pc);
            }
            _ => break,
        }
    }

    if i == start_i {
        return Err(format!("Expected compound selector at '{}'", &s[i..]));
    }
    Ok((comp, pseudo_el, i))
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'-' || b == b'\\' || b >= 0x80
}

fn is_ident_char(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

fn read_ident(s: &str, mut i: usize) -> (String, usize) {
    let bytes = s.as_bytes();
    let mut out = String::new();
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            // CSS hex escape: 1..=6 hex digits + optional single trailing whitespace
            let hex_start = i;
            let mut hex_count = 0usize;
            while i < bytes.len() && hex_count < 6 && bytes[i].is_ascii_hexdigit() {
                i += 1;
                hex_count += 1;
            }
            if hex_count > 0 {
                if let Ok(cp) = u32::from_str_radix(&s[hex_start..i], 16) {
                    let ch = if cp == 0 {
                        '\u{FFFD}'
                    } else {
                        char::from_u32(cp).unwrap_or('\u{FFFD}')
                    };
                    out.push(ch);
                }
                // Consume optional single trailing whitespace per CSS Syntax §4.3.7
                if i < bytes.len() && bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else if i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
                    i += 1;
                }
            } else {
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        } else if is_ident_char(bytes[i]) {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, i)
}

fn read_balanced_parens(s: &str, open_idx: usize) -> Result<(&str, usize), String> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    for (off, &b) in bytes[open_idx..].iter().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Ok((&s[open_idx + 1..open_idx + off], open_idx + off + 1));
            }
        }
    }
    Err(String::from("Unclosed '(' in pseudo-class selector"))
}

fn parse_attr_matcher(inner: &str) -> Result<AttrMatcher, String> {
    for (tok, op) in [
        ("~=", AttrOp::Includes),
        ("|=", AttrOp::DashMatch),
        ("^=", AttrOp::Prefix),
        ("$=", AttrOp::Suffix),
        ("*=", AttrOp::Substring),
        ("=", AttrOp::Equals),
    ] {
        if let Some((lhs, rhs)) = inner.split_once(tok) {
            let name = lhs.trim().to_ascii_lowercase();
            let mut val_part = rhs.trim();
            let mut ci = false;
            if let Some(stripped) = val_part.strip_suffix(" i").or_else(|| val_part.strip_suffix(" I")) {
                ci = true;
                val_part = stripped.trim();
            }
            let val = if (val_part.starts_with('"') && val_part.ends_with('"') && val_part.len() >= 2)
                || (val_part.starts_with('\'') && val_part.ends_with('\'') && val_part.len() >= 2)
            {
                let inner_q = &val_part[1..val_part.len() - 1];
                let mut out = String::with_capacity(inner_q.len());
                let mut k = 0usize;
                let qb = inner_q.as_bytes();
                while k < qb.len() {
                    if qb[k] == b'\\' && k + 1 < qb.len() {
                        k += 1;
                        let ch = inner_q[k..].chars().next().unwrap();
                        out.push(ch);
                        k += ch.len_utf8();
                    } else {
                        let ch = inner_q[k..].chars().next().unwrap();
                        out.push(ch);
                        k += ch.len_utf8();
                    }
                }
                out
            } else {
                // CSS2.1 §5.8: unquoted attribute value must be a single valid CSS IDENT
                // (escapes like `second\ two` are valid; unescaped spaces like `second two` are invalid).
                let (ident, next_i) = read_ident(val_part, 0);
                if next_i != val_part.len() || ident.is_empty() {
                    return Err(format!("Invalid unquoted attribute selector value: '{val_part}'"));
                }
                ident
            };
            return Ok(AttrMatcher {
                name,
                op,
                value: val,
                case_insensitive: ci,
            });
        }
    }

    Ok(AttrMatcher {
        name: inner.trim().to_ascii_lowercase(),
        op: AttrOp::Exists,
        value: String::new(),
        case_insensitive: false,
    })
}

fn parse_nth_expr(raw: &str) -> Result<(i32, i32), String> {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if clean == "odd" {
        return Ok((2, 1));
    }
    if clean == "even" {
        return Ok((2, 0));
    }
    if let Some((a_part, b_part)) = clean.split_once('n') {
        let a = match a_part {
            "" | "+" => 1,
            "-" => -1,
            other => other.parse::<i32>().map_err(|_| String::from("Invalid nth-child a"))?,
        };
        let b = if b_part.is_empty() {
            0
        } else {
            b_part.parse::<i32>().map_err(|_| String::from("Invalid nth-child b"))?
        };
        Ok((a, b))
    } else {
        let b = clean
            .parse::<i32>()
            .map_err(|_| String::from("Invalid nth-child index"))?;
        Ok((0, b))
    }
}

pub fn matches_complex(
    doc: &Document,
    node: NodeId,
    sel: &ComplexSelector,
    state: &InteractionState,
) -> bool {
    matches_scoped(doc, node, sel, state, None, None)
}

/// Selectors are matched inside their own tree. A host is featureless from
/// inside its shadow tree except for the explicit host pseudo-classes.
/// For ::slotted and ::part, node is the slot/host, subject the projected node.
#[derive(Clone, Copy, Default)]
pub(crate) struct Scope {
    query: Option<NodeId>,
    host: Option<NodeId>,
    subject: Option<NodeId>,
}
pub(crate) fn matches_scoped(
    doc: &Document, node: NodeId, sel: &ComplexSelector, state: &InteractionState,
    host: Option<NodeId>, subject: Option<NodeId>
) -> bool {
    matches_step(doc, node, sel, sel.parts.len() - 1, state, Scope{host,subject,query:None})
}

/// A limit excludes its subtree only from the scope instance rooted at
/// the element against which that limit matched (CSS Cascade 6).
pub(crate) fn matches_limited_scope(
    doc: &Document, node: NodeId, selector: &ComplexSelector, state: &InteractionState,
    host: Option<NodeId>, subject: Option<NodeId>, sheet: &crate::Stylesheet, mut id: usize,
) -> bool {
    // At the innermost level the selector targets the original element.
    // At each enclosing level it targets an eligible inner scope root.
    // Only nested limits require storing candidates.
    let mut selectors = std::slice::from_ref(selector);
    let mut inner = Vec::new();
    loop {
        let rule = &sheet.scope_limits[id];
        let includes = |root| {
            let scope = Scope { host, subject: None, query: Some(root) };
            let matches = |target, projected| selectors.iter().any(|s| {
                matches_step(doc, target, s, s.parts.len() - 1, state, Scope { subject: projected, ..scope })
            });
            let selected = if inner.is_empty() {
                matches(node, subject)
            } else {
                inner.iter().any(|&target| matches(target, None))
            };
            if !selected {
                return false;
            }
            let mut current = node;
            while current != root {
                if rule.stops.iter().any(|s| matches_step(doc, current, s, s.parts.len() - 1, state, scope)) {
                    return false;
                }
                let Some(parent) = doc.nodes[current.0].parent else { break; };
                current = parent;
            }
            true
        };
        if rule.roots.is_empty() {
            return includes(doc.document_element().unwrap_or(node));
        }
        let mut ancestors = std::iter::successors(Some(node), |n| doc.nodes[n.0].parent);
        let Some(outer) = rule.outer else {
            return ancestors.any(|root| {
                rule.roots.iter().any(|s| matches_scoped(doc, root, s, state, host, None))
                    && includes(root)
            });
        };
        let candidates: Vec<_> = ancestors.filter(|&root| includes(root)).collect();
        if candidates.is_empty() {
            return false;
        }
        inner = candidates;
        selectors = &rule.roots;
        id = outer;
    }
}
impl CompoundSelector {
    pub(crate) fn selects_host(&self) -> bool {
        self.pseudos.iter().any(|p|matches!(p,PseudoClass::Host(_)|PseudoClass::HostContext(_)))
    }
    pub(crate) fn projects_slot(&self) -> bool {
        self.pseudos.iter().any(|p|matches!(p,PseudoClass::Slotted(_)))
    }
    pub(crate) fn projects_part(&self) -> bool {
        self.pseudos.iter().any(|p|matches!(p,PseudoClass::Part(_)))
    }
}

fn matches_step(
    doc: &Document,
    node: NodeId,
    sel: &ComplexSelector,
    idx: usize,
    state: &InteractionState,
    scope: Scope,
) -> bool {
    let node = if doc.has_shadow_trees() && let Some(root)=doc.shadow(node){
        if scope.host!=Some(root.host) || !sel.parts[idx].selects_host() {return false}
        root.host
    } else {node};
    if Some(node)==scope.host && (idx!=0 || !sel.parts[idx].selects_host()) {return false}
    let Some(el) = doc.as_element(node) else {
        return false;
    };
    if !matches_compound(doc, node, el, &sel.parts[idx], state, scope) {
        return false;
    }
    if idx == 0 {
        return true;
    }

    let comb = sel.combinators[idx - 1];
    match comb {
        Combinator::Child => {
            if let Some(parent) = doc.nodes[node.0].parent {
                matches_step(doc, parent, sel, idx - 1, state, scope)
            } else {
                false
            }
        }
        Combinator::Descendant => {
            let mut cur = doc.nodes[node.0].parent;
            while let Some(p) = cur {
                if matches_step(doc, p, sel, idx - 1, state, scope) {
                    return true;
                }
                cur = doc.nodes[p.0].parent;
            }
            false
        }
        Combinator::NextSibling => {
            if let Some(prev_el) = prev_element_sibling(doc, node) {
                matches_step(doc, prev_el, sel, idx - 1, state, scope)
            } else {
                false
            }
        }
        Combinator::SubsequentSibling => {
            let mut cur = prev_element_sibling(doc, node);
            while let Some(prev_el) = cur {
                if matches_step(doc, prev_el, sel, idx - 1, state, scope) {
                    return true;
                }
                cur = prev_element_sibling(doc, prev_el);
            }
            false
        }
    }
}

fn prev_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.nodes[node.0].prev_sibling;
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            return Some(id);
        }
        cur = doc.nodes[id.0].prev_sibling;
    }
    None
}

fn next_element_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut cur = doc.nodes[node.0].next_sibling;
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            return Some(id);
        }
        cur = doc.nodes[id.0].next_sibling;
    }
    None
}

fn matches_compound(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    comp: &CompoundSelector,
    state: &InteractionState,
    scope: Scope,
) -> bool {
    if let Some(tag) = &comp.tag {
        if &el.tag_name != tag {
            return false;
        }
    }
    if let Some(id) = &comp.id {
        if el.id.as_ref() != Some(id) {
            return false;
        }
    }
    for cls in &comp.classes {
        if !el.has_class(cls) {
            return false;
        }
    }
    for attr in &comp.attrs {
        if !matches_attr(el, attr) {
            return false;
        }
    }
    let mut current = node;
    let mut element = el;
    for ps in &comp.pseudos {
        match ps {
            PseudoClass::Host(list) | PseudoClass::HostContext(list) => {
                if scope.host != Some(current) {return false}
                let matches = |n| list.is_empty() || list.iter().any(|s| matches_complex(doc,n,s,state));
                if !matches(current){
                    if !matches!(ps,PseudoClass::HostContext(_)){return false}
                    let mut ancestor=current;
                    loop {
                        let Some(next) = doc.nodes[ancestor.0].parent.or_else(||doc.shadow(ancestor).map(|s|s.host)) else {return false};
                        if matches(next){break}
                        ancestor=next;
                    }
                }
            }
            PseudoClass::Slotted(_) | PseudoClass::Part(_) => {
                let Some(subject)=scope.subject else{return false};
                let Some(projected)=doc.as_element(subject) else{return false};
                let selected=match ps {
                    PseudoClass::Slotted(list)=>doc.is_slot(current) && list.iter().any(|s|matches_complex(doc,subject,s,state)),
                    PseudoClass::Part(names)=>projected.get_attr("part").is_some_and(|value|
                        names.iter().all(|name|value.split_ascii_whitespace().any(|word|word==name))),
                    _=>false,
                };
                if !selected{return false}
                current=subject;
                element=projected;
            }
            _ if !matches_pseudo(doc,current,element,ps,state,scope)=> return false,
            _=>{}
        }
    }
    true
}

fn matches_attr(el: &ElementData, m: &AttrMatcher) -> bool {
    let Some(raw_val) = el.get_attr(&m.name) else {
        return false;
    };
    if m.op == AttrOp::Exists {
        return true;
    }
    let (val_cow, pat_cow);
    let (val, pat) = if m.case_insensitive {
        val_cow = raw_val.to_ascii_lowercase();
        pat_cow = m.value.to_ascii_lowercase();
        (val_cow.as_str(), pat_cow.as_str())
    } else {
        (raw_val, m.value.as_str())
    };

    match m.op {
        AttrOp::Exists => true,
        AttrOp::Equals => val == pat,
        AttrOp::Includes => !pat.is_empty() && val.split_whitespace().any(|w| w == pat),
        AttrOp::DashMatch => val == pat || (val.starts_with(pat) && val.as_bytes().get(pat.len()) == Some(&b'-')),
        AttrOp::Prefix => !pat.is_empty() && val.starts_with(pat),
        AttrOp::Suffix => !pat.is_empty() && val.ends_with(pat),
        AttrOp::Substring => !pat.is_empty() && val.contains(pat),
    }
}

fn is_active_or_ancestor(doc: &Document, node: NodeId, active: NodeId) -> bool {
    let mut cur = Some(active);
    let mut hops = 0usize;
    while let Some(id) = cur {
        if id == node {
            return true;
        }
        hops += 1;
        if hops > doc.nodes.len() {
            break;
        }
        cur = doc
            .assigned_slot(id)
            .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(id).map(|s| s.host));
    }
    false
}

/// Returns whether `node` matches `:focus`: the focused node itself, or a
/// shadow host whose shadow root delegates focus (`delegatesFocus`) while the
/// focused node lies inside that shadow tree.
pub(crate) fn node_is_focused(doc: &Document, node: NodeId, focused: Option<NodeId>) -> bool {
    let Some(focused) = focused else {
        return false;
    };
    if focused == node {
        return true;
    }
    let Some(root) = doc.shadow_root(node) else {
        return false;
    };
    doc.shadow(root).is_some_and(|shadow| shadow.delegates_focus)
        && doc.inside_tree(focused, root)
}

/// Composed inclusive ancestor chain starting at `node`, crossing shadow-root →
/// host boundaries and `<slot>` assignments (for `:focus-within` ancestry).
pub(crate) fn composed_focus_chain(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let mut chain = vec![node];
    let mut cur = node;
    let limit = doc.nodes.len().saturating_add(8);
    for _ in 0..limit {
        let Some(next) = doc
            .assigned_slot(cur)
            .or_else(|| doc.nodes.get(cur.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(cur).map(|shadow| shadow.host))
        else {
            break;
        };
        if next == cur {
            break;
        }
        chain.push(next);
        cur = next;
    }
    chain
}

/// Returns whether `node` matches `:focus-within`: it is the focused node or
/// one of its composed ancestors (through slots and shadow-root hosts).
pub(crate) fn node_is_focus_within(doc: &Document, node: NodeId, focused: Option<NodeId>) -> bool {
    let Some(focused) = focused else {
        return false;
    };
    let mut cur = focused;
    let limit = doc.nodes.len().saturating_add(8);
    for _ in 0..limit {
        if cur == node {
            return true;
        }
        let Some(next) = doc
            .assigned_slot(cur)
            .or_else(|| doc.nodes.get(cur.0).and_then(|n| n.parent))
            .or_else(|| doc.shadow(cur).map(|shadow| shadow.host))
        else {
            return false;
        };
        if next == cur {
            return false;
        }
        cur = next;
    }
    false
}

fn matches_pseudo(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    ps: &PseudoClass,
    state: &InteractionState,
    scope: Scope,
) -> bool {
    let parent_is_el = doc.nodes[node.0]
        .parent
        .is_some_and(|p| matches!(doc.nodes[p.0].kind, NodeKind::Element(_) | NodeKind::DocumentFragment));
    match ps {
        PseudoClass::Scope => scope.query.or_else(||doc.document_element()) == Some(node),
        PseudoClass::Root => {
            doc.document_element() == Some(node)
                || doc.nodes[node.0]
                    .parent
                    .is_some_and(|p| matches!(doc.nodes[p.0].kind, NodeKind::Document))
        }
        PseudoClass::Hover => state.hovered.contains(&node),
        PseudoClass::Active => state
            .active
            .is_some_and(|active| is_active_or_ancestor(doc, node, active)),
        PseudoClass::Focus => node_is_focused(doc, node, state.focused),
        PseudoClass::Fullscreen => doc.fullscreen.contains(&node)
            || doc.shadow_root(node).is_some()
                && doc
                    .fullscreen
                    .iter()
                    .any(|&top| doc.retarget(top, Some(node)) == Some(node)),
        PseudoClass::Modal => doc.is_modal_dialog(node),
        PseudoClass::Open => {
            matches!(el.tag_name.as_str(), "dialog" | "details") && el.get_attr("open").is_some()
        }
        PseudoClass::PopoverOpen => false,
        PseudoClass::Defined => doc.is_defined_element(node),
        PseudoClass::Dir(want_rtl) => {
            let mut is_rtl = false;
            let mut cur = Some(node);
            while let Some(id) = cur {
                if let Some(ce) = doc.as_element(id)
                    && let Some(dir) = ce.get_attr("dir")
                {
                    let d = dir.trim().to_ascii_lowercase();
                    if d == "rtl" {
                        is_rtl = true;
                        break;
                    } else if d == "ltr" {
                        is_rtl = false;
                        break;
                    }
                }
                cur = doc.nodes[id.0]
                    .parent
                    .or_else(|| doc.shadow(id).map(|s| s.host));
            }
            is_rtl == *want_rtl
        }
        PseudoClass::FocusWithin => node_is_focus_within(doc, node, state.focused),
        PseudoClass::Link => {
            el.tag_name == "a"
                && el
                    .get_attr("href")
                    .map(|h| !state.visited_hrefs.contains(h))
                    .unwrap_or(false)
        }
        PseudoClass::Visited => {
            el.tag_name == "a"
                && el
                    .get_attr("href")
                    .map(|h| state.visited_hrefs.contains(h))
                    .unwrap_or(false)
        }
        PseudoClass::PlaceholderShown => el.input_value.is_empty()
            && el.get_attr("placeholder").is_some()
            && el.is_text_control(),
        PseudoClass::Checked => match el.tag_name.as_str() {
            "input" => match control_kind_string(el).as_str() {
                // Chrome 159: an indeterminate checkbox does not match
                // `:checked` even while its checkedness is true; a checked
                // radio with the indeterminate property does match.
                "checkbox" => el.checked && !el.indeterminate,
                "radio" => el.checked,
                _ => false,
            },
            "option" => el.selected,
            _ => false,
        },
        PseudoClass::Disabled => is_form_enableable(el) && is_actually_disabled(doc, node, el),
        PseudoClass::Enabled => is_form_enableable(el) && !is_actually_disabled(doc, node, el),
        PseudoClass::Required => required_matches(el),
        PseudoClass::Optional => {
            matches!(el.tag_name.as_str(), "input" | "select" | "textarea" | "button")
                && !required_matches(el)
        }
        PseudoClass::Valid => matches_choice_state(doc, node, el).is_some_and(|valid| valid),
        PseudoClass::Invalid => matches_choice_state(doc, node, el).is_some_and(|valid| !valid),
        PseudoClass::InRange => range_state(doc, node, el).is_some_and(|(in_range, _)| in_range),
        PseudoClass::OutOfRange => range_state(doc, node, el).is_some_and(|(_, out)| out),
        PseudoClass::Indeterminate => indeterminate_matches(doc, node, el),
        PseudoClass::Empty => doc.children(node).into_iter().all(|c| match &doc.nodes[c.0].kind {
            NodeKind::Comment(_) => true,
            NodeKind::Text(t) => t.is_empty(),
            _ => false,
        }),
        PseudoClass::FirstChild => parent_is_el && prev_element_sibling(doc, node).is_none(),
        PseudoClass::LastChild => parent_is_el && next_element_sibling(doc, node).is_none(),
        PseudoClass::OnlyChild => {
            parent_is_el
                && prev_element_sibling(doc, node).is_none()
                && next_element_sibling(doc, node).is_none()
        }
        PseudoClass::FirstOfType => {
            if !parent_is_el {
                return false;
            }
            let mut cur = prev_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    return false;
                }
                cur = prev_element_sibling(doc, sib);
            }
            true
        }
        PseudoClass::LastOfType => {
            if !parent_is_el {
                return false;
            }
            let mut cur = next_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    return false;
                }
                cur = next_element_sibling(doc, sib);
            }
            true
        }
        PseudoClass::OnlyOfType => {
            if !parent_is_el {
                return false;
            }
            let mut cur = prev_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    return false;
                }
                cur = prev_element_sibling(doc, sib);
            }
            let mut cur = next_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    return false;
                }
                cur = next_element_sibling(doc, sib);
            }
            true
        }
        PseudoClass::NthChild(a, b) => {
            if !parent_is_el {
                return false;
            }
            let mut index = 1i32;
            let mut cur = prev_element_sibling(doc, node);
            while let Some(sib) = cur {
                index += 1;
                cur = prev_element_sibling(doc, sib);
            }
            matches_an_plus_b(index, *a, *b)
        }
        PseudoClass::NthLastChild(a, b) => {
            if !parent_is_el {
                return false;
            }
            let mut index = 1i32;
            let mut cur = next_element_sibling(doc, node);
            while let Some(sib) = cur {
                index += 1;
                cur = next_element_sibling(doc, sib);
            }
            matches_an_plus_b(index, *a, *b)
        }
        PseudoClass::NthOfType(a, b) => {
            if !parent_is_el {
                return false;
            }
            let mut index = 1i32;
            let mut cur = prev_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    index += 1;
                }
                cur = prev_element_sibling(doc, sib);
            }
            matches_an_plus_b(index, *a, *b)
        }
        PseudoClass::NthLastOfType(a, b) => {
            if !parent_is_el {
                return false;
            }
            let mut index = 1i32;
            let mut cur = next_element_sibling(doc, node);
            while let Some(sib) = cur {
                if doc.as_element(sib).map(|e| &e.tag_name) == Some(&el.tag_name) {
                    index += 1;
                }
                cur = next_element_sibling(doc, sib);
            }
            matches_an_plus_b(index, *a, *b)
        }
        PseudoClass::Lang(target) => {
            if target.is_empty() {
                return false;
            }
            let mut cur = Some(node);
            while let Some(id) = cur {
                if let Some(ce) = doc.as_element(id) {
                    if let Some(raw_lang) = ce.get_attr("lang").or_else(|| ce.get_attr("xml:lang")) {
                        let low = raw_lang.trim().to_ascii_lowercase();
                        return low == *target
                            || (low.starts_with(target.as_str())
                                && low.as_bytes().get(target.len()) == Some(&b'-'));
                    }
                }
                cur = doc.nodes[id.0].parent;
            }
            false
        }
        PseudoClass::Not(list) => !list
            .iter()
            .any(|s| s.pseudo_element.is_none() && matches_step(doc, node, s, s.parts.len()-1, state,scope)),
        PseudoClass::Is(list) | PseudoClass::Where(list) => list
            .iter()
            .any(|s| s.pseudo_element.is_none() && matches_step(doc, node, s, s.parts.len()-1, state,scope)),
        PseudoClass::Has(selectors) => selectors.iter().any(|s|s.matches(doc,node,state,scope)),
        PseudoClass::Host(_) | PseudoClass::HostContext(_) | PseudoClass::Slotted(_) |
        PseudoClass::Part(_) | PseudoClass::Unknown(_) => false,
    }
}

fn is_form_enableable(el: &ElementData) -> bool {
    // Every input type is enableable, including `hidden` (Chrome 159:
    // `<input type=hidden disabled>` matches `:disabled`).
    match el.tag_name.as_str() {
        "button" | "select" | "textarea" | "optgroup" | "option" | "fieldset" | "input" => true,
        _ => false,
    }
}

/// HTML "actually disabled" (HTML Standard §4.10.18 "Disabled elements"),
/// matched within the element's own tree (a shadow tree does not inherit a
/// disabled fieldset/select state from across its host; Chrome 159
/// measurement: a light `<fieldset disabled>` does not disable a shadow-tree
/// input, while a fieldset inside the same shadow tree does).
fn is_actually_disabled(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if el.disabled {
        return true;
    }
    // `option` is disabled by its own/optgroup attribute or the nearest
    // ancestor select being disabled; `optgroup` by the same nearest select.
    let select_disabled = matches!(el.tag_name.as_str(), "option" | "optgroup")
        && doc.ancestors(node).into_iter().any(|anc| {
            doc.as_element(anc).is_some_and(|e| {
                if e.tag_name == "select" {
                    e.disabled || is_disabled_by_fieldset(doc, anc)
                } else {
                    false
                }
            })
        });
    if select_disabled {
        return true;
    }
    if el.tag_name == "option" {
        let optgroup_disabled = doc.ancestors(node).into_iter().find_map(|anc| {
            let e = doc.as_element(anc)?;
            if e.tag_name == "optgroup" {
                Some(e.disabled)
            } else if e.tag_name == "select" {
                None
            } else {
                None
            }
        });
        if optgroup_disabled == Some(true) {
            return true;
        }
    }
    is_disabled_by_fieldset(doc, node)
}

/// True when `node` is a descendant of a disabled `<fieldset>` in its own
/// tree and not inside that fieldset's first `<legend>` child. Applies to
/// form controls and to nested fieldsets (HTML's "disabled fieldset").
fn is_disabled_by_fieldset(doc: &Document, node: NodeId) -> bool {
    let ancestors = doc.ancestors(node);
    for &ancestor in &ancestors {
        let Some(fs) = doc.as_element(ancestor) else {
            continue;
        };
        if fs.tag_name != "fieldset" || !fs.disabled {
            continue;
        }
        let legend = doc.children(ancestor).into_iter().find(|&child| {
            doc.as_element(child)
                .is_some_and(|e| e.tag_name == "legend")
        });
        if !legend.is_some_and(|child| ancestors.contains(&child)) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Form validation pseudo-classes (:valid, :invalid, :required, :optional,
// :in-range, :out-of-range, :indeterminate). Chrome 159 measurements live in
// target/agent-tools/chrome-compare/form-idl-debt/out-validity*.txt and
// out-range.txt; the JS ValidityState lives in ferrum_js::validity and this
// mirrors its flags with the document state available to the style engine.
// ---------------------------------------------------------------------------

fn sanitized_input_type(el: &ElementData) -> String {
    let Some(raw) = el.get_attr("type") else {
        return String::from("text");
    };
    let low = raw.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "hidden"
            | "text"
            | "search"
            | "tel"
            | "url"
            | "email"
            | "password"
            | "date"
            | "month"
            | "week"
            | "time"
            | "datetime-local"
            | "number"
            | "range"
            | "color"
            | "checkbox"
            | "radio"
            | "file"
            | "submit"
            | "image"
            | "reset"
            | "button"
    ) {
        low
    } else {
        String::from("text")
    }
}

fn control_kind_string(el: &ElementData) -> String {
    match el.tag_name.as_str() {
        "button" => {
            let ty = el.get_attr("type").unwrap_or("").to_ascii_lowercase();
            if matches!(ty.as_str(), "button" | "reset" | "submit") {
                ty
            } else {
                String::from("submit")
            }
        }
        "input" => sanitized_input_type(el),
        _ => el.tag_name.clone(),
    }
}

fn form_scope_is_root(doc: &Document, id: NodeId) -> bool {
    matches!(doc.nodes[id.0].kind, NodeKind::Document) || doc.shadow(id).is_some()
}

fn form_find_by_id(doc: &Document, root: NodeId, target: &str) -> Option<NodeId> {
    if target.is_empty() {
        return None;
    }
    if root == doc.root() {
        return doc.get_element_by_id(target);
    }
    doc.descendants(root).into_iter().find(|&n| {
        doc.as_element(n)
            .is_some_and(|e| e.id.as_deref() == Some(target))
    })
}

fn form_owner(doc: &Document, id: NodeId) -> Option<NodeId> {
    let el = doc.as_element(id)?;
    if let Some(form) = el.get_attr("form") {
        let root = doc.tree_root(id);
        if form_scope_is_root(doc, root) {
            return form_find_by_id(doc, root, form)
                .filter(|&f| doc.as_element(f).is_some_and(|e| e.tag_name == "form"));
        }
        return None;
    }
    doc.ancestors(id)
        .into_iter()
        .find(|&f| doc.as_element(f).is_some_and(|e| e.tag_name == "form"))
}

/// JS `forms::disabled` only applies to enableable elements; CSS `:disabled`
/// additionally covers optgroup/option/fieldset, so candidate checks reuse
/// `is_actually_disabled` with the same tag gate as the JS validity code.
fn control_actually_disabled(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    is_form_enableable(el) && is_actually_disabled(doc, node, el)
}

fn control_candidate(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if !is_form_enableable(el) {
        return false;
    }
    if control_actually_disabled(doc, node, el) {
        return false;
    }
    let kind = control_kind_string(el);
    if matches!(
        kind.as_str(),
        "hidden" | "image" | "button" | "reset" | "fieldset" | "output"
    ) {
        return false;
    }
    if matches!(el.tag_name.as_str(), "input" | "textarea") && el.get_attr("readonly").is_some() {
        return false;
    }
    !doc
        .ancestors(node)
        .into_iter()
        .any(|p| doc.as_element(p).is_some_and(|a| a.tag_name == "datalist"))
}

fn option_skipped_by_default_selection(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.as_element(id) else {
        return true;
    };
    if el.disabled {
        return true;
    }
    for parent in doc.ancestors(id) {
        let Some(e) = doc.as_element(parent) else {
            continue;
        };
        match e.tag_name.as_str() {
            "select" | "datalist" => break,
            "optgroup" if e.disabled => return true,
            _ => {}
        }
    }
    false
}

fn select_options(doc: &Document, id: NodeId) -> Vec<NodeId> {
    doc.descendants(id)
        .into_iter()
        .filter(|&n| doc.as_element(n).is_some_and(|e| e.tag_name == "option"))
        .collect()
}

fn select_selected(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let Some(el) = doc.as_element(id) else {
        return vec![];
    };
    let opts = select_options(doc, id);
    let selection: Vec<_> = opts
        .iter()
        .copied()
        .filter(|&n| doc.as_element(n).is_some_and(|e| e.selected))
        .collect();
    if el.get_attr("multiple").is_some() {
        return selection;
    }
    selection
        .last()
        .copied()
        .or_else(|| {
            if el.dirty_value {
                return None;
            }
            opts.into_iter()
                .find(|&n| !option_skipped_by_default_selection(doc, n))
        })
        .into_iter()
        .collect()
}

fn form_value(doc: &Document, id: NodeId) -> String {
    let Some(e) = doc.as_element(id) else {
        return String::new();
    };
    match control_kind_string(e).as_str() {
        "select" => select_selected(doc, id)
            .first()
            .map_or_else(String::new, |&o| form_value(doc, o)),
        "option" => e.get_attr("value").map(str::to_owned).unwrap_or_else(|| {
            doc.text_content(id)
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        }),
        "checkbox" | "radio" if e.get_attr("value").is_none() && !e.dirty_value => "on".into(),
        "range" => e.range_value_string(),
        "number" => e.number_idl_value(),
        "date" | "time" | "datetime-local" | "month" | "week" if e.bad_input => String::new(),
        _ => e.input_value.clone(),
    }
}

type RadioGroupMap = HashMap<(Option<NodeId>, String), (bool, bool)>;

/// Per-pass cache for the document-wide scans behind the form validation
/// pseudo-classes: named radio group membership (`:indeterminate`, radio
/// `:valid`/`:invalid`) and `form` validity (`:valid`/`:invalid` on a form).
/// Without it each named radio and each form rescans the whole tree.
#[derive(Default)]
pub(crate) struct FormStateCache {
    roots: HashMap<NodeId, RootFormState>,
}

#[derive(Default)]
struct RootFormState {
    radio_groups: RadioGroupMap,
    invalid_forms: HashSet<NodeId>,
}

impl FormStateCache {
    /// Builds the tables for `root` once. Later lookups are O(1) and later
    /// calls for the same root only query the stored tables.
    fn ensure_root(&mut self, doc: &Document, root: NodeId) {
        if self.roots.contains_key(&root) {
            return;
        }
        let mut radio_groups = RadioGroupMap::new();
        for other in std::iter::once(root).chain(doc.descendants(root)) {
            let Some(o) = doc.as_element(other) else {
                continue;
            };
            if o.tag_name != "input" || sanitized_input_type(o) != "radio" {
                continue;
            }
            let name = o.get_attr("name").unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let form = form_owner(doc, other);
            let entry = radio_groups
                .entry((form, name.to_owned()))
                .or_insert((false, false));
            entry.0 |= o.checked;
            entry.1 |= o.get_attr("required").is_some();
        }
        let mut invalid_forms = HashSet::new();
        for other in doc.descendants(root) {
            let Some(ce) = doc.as_element(other) else {
                continue;
            };
            if !matches!(
                ce.tag_name.as_str(),
                "input" | "button" | "select" | "textarea"
            ) {
                continue;
            }
            let Some(form) = form_owner(doc, other) else {
                continue;
            };
            let st = constraint_state_with(doc, other, ce, Some(&radio_groups));
            if st.candidate && st.flags.any() {
                invalid_forms.insert(form);
            }
        }
        self.roots.insert(
            root,
            RootFormState {
                radio_groups,
                invalid_forms,
            },
        );
    }
}

fn radio_group_info_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    radio_groups: Option<&RadioGroupMap>,
) -> (bool, bool) {
    let name = el.get_attr("name").unwrap_or("");
    if name.is_empty() {
        // HTML radio group definition: without a non-empty name the group
        // consists only of the radio button itself (Chrome 159 out-ind3.txt:
        // checking one unnamed radio does not clear another one's
        // :indeterminate).
        return (el.checked, el.get_attr("required").is_some());
    }
    let form = form_owner(doc, node);
    if let Some(radio_groups) = radio_groups
        && let Some(&info) = radio_groups.get(&(form, name.to_owned()))
    {
        return info;
    }
    let root = doc.tree_root(node);
    let mut any_checked = false;
    let mut any_required = false;
    for other in std::iter::once(node).chain(
        doc.descendants(root)
            .into_iter()
            .filter(|&n| n != node),
    ) {
        let Some(o) = doc.as_element(other) else {
            continue;
        };
        if o.tag_name != "input" || sanitized_input_type(o) != "radio" {
            continue;
        }
        if o.get_attr("name").unwrap_or("") != name {
            continue;
        }
        if form_owner(doc, other) != form {
            continue;
        }
        any_checked |= o.checked;
        any_required |= o.get_attr("required").is_some();
    }
    (any_checked, any_required)
}

fn parse_finite_number(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn css_email_ok(s: &str) -> bool {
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

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_ascii_uint(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut val = 0i64;
    for b in s.bytes() {
        val = val.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    Some(val)
}

fn parse_year_digits(s: &str) -> Option<i64> {
    if s.len() < 4 {
        return None;
    }
    let year = parse_ascii_uint(s)?;
    (1..=275_760).contains(&year).then_some(year)
}

fn parse_two_digits(s: &str) -> Option<i64> {
    (s.len() == 2).then(|| parse_ascii_uint(s)).flatten()
}

fn weeks_in_iso_year(year: i64) -> i64 {
    let y = year - 1;
    let jan1 = (y * 365 + y / 4 - y / 100 + y / 400) % 7;
    if jan1 == 3 || (jan1 == 2 && is_leap_year(year)) {
        53
    } else {
        52
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_date_value(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let year = parse_year_digits(it.next()?)?;
    let month = parse_two_digits(it.next()?)?;
    let day = parse_two_digits(it.next()?)?;
    if it.next().is_some()
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || (year == 275_760 && (month > 9 || (month == 9 && day > 13)))
    {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

fn parse_month_value(s: &str) -> Option<i64> {
    let (y, m) = s.split_once('-')?;
    let year = parse_year_digits(y)?;
    let month = parse_two_digits(m)?;
    if !(1..=12).contains(&month) || (year == 275_760 && month > 9) {
        return None;
    }
    (year - 1970).checked_mul(12)?.checked_add(month - 1)
}

fn parse_week_value(s: &str) -> Option<i64> {
    let (y, w) = s.split_once("-W")?;
    let year = parse_year_digits(y)?;
    let week = parse_two_digits(w)?;
    if !(1..=weeks_in_iso_year(year)).contains(&week) || (year == 275_760 && week > 37) {
        return None;
    }
    let jan4 = days_from_civil(year, 1, 4);
    let mon_w1 = jan4 - (jan4 + 3).rem_euclid(7);
    let mon = mon_w1 + (week - 1) * 7;
    Some((mon + 3).div_euclid(7))
}

fn parse_time_value(s: &str) -> Option<i64> {
    let mut it = s.split(':');
    let h = parse_two_digits(it.next()?)?;
    let m = parse_two_digits(it.next()?)?;
    let (s_int, ms): (i64, i64) = match it.next() {
        Some(v) => match v.split_once('.') {
            Some((ss, frac)) => {
                let s_int = parse_two_digits(ss)?;
                if !(0..60).contains(&s_int)
                    || frac.is_empty()
                    || frac.len() > 3
                    || !frac.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                let mut ms = parse_ascii_uint(frac)?;
                for _ in frac.len()..3 {
                    ms *= 10;
                }
                (s_int, ms)
            }
            None => {
                let s_int = parse_two_digits(v)?;
                if !(0..60).contains(&s_int) {
                    return None;
                }
                (s_int, 0)
            }
        },
        None => (0, 0),
    };
    if it.next().is_some() || !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some(h * 3_600_000 + m * 60_000 + s_int * 1_000 + ms)
}

fn parse_datetime_value(s: &str) -> Option<i64> {
    let (d, t) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let day = parse_date_value(d)?;
    let time_ms = parse_time_value(t)?;
    day.checked_mul(86_400_000)?.checked_add(time_ms)
}

fn parse_range_value(kind: &str, s: &str) -> Option<i64> {
    match kind {
        "date" => parse_date_value(s),
        "month" => parse_month_value(s),
        "week" => parse_week_value(s),
        "time" => parse_time_value(s),
        "datetime-local" => parse_datetime_value(s),
        _ => None,
    }
}

fn parse_positive_step(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut int_digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
        if frac_digits == 0 {
            return None;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let mut exp_digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            exp_digits += 1;
        }
        if exp_digits == 0 {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0)
}

fn temporal_step_mismatch(kind: &str, el: &ElementData, v: i64, min: Option<i64>) -> bool {
    if el
        .get_attr("step")
        .is_some_and(|s| s.eq_ignore_ascii_case("any"))
    {
        return false;
    }
    let base = min
        .or_else(|| el.get_attr("value").and_then(|s| parse_range_value(kind, s)))
        .unwrap_or(0);
    let (default_step, scale) = match kind {
        "date" | "month" | "week" => (1.0, 1.0),
        _ => (60.0, 1000.0),
    };
    let raw = el
        .get_attr("step")
        .and_then(parse_positive_step)
        .unwrap_or(default_step);
    let scaled = (raw * scale).round();
    if !scaled.is_finite() || scaled > i64::MAX as f64 {
        return v != base;
    }
    let step = (scaled as i64).max(1);
    (i128::from(v) - i128::from(base)).rem_euclid(i128::from(step)) != 0
}

// HTML `pattern` validation is delegated to the workspace ECMAScript regexp
// engine in ferrum_js through this callback: ferrum_css cannot depend on
// ferrum_js directly because ferrum_js already depends on ferrum_css.
type PatternValidator = fn(&str, &str) -> Option<bool>;
static PATTERN_VALIDATOR: std::sync::OnceLock<PatternValidator> = std::sync::OnceLock::new();

/// Installs the workspace regexp matcher used for `input[pattern]` validity.
/// The matcher returns `None` when the pattern itself is invalid (browsers
/// ignore an invalid pattern attribute).
pub fn set_pattern_validator(validator: PatternValidator) {
    let _ = PATTERN_VALIDATOR.set(validator);
}

fn pattern_matches(pattern: &str, text: &str) -> Option<bool> {
    let validator = *PATTERN_VALIDATOR.get()?;
    validator(pattern, text)
}

fn pattern_full_match(pattern: &str, text: &str, multiple: bool) -> Option<bool> {
    if multiple {
        let mut ok = true;
        for part in text.split(',') {
            if !pattern_matches(pattern, part.trim())? {
                ok = false;
            }
        }
        Some(ok)
    } else {
        pattern_matches(pattern, text)
    }
}

#[derive(Default, Clone, Copy)]
struct ValidityFlags {
    value_missing: bool,
    type_mismatch: bool,
    pattern_mismatch: bool,
    too_long: bool,
    too_short: bool,
    range_underflow: bool,
    range_overflow: bool,
    step_mismatch: bool,
    bad_input: bool,
    custom_error: bool,
}

impl ValidityFlags {
    fn any(&self) -> bool {
        self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error
    }
}

struct ConstraintState {
    candidate: bool,
    flags: ValidityFlags,
}

fn constraint_state_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    radio_groups: Option<&RadioGroupMap>,
) -> ConstraintState {
    let kind = control_kind_string(el);
    let candidate = control_candidate(doc, node, el);
    let has = |name: &str| el.get_attr(name).is_some();
    let required = has("required");
    let text = form_value(doc, node);
    let textual = matches!(
        kind.as_str(),
        "text" | "password" | "search" | "tel" | "url" | "email"
    );
    let disabled_here = control_actually_disabled(doc, node, el);
    let mut flags = ValidityFlags::default();
    flags.value_missing = match kind.as_str() {
        "checkbox" => required && !el.checked,
        "radio" => {
            let name = el.get_attr("name").unwrap_or("");
            if name.is_empty() {
                false
            } else {
                let (any_checked, any_required) =
                    radio_group_info_with(doc, node, el, radio_groups);
                any_required && !any_checked
            }
        }
        "select" => {
            if required {
                let chosen = select_selected(doc, node);
                chosen.is_empty()
                    || (!has("multiple")
                        && el
                            .get_attr("size")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(1)
                            <= 1
                        && text.is_empty()
                        && select_options(doc, node).first() == chosen.first()
                        && doc.nodes[chosen[0].0].parent == Some(node))
            } else {
                false
            }
        }
        "submit" | "image" | "button" | "reset" | "hidden" | "color" | "range" => false,
        "file" => required && text.is_empty(),
        _ => required && text.is_empty() && !disabled_here && !has("readonly"),
    };
    if matches!(
        kind.as_str(),
        "number" | "date" | "time" | "datetime-local" | "month" | "week"
    ) && el.bad_input
    {
        flags.bad_input = true;
    }
    if !text.is_empty() {
        let multiple = has("multiple") && kind == "email";
        flags.type_mismatch = match kind.as_str() {
            "email" => {
                if multiple {
                    !text.split(',').all(css_email_ok)
                } else {
                    !css_email_ok(text.as_str())
                }
            }
            "url" => ferrum_net::Url::parse(text.trim()).is_err(),
            _ => false,
        };
        if textual
            && let Some(pattern) = el.get_attr("pattern")
            && let Some(ok) = pattern_full_match(pattern, text.as_str(), multiple)
        {
            flags.pattern_mismatch = !ok;
        }
        if el.user_edited && (textual || kind == "textarea") {
            let len = text.encode_utf16().count();
            let limit = |name: &str| el.get_attr(name).and_then(|s| s.parse::<usize>().ok());
            flags.too_long = limit("maxlength").is_some_and(|n| len > n);
            flags.too_short = limit("minlength").is_some_and(|n| len < n);
        }
        match kind.as_str() {
            "number" => {
                let numeric = parse_finite_number;
                let attr = |name: &str| el.get_attr(name).and_then(numeric);
                if let Some(n) = numeric(text.as_str()) {
                    let min = attr("min");
                    flags.range_underflow = min.is_some_and(|m| n < m);
                    flags.range_overflow = attr("max").is_some_and(|m| n > m);
                    flags.step_mismatch = el.numeric_step_mismatch_str(text.as_str());
                } else {
                    flags.bad_input = true;
                }
            }
            "range" => {
                let numeric = parse_finite_number;
                let attr = |name: &str| el.get_attr(name).and_then(numeric);
                if let Some(n) = numeric(text.as_str()) {
                    let min = attr("min");
                    flags.range_underflow = min.is_some_and(|m| n < m);
                    flags.range_overflow = attr("max").is_some_and(|m| n > m);
                    if !el
                        .get_attr("step")
                        .is_some_and(|s| s.eq_ignore_ascii_case("any"))
                    {
                        let step = attr("step").filter(|n| *n > 0.).unwrap_or(1.);
                        let raw_base = min.or_else(|| attr("value")).unwrap_or(0.);
                        let base = ferrum_html::RangeSpec::normalized_step_base(n, raw_base, step);
                        let units = (n - base) / step;
                        flags.step_mismatch =
                            units.is_finite() && (units - units.round()).abs() > 1e-8;
                    }
                } else {
                    flags.bad_input = true;
                }
            }
            "date" | "time" | "month" | "week" | "datetime-local" => {
                if let Some(v) = parse_range_value(kind.as_str(), text.as_str()) {
                    let min = el
                        .get_attr("min")
                        .and_then(|s| parse_range_value(kind.as_str(), s));
                    let max = el
                        .get_attr("max")
                        .and_then(|s| parse_range_value(kind.as_str(), s));
                    if kind == "time"
                        && let (Some(min), Some(max)) = (min, max)
                        && min > max
                    {
                        // HTML §4.10.5.1.10 / Chrome 159: reversed time bounds cross
                        // midnight (v >= min || v <= max is valid; values strictly
                        // between max and min suffer both underflow and overflow).
                        let out = v < min && v > max;
                        flags.range_underflow = out;
                        flags.range_overflow = out;
                    } else {
                        flags.range_underflow = min.is_some_and(|m| v < m);
                        flags.range_overflow = max.is_some_and(|m| v > m);
                    }
                    flags.step_mismatch = temporal_step_mismatch(kind.as_str(), el, v, min);
                }
            }
            _ => {}
        }
    }
    flags.custom_error = !el.custom_validity.is_empty();
    ConstraintState { candidate, flags }
}

fn required_matches(el: &ElementData) -> bool {
    let kind = control_kind_string(el);
    match el.tag_name.as_str() {
        "input" => {
            matches!(
                kind.as_str(),
                "text"
                    | "search"
                    | "url"
                    | "tel"
                    | "email"
                    | "password"
                    | "date"
                    | "month"
                    | "week"
                    | "time"
                    | "datetime-local"
                    | "number"
                    | "checkbox"
                    | "radio"
                    | "file"
            ) && el.get_attr("required").is_some()
        }
        "select" | "textarea" => el.get_attr("required").is_some(),
        _ => false,
    }
}

fn matches_choice_state(doc: &Document, node: NodeId, el: &ElementData) -> Option<bool> {
    matches_choice_state_with(doc, node, el, None)
}

fn matches_choice_state_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    cache: Option<&RootFormState>,
) -> Option<bool> {
    let radio_groups = cache.map(|state| &state.radio_groups);
    match el.tag_name.as_str() {
        "form" => {
            if let Some(cache) = cache {
                return Some(!cache.invalid_forms.contains(&node));
            }
            let root = doc.tree_root(node);
            let invalid = doc.descendants(root).into_iter().any(|c| {
                let Some(ce) = doc.as_element(c) else {
                    return false;
                };
                if !matches!(ce.tag_name.as_str(), "input" | "button" | "select" | "textarea") {
                    return false;
                }
                if form_owner(doc, c) != Some(node) {
                    return false;
                }
                let st = constraint_state_with(doc, c, ce, radio_groups);
                st.candidate && st.flags.any()
            });
            Some(!invalid)
        }
        "fieldset" => {
            let invalid = doc.descendants(node).into_iter().any(|c| {
                let Some(ce) = doc.as_element(c) else {
                    return false;
                };
                if !matches!(ce.tag_name.as_str(), "input" | "button" | "select" | "textarea") {
                    return false;
                }
                let st = constraint_state_with(doc, c, ce, radio_groups);
                st.candidate && st.flags.any()
            });
            Some(!invalid)
        }
        "input" | "button" | "select" | "textarea" => {
            let st = constraint_state_with(doc, node, el, radio_groups);
            if !st.candidate {
                None
            } else {
                Some(!st.flags.any())
            }
        }
        _ => None,
    }
}

fn range_state(doc: &Document, node: NodeId, el: &ElementData) -> Option<(bool, bool)> {
    range_state_with(doc, node, el, None)
}

fn range_state_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    cache: Option<&RootFormState>,
) -> Option<(bool, bool)> {
    let kind = control_kind_string(el);
    if !matches!(
        kind.as_str(),
        "number" | "range" | "date" | "time" | "month" | "week" | "datetime-local"
    ) {
        return None;
    }
    let st = constraint_state_with(doc, node, el, cache.map(|state| &state.radio_groups));
    if !st.candidate {
        return None;
    }
    if st.flags.range_underflow || st.flags.range_overflow {
        return Some((false, true));
    }
    let value = form_value(doc, node);
    let empty = if value.is_empty() {
        true
    } else {
        match kind.as_str() {
            "number" => parse_finite_number(value.as_str()).is_none(),
            "range" => false,
            other => parse_range_value(other, value.as_str()).is_none(),
        }
    };
    let has_limits = match kind.as_str() {
        "range" => true,
        "number" => {
            el.get_attr("min").and_then(parse_finite_number).is_some()
                || el.get_attr("max").and_then(parse_finite_number).is_some()
        }
        other => {
            el.get_attr("min")
                .and_then(|s| parse_range_value(other, s))
                .is_some()
                || el
                    .get_attr("max")
                    .and_then(|s| parse_range_value(other, s))
                    .is_some()
        }
    };
    Some((empty || has_limits, false))
}

fn indeterminate_matches(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    indeterminate_matches_with(doc, node, el, None)
}

fn indeterminate_matches_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    cache: Option<&RootFormState>,
) -> bool {
    match el.tag_name.as_str() {
        "input" => match control_kind_string(el).as_str() {
            "checkbox" => el.indeterminate,
            "radio" => {
                let (any_checked, _) =
                    radio_group_info_with(doc, node, el, cache.map(|state| &state.radio_groups));
                !any_checked
            }
            _ => false,
        },
        "progress" => el.get_attr("value").is_none(),
        _ => false,
    }
}

fn form_state_bits_with(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    cache: Option<&RootFormState>,
) -> u8 {
    if !matches!(
        el.tag_name.as_str(),
        "input" | "button" | "select" | "textarea" | "form" | "fieldset" | "progress"
    ) {
        return 0;
    }
    let mut bits = 0u8;
    let required = required_matches(el);
    match matches_choice_state_with(doc, node, el, cache) {
        Some(true) => bits |= 1,
        Some(false) => bits |= 2,
        None => {}
    }
    if required {
        bits |= 4;
    }
    if matches!(el.tag_name.as_str(), "input" | "select" | "textarea" | "button") && !required {
        bits |= 8;
    }
    if let Some((in_range, out_of_range)) = range_state_with(doc, node, el, cache) {
        if in_range {
            bits |= 16;
        }
        if out_of_range {
            bits |= 32;
        }
    }
    if indeterminate_matches_with(doc, node, el, cache) {
        bits |= 64;
    }
    bits
}

/// Compact state of the form validation pseudo-classes, used by the style
/// cache to detect changes that are not visible through attributes or the
/// generic `:checked`/`:disabled` flags (exact value, range, validity,
/// indeterminate).
#[cfg(test)]
pub(crate) fn form_state_bits(doc: &Document, node: NodeId, el: &ElementData) -> u8 {
    form_state_bits_with(doc, node, el, None)
}

/// Same as `form_state_bits`, using the per-pass radio-group and form
/// validity tables instead of rescanning the document for every element.
pub(crate) fn form_state_bits_cached(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    cache: &mut FormStateCache,
) -> u8 {
    let root = doc.tree_root(node);
    cache.ensure_root(doc, root);
    let state = cache.roots.get(&root);
    form_state_bits_with(doc, node, el, state)
}

fn matches_an_plus_b(index: i32, a: i32, b: i32) -> bool {
    if a == 0 {
        index == b
    } else {
        let diff = index - b;
        diff % a == 0 && diff / a >= 0
    }
}

fn query_scope(doc: &Document, root: NodeId) -> Scope {
    let query = if matches!(doc.nodes[root.0].kind, NodeKind::Document) {
        doc.child_ids(root).find(|&id| doc.as_element(id).is_some())
    } else {
        Some(root)
    };
    Scope {query, ..Scope::default()}
}

fn query_matches(
    doc: &Document, scope: Scope, node: NodeId,
    list: &[ComplexSelector], state: &InteractionState,
) -> bool {
    list.iter().any(|selector| {
        selector.pseudo_element.is_none()
            && matches_step(doc,node,selector,selector.parts.len()-1,state,scope)
    })
}

/// Fast path for `:scope > ...` selector lists: only direct children can
/// match, so avoid walking every descendant of a large subtree. Site
/// hydration code queries `:scope > [data-apiary]` once per widget.
fn scope_direct_children(list: &[ComplexSelector]) -> bool {
    !list.is_empty()
        && list.iter().all(|selector| {
            selector.pseudo_element.is_none()
                && selector.parts.len() == 2
                && selector.combinators.as_slice() == [Combinator::Child]
                && {
                    let first = &selector.parts[0];
                    first.tag.is_none()
                        && first.id.is_none()
                        && !first.universal
                        && first.classes.is_empty()
                        && first.attrs.is_empty()
                        && first.pseudos.len() == 1
                        && matches!(first.pseudos[0], PseudoClass::Scope)
                }
        })
}

pub fn query_selector(
    doc: &Document,
    root: NodeId,
    selector_str: &str,
) -> Result<Option<NodeId>, String> {
    InteractionState::default().query_selector(doc, root, selector_str)
}

pub fn query_selector_all(
    doc: &Document,
    root: NodeId,
    selector_str: &str,
) -> Result<Vec<NodeId>, String> {
    InteractionState::default().query_selector_all(doc, root, selector_str)
}

pub fn element_matches_selector(
    doc: &Document,
    node: NodeId,
    selector_str: &str,
) -> Result<bool, String> {
    InteractionState::default().element_matches_selector(doc, node, selector_str)
}

pub fn closest(doc: &Document, node: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
    InteractionState::default().closest(doc, node, selector)
}

/// Parsed DOM selector. Reuse the syntax across calls while supplying the
/// current document, query root and interaction state for every match.
pub struct DomQuery {
    list: Vec<ComplexSelector>,
    direct_children: bool,
    stateful: bool,
}

impl DomQuery {
    pub fn parse(text: &str) -> Result<Self, String> {
        let list = parse_selector_list(text)?;
        let direct_children = scope_direct_children(&list);
        // Conservative by design. A nested :is(), :has() or :not() can
        // contain dynamic tests such as :checked, :focus and :hover.
        let stateful = list.iter().flat_map(|s| &s.parts).any(|part| {
            part.pseudos.iter().any(|p| !matches!(p, PseudoClass::Scope))
        });
        Ok(Self { list, direct_children, stateful })
    }

    pub fn depends_on_state(&self) -> bool {
        self.stateful
    }

    pub fn simple_id(&self) -> Option<&str> {
        let [selector] = self.list.as_slice() else { return None };
        let [part] = selector.parts.as_slice() else { return None };
        if selector.pseudo_element.is_some() || part.tag.is_some()
            || !part.classes.is_empty() || !part.attrs.is_empty() || !part.pseudos.is_empty()
        {
            return None;
        }
        part.id.as_deref()
    }

    fn visit(
        &self,
        doc: &Document,
        root: NodeId,
        state: &InteractionState,
        mut stop: impl FnMut(NodeId) -> bool,
    ) {
        let scope = query_scope(doc, root);
        let visit = |id| {
            doc.as_element(id).is_some()
                && query_matches(doc, scope, id, &self.list, state)
                && stop(id)
        };
        if self.direct_children {
            // For document.querySelector(":scope > body"), :scope is
            // the document element, one level below the Document node.
            if let Some(parent) = scope.query {
                doc.child_ids(parent).any(visit);
            }
        } else {
            doc.descendant_ids(root).any(visit);
        }
    }

    pub fn first(&self, doc: &Document, root: NodeId, state: &InteractionState) -> Option<NodeId> {
        let mut first = None;
        self.visit(doc, root, state, |id| {
            first = Some(id);
            true
        });
        first
    }

    pub fn all(&self, doc: &Document, root: NodeId, state: &InteractionState) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.visit(doc, root, state, |id| {
            out.push(id);
            false
        });
        out
    }

    pub fn matches(&self, doc: &Document, node: NodeId, state: &InteractionState) -> bool {
        query_matches(doc, query_scope(doc, node), node, &self.list, state)
    }

    pub fn closest(&self, doc: &Document, node: NodeId, state: &InteractionState) -> Option<NodeId> {
        let scope = query_scope(doc, node);
        let mut cur = Some(node);
        while let Some(id) = cur {
            if doc.as_element(id).is_some() && query_matches(doc, scope, id, &self.list, state) {
                return Some(id);
            }
            cur = doc.nodes[id.0].parent;
        }
        None
    }
}

impl InteractionState {
    pub fn query_selector(
        &self,
        doc: &Document,
        root: NodeId,
        selector_str: &str,
    ) -> Result<Option<NodeId>, String> {
        Ok(DomQuery::parse(selector_str)?.first(doc, root, self))
    }

    pub fn query_selector_all(
        &self,
        doc: &Document,
        root: NodeId,
        selector_str: &str,
    ) -> Result<Vec<NodeId>, String> {
        Ok(DomQuery::parse(selector_str)?.all(doc, root, self))
    }

    pub fn element_matches_selector(
        &self,
        doc: &Document,
        node: NodeId,
        selector_str: &str,
    ) -> Result<bool, String> {
        Ok(DomQuery::parse(selector_str)?.matches(doc, node, self))
    }

    pub fn closest(
        &self,
        doc: &Document,
        node: NodeId,
        selector: &str,
    ) -> Result<Option<NodeId>, String> {
        Ok(DomQuery::parse(selector)?.closest(doc, node, self))
    }
}

#[cfg(test)]
mod active_tests {
    use super::*;
    use crate::{parse_stylesheet, style::StyleCache, CssColor, MediaViewport};
    use ferrum_html::parse_html;
    use std::rc::Rc;

    #[test]
    fn active_matches_descendant_ancestors_and_invalidates_style_cache() {
        let doc = parse_html(
            r#"<div id="wrap"><button id="btn"><span id="lbl">Go</span></button><button id="other">No</button></div>"#,
        );
        let sheet = Rc::new(parse_stylesheet(
            "button { background: rgb(10, 20, 30); } button:active { background: rgb(220, 40, 50); }",
        ));
        let wrap = doc.get_element_by_id("wrap").unwrap();
        let btn = doc.get_element_by_id("btn").unwrap();
        let lbl = doc.get_element_by_id("lbl").unwrap();
        let other = doc.get_element_by_id("other").unwrap();

        let mut cache = StyleCache::default();
        let vp = MediaViewport::default();
        let mut state = InteractionState::default();

        let s0 = cache.compute(&doc, &[Rc::clone(&sheet)], vp, &state);
        assert_eq!(s0[&btn].background_color, CssColor::rgb(10, 20, 30));

        state.active = Some(lbl);
        assert!(state.element_matches_selector(&doc, lbl, "span:active").unwrap());
        assert!(state.element_matches_selector(&doc, btn, "button:active").unwrap());
        assert!(state.element_matches_selector(&doc, wrap, "div:active").unwrap());
        assert!(!state.element_matches_selector(&doc, other, "button:active").unwrap());

        let s1 = cache.compute(&doc, &[Rc::clone(&sheet)], vp, &state);
        assert_eq!(s1[&btn].background_color, CssColor::rgb(220, 40, 50));
        assert_eq!(s1[&other].background_color, CssColor::rgb(10, 20, 30));

        state.active = None;
        let s2 = cache.compute(&doc, &[sheet], vp, &state);
        assert_eq!(s2[&btn].background_color, CssColor::rgb(10, 20, 30));
    }

    #[test]
    fn form_validation_pseudos_match_chrome_159() {
        // Chrome 159 probes: target/agent-tools/chrome-compare/form-idl-debt/
        // probe_validity_css.py, probe_validity2.py, probe_range.py ->
        // out-validity-css.txt, out-validity2.txt, out-range.txt.
        let mut doc = parse_html(
            r##"<!doctype html><body>
            <input id="req_empty" required>
            <input id="req_val" required value="x">
            <input id="opt">
            <input id="req_dis" required disabled>
            <input id="req_ro" required readonly>
            <input id="hidden_req" type="hidden" required>
            <input id="hidden_plain" type="hidden">
            <input id="image_req" type="image" required>
            <input id="submit_req" type="submit" required>
            <input id="email_bad" type="email" value="bad">
            <input id="cb_req" type="checkbox" required>
            <input id="cb_req_checked" type="checkbox" required checked>
            <input id="cb_ro_req" type="checkbox" required readonly>
            <input id="radio_noname" type="radio" required>
            <input id="radio_g1" type="radio" name="cr" required>
            <input id="radio_g2" type="radio" name="cr">
            <input id="radio_g3" type="radio" name="cr3" required checked>
            <input id="num_in" type="number" min="0" max="10" value="5">
            <input id="num_out" type="number" min="0" max="10" value="20">
            <input id="num_empty" type="number" min="0" max="10">
            <input id="num_nolimits" type="number" value="5">
            <input id="num_step" type="number" min="0" max="10" step="2" value="5">
            <input id="num_in_dis" type="number" min="0" max="10" value="5" disabled>
            <input id="num_out_dis" type="number" min="0" max="10" value="20" disabled>
            <input id="num_out_ro" type="number" min="0" max="10" value="20" readonly>
            <input id="range_plain" type="range">
            <input id="date_in" type="date" min="2020-01-01" max="2020-12-31" value="2020-06-01">
            <input id="date_out" type="date" min="2020-01-01" max="2020-12-31" value="2021-01-01">
            <input id="date_empty" type="date" min="2020-01-01" max="2020-12-31">
            <input id="date_nolimits" type="date" value="2020-06-01">
            <input id="time_in" type="time" min="09:00" max="17:00" value="10:00">
            <input id="time_out" type="time" min="09:00" max="17:00" value="18:00">
            <input id="text_minmax" type="text" min="0" max="10" value="20">
            <textarea id="ta_req" required></textarea>
            <select id="sel_req" required><option value=""></option></select>
            <button id="btn_req" required></button>
            <output id="out_req" required></output>
            <fieldset id="fs_req" required></fieldset>
            <fieldset id="fs_invalid"><input required></fieldset>
            <form id="form_invalid"><input required></form>
            <form id="form_valid"><input></form>
            <form id="form_dis"><input required disabled></form>
            <progress id="progress_none"></progress>
            <progress id="progress_val" value="0.5"></progress>
            <input id="cb_ind_req" type="checkbox" required>
            <input id="cb_ind_checked" type="checkbox" checked>
            </body>"##,
        );
        let cb_ind_req = doc.get_element_by_id("cb_ind_req").unwrap();
        doc.as_element_mut(cb_ind_req).unwrap().indeterminate = true;
        let cb_ind_checked = doc.get_element_by_id("cb_ind_checked").unwrap();
        doc.as_element_mut(cb_ind_checked).unwrap().indeterminate = true;
        let radio_g3 = doc.get_element_by_id("radio_g3").unwrap();
        doc.as_element_mut(radio_g3).unwrap().indeterminate = true;

        let state_of = |id: &str| -> [bool; 7] {
            let node = doc
                .get_element_by_id(id)
                .unwrap_or_else(|| panic!("missing {id}"));
            let m = |sel: &str| {
                element_matches_selector(&doc, node, sel)
                    .unwrap_or_else(|e| panic!("{id} {sel}: {e}"))
            };
            [
                m(":valid"),
                m(":invalid"),
                m(":required"),
                m(":optional"),
                m(":in-range"),
                m(":out-of-range"),
                m(":indeterminate"),
            ]
        };
        // Columns: valid, invalid, required, optional, in-range, out-of-range, indeterminate.
        for (id, want) in [
            ("req_empty", [false, true, true, false, false, false, false]),
            ("req_val", [true, false, true, false, false, false, false]),
            ("opt", [true, false, false, true, false, false, false]),
            ("req_dis", [false, false, true, false, false, false, false]),
            ("req_ro", [false, false, true, false, false, false, false]),
            ("hidden_req", [false, false, false, true, false, false, false]),
            ("hidden_plain", [false, false, false, true, false, false, false]),
            ("image_req", [false, false, false, true, false, false, false]),
            ("submit_req", [true, false, false, true, false, false, false]),
            ("email_bad", [false, true, false, true, false, false, false]),
            ("cb_req", [false, true, true, false, false, false, false]),
            ("cb_req_checked", [true, false, true, false, false, false, false]),
            ("cb_ro_req", [false, false, true, false, false, false, false]),
            ("radio_noname", [true, false, true, false, false, false, true]),
            ("radio_g1", [false, true, true, false, false, false, true]),
            ("radio_g2", [false, true, false, true, false, false, true]),
            ("radio_g3", [true, false, true, false, false, false, false]),
            ("num_in", [true, false, false, true, true, false, false]),
            ("num_out", [false, true, false, true, false, true, false]),
            ("num_empty", [true, false, false, true, true, false, false]),
            ("num_nolimits", [true, false, false, true, false, false, false]),
            ("num_step", [false, true, false, true, true, false, false]),
            ("num_in_dis", [false, false, false, true, false, false, false]),
            ("num_out_dis", [false, false, false, true, false, false, false]),
            ("num_out_ro", [false, false, false, true, false, false, false]),
            ("range_plain", [true, false, false, true, true, false, false]),
            ("date_in", [true, false, false, true, true, false, false]),
            ("date_out", [false, true, false, true, false, true, false]),
            ("date_empty", [true, false, false, true, true, false, false]),
            ("date_nolimits", [true, false, false, true, false, false, false]),
            ("time_in", [true, false, false, true, true, false, false]),
            ("time_out", [false, true, false, true, false, true, false]),
            ("text_minmax", [true, false, false, true, false, false, false]),
            ("ta_req", [false, true, true, false, false, false, false]),
            ("sel_req", [false, true, true, false, false, false, false]),
            ("btn_req", [true, false, false, true, false, false, false]),
            ("out_req", [false, false, false, false, false, false, false]),
            ("fs_req", [true, false, false, false, false, false, false]),
            ("fs_invalid", [false, true, false, false, false, false, false]),
            ("form_invalid", [false, true, false, false, false, false, false]),
            ("form_valid", [true, false, false, false, false, false, false]),
            ("form_dis", [true, false, false, false, false, false, false]),
            ("progress_none", [false, false, false, false, false, false, true]),
            ("progress_val", [false, false, false, false, false, false, false]),
            ("cb_ind_req", [false, true, true, false, false, false, true]),
            ("cb_ind_checked", [true, false, false, true, false, false, true]),
        ] {
            assert_eq!(state_of(id), want, "{id}");
        }
        // Chrome 159: indeterminate checkbox suppresses :checked; a checked
        // radio keeps :checked even with the indeterminate property set.
        assert!(!element_matches_selector(&doc, cb_ind_checked, ":checked").unwrap());
        assert!(element_matches_selector(&doc, radio_g3, ":checked").unwrap());
        assert!(!element_matches_selector(&doc, radio_g3, ":indeterminate").unwrap());
        // CSS.supports('selector(...)') must accept every new pseudo-class.
        for sel in [
            ":valid",
            ":invalid",
            ":required",
            ":optional",
            ":in-range",
            ":out-of-range",
            ":indeterminate",
        ] {
            assert!(is_supported_selector(sel), "selector({sel})");
        }
    }

    #[test]
    fn form_pseudo_styles_refresh_after_value_and_indeterminate_changes() {
        // Chrome 159 probe: form-idl-debt/out-validity-css.txt and
        // out-idl.txt (:invalid -> :valid after value, :indeterminate after
        // the property flips).
        let mut doc = parse_html(
            r#"<!doctype html><body><input id="i" required><input id="cb" type="checkbox"></body>"#,
        );
        let sheet = Rc::new(parse_stylesheet(
            "input:invalid { color: rgb(1, 2, 3); } input:valid { color: rgb(4, 5, 6); } input:indeterminate { color: rgb(7, 8, 9); }",
        ));
        let vp = MediaViewport::default();
        let state = InteractionState::default();
        let mut cache = StyleCache::default();
        let i = doc.get_element_by_id("i").unwrap();
        let cb = doc.get_element_by_id("cb").unwrap();
        let s0 = cache.compute(&doc, &[Rc::clone(&sheet)], vp, &state);
        assert_eq!(s0[&i].color, CssColor::rgb(1, 2, 3));
        assert_eq!(s0[&cb].color, CssColor::rgb(4, 5, 6));
        doc.as_element_mut(i).unwrap().assign_value("x".into());
        doc.mark_tree_mutated(i);
        let s1 = cache.compute(&doc, &[Rc::clone(&sheet)], vp, &state);
        assert_eq!(s1[&i].color, CssColor::rgb(4, 5, 6));
        doc.as_element_mut(cb).unwrap().indeterminate = true;
        doc.mark_tree_mutated(cb);
        let s2 = cache.compute(&doc, &[Rc::clone(&sheet)], vp, &state);
        assert_eq!(s2[&cb].color, CssColor::rgb(7, 8, 9));
    }

    #[test]
    fn cached_form_state_matches_uncached_bits() {
        let doc = parse_html(
            r#"<!doctype html><body>
            <form id="f1"><input id="i1" required><input type="radio" name="g" id="r1" required><input type="radio" name="g" id="r2"></form>
            <form id="f2"><input id="i2" type="email" value="bad"></form>
            <input id="i3" type="number" min="0" max="10" value="20">
            <input id="r3" type="radio" name="g" form="f1">
            <fieldset id="fs"><input required></fieldset>
            <progress id="p"></progress>
            <input id="cb" type="checkbox" required>
            </body>"#,
        );
        let mut cache = FormStateCache::default();
        for node in doc.descendants(doc.root()) {
            let Some(el) = doc.as_element(node) else {
                continue;
            };
            assert_eq!(
                form_state_bits(&doc, node, el),
                form_state_bits_cached(&doc, node, el, &mut cache),
                "cached bits differ for node {node:?}"
            );
        }
    }

    #[test]
    fn overnight_time_range_pseudos_match_chrome_159() {
        let cases = [
            ("", true, true),
            ("21:59", false, false),
            ("22:00", true, true),
            ("23:00", true, true),
            ("00:00", true, true),
            ("03:00", true, true),
            ("04:00", true, true),
            ("04:01", false, false),
            ("12:00", false, false),
        ];
        for (val, expect_valid, expect_in_range) in cases {
            let doc = parse_html(&format!(
                r#"<!doctype html><body><form id="f"><input id="t" type="time" min="22:00" max="04:00" value="{val}"></form></body>"#
            ));
            let f = doc.get_element_by_id("f").unwrap();
            let t = doc.get_element_by_id("t").unwrap();
            assert_eq!(
                element_matches_selector(&doc, t, ":valid").unwrap(),
                expect_valid,
                "time={val:?} :valid"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":invalid").unwrap(),
                !expect_valid,
                "time={val:?} :invalid"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":in-range").unwrap(),
                expect_in_range,
                "time={val:?} :in-range"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":out-of-range").unwrap(),
                !expect_in_range,
                "time={val:?} :out-of-range"
            );
            assert_eq!(
                element_matches_selector(&doc, f, ":valid").unwrap(),
                expect_valid,
                "time={val:?} form :valid"
            );
            assert_eq!(
                element_matches_selector(&doc, f, ":invalid").unwrap(),
                !expect_valid,
                "time={val:?} form :invalid"
            );
        }
        // Linear date range: reversed min/max stays invalid and out-of-range.
        let doc = parse_html(
            r#"<!doctype html><body><input id="d" type="date" min="2025-12-01" max="2025-01-01" value="2025-06-01"></body>"#,
        );
        let d = doc.get_element_by_id("d").unwrap();
        assert!(element_matches_selector(&doc, d, ":invalid").unwrap());
        assert!(element_matches_selector(&doc, d, ":out-of-range").unwrap());
    }

    #[test]
    fn extreme_temporal_year_bounds_do_not_overflow_and_match_chrome_159() {
        let cases = [
            ("date", "2024-01-01", "9223372036854775807-01-01", true, false, false),
            ("date", "2024-01-01", "275760-09-13", false, false, true),
            ("date", "2024-01-01", "275761-01-01", true, false, false),
            ("month", "2024-01", "9223372036854775807-01", true, false, false),
            ("week", "2024-W01", "9223372036854775807-W01", true, false, false),
            ("datetime-local", "2024-01-01T00:00", "9223372036854775807-01-01T00:00", true, false, false),
        ];
        for (ty, val, min, expect_valid, expect_in_range, expect_out_of_range) in cases {
            let doc = parse_html(&format!(
                r#"<!doctype html><body><input id="t" type="{ty}" value="{val}" min="{min}"></body>"#
            ));
            let t = doc.get_element_by_id("t").unwrap();
            assert_eq!(
                element_matches_selector(&doc, t, ":valid").unwrap(),
                expect_valid,
                "{ty} min={min} :valid"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":in-range").unwrap(),
                expect_in_range,
                "{ty} min={min} :in-range"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":out-of-range").unwrap(),
                expect_out_of_range,
                "{ty} min={min} :out-of-range"
            );
        }
    }

    #[test]
    fn malformed_temporal_bounds_are_ignored_like_chrome_159() {
        let cases = [
            // (type, value, min, expect_out_of_range) — Chrome 159 reference probe
            ("date", "2024-01-01", "2024-2-01", false),
            ("date", "2024-01-01", "2024-02-1", false),
            ("date", "2024-01-01", "2024-02-01", true),
            ("date", "0999-01-01", "999-02-01", false),
            ("date", "0999-01-01", "0999-02-01", true),
            ("date", "2024-01-01", "+2025-01-01", false),
            ("month", "2024-01", "2024-2", false),
            ("month", "2024-01", "2024-02", true),
            ("month", "0999-01", "999-02", false),
            ("week", "2024-W01", "2024-W2", false),
            ("week", "2024-W01", "2024-W02", true),
            ("week", "2024-W01", "2024-w02", false),
            ("week", "2024-W01", "2024-W53", false),
            ("week", "2020-W01", "2020-W53", true),
            ("time", "00:00", "1e1:00", false),
            ("time", "00:00", "9:30", false),
            ("time", "00:00", "09:5", false),
            ("time", "00:00", "09:30:5", false),
            ("time", "00:00", "09:30:05.5", true),
            ("time", "00:00", "09:30:05.123", true),
            ("time", "00:00", "09:30:05.1234", false),
            ("time", "00:00", "09:30:05.", false),
            ("time", "00:00", "+09:30", false),
            ("datetime-local", "2024-01-01T00:00", "2024-01-01T1e1:00", false),
            ("datetime-local", "2024-01-01T00:00", "2024-01-01 09:30", true),
            ("datetime-local", "2024-01-01T00:00", "2024-01-01t09:30", false),
            ("datetime-local", "2024-01-01T00:00", "2024-2-01T09:30", false),
        ];
        for (ty, val, min, expect_accepted) in cases {
            let doc = parse_html(&format!(
                r#"<!doctype html><body><input id="t" type="{ty}" value="{val}" min="{min}"></body>"#
            ));
            let t = doc.get_element_by_id("t").unwrap();
            assert_eq!(
                element_matches_selector(&doc, t, ":out-of-range").unwrap(),
                expect_accepted,
                "{ty} value={val} min={min} :out-of-range"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":invalid").unwrap(),
                expect_accepted,
                "{ty} value={val} min={min} :invalid"
            );
        }
    }

    #[test]
    fn temporal_step_mismatch_matches_chrome_159() {
        // Codex example: <form><input type="date" min="2024-01-01" step="2" value="2024-01-02"></form>
        let doc = parse_html(
            r#"<!doctype html><body><form id="f"><input id="d" type="date" min="2024-01-01" step="2" value="2024-01-02"></form></body>"#,
        );
        let f = doc.get_element_by_id("f").unwrap();
        let d = doc.get_element_by_id("d").unwrap();
        assert!(element_matches_selector(&doc, d, ":invalid").unwrap());
        assert!(element_matches_selector(&doc, d, ":in-range").unwrap());
        assert!(element_matches_selector(&doc, f, ":invalid").unwrap());

        let cases: &[(&str, &str, Option<&str>, Option<&str>, Option<&str>, Option<&str>, bool)] = &[
            // (type, value, attr_value_override_or_none, min, max, step, expect_invalid)
            // date
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("2"), true),
            ("date", "2024-01-03", None, Some("2024-01-01"), None, Some("2"), false),
            ("date", "2024-02-29", None, Some("2024-02-27"), None, Some("2"), false),
            ("date", "2024-03-01", None, Some("2024-02-27"), None, Some("2"), true),
            ("date", "2023-03-01", None, Some("2023-02-27"), None, Some("2"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("any"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("ANY"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some(" any "), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("0.5"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("1.49"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("1.5"), true),
            ("date", "2024-01-03", None, Some("2024-01-01"), None, Some("2.4"), false),
            ("date", "2024-01-03", None, Some("2024-01-01"), None, Some("2.5"), true),
            ("date", "2024-01-04", None, Some("2024-01-01"), None, Some("2.5"), false),
            ("date", "2024-01-03", None, Some("2024-01-01"), None, Some("2.6"), true),
            ("date", "2024-01-04", None, Some("2024-01-01"), None, Some("2.6"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("2."), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("+2"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some(" 2 "), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("2px"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("1e1"), true),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("1e20"), true),
            ("date", "2024-01-01", None, Some("2024-01-01"), None, Some("1e20"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("-2"), false),
            ("date", "2024-01-02", None, Some("2024-01-01"), None, Some("0"), false),
            // fallback base to content value attr when min missing or malformed
            ("date", "2024-01-02", Some("2024-01-01"), None, None, Some("2"), true),
            ("date", "2024-01-03", Some("2024-01-01"), None, None, Some("2"), false),
            ("date", "2024-01-02", Some("2024-01-01"), Some("2024-2-01"), None, Some("2"), true),
            ("date", "2024-01-03", Some("2024-01-01"), Some("2024-2-01"), None, Some("2"), false),
            // default base 1970-01-01 when min and value attr absent
            ("date", "1970-01-01", Some(""), None, None, Some("2"), false),
            ("date", "1970-01-02", Some(""), None, None, Some("2"), true),
            ("date", "1970-01-03", Some(""), None, None, Some("2"), false),
            ("date", "1969-12-31", Some(""), None, None, Some("2"), true),
            ("date", "1969-12-30", Some(""), None, None, Some("2"), false),
            // month
            ("month", "2024-02", None, Some("2024-01"), None, Some("3"), true),
            ("month", "2024-04", None, Some("2024-01"), None, Some("3"), false),
            ("month", "2025-02", None, Some("2024-11"), None, Some("3"), false),
            ("month", "1970-01", Some(""), None, None, Some("2"), false),
            ("month", "1970-02", Some(""), None, None, Some("2"), true),
            ("month", "1970-03", Some(""), None, None, Some("2"), false),
            ("month", "1969-12", Some(""), None, None, Some("2"), true),
            ("month", "1969-11", Some(""), None, None, Some("2"), false),
            // week
            ("week", "2024-W02", None, Some("2024-W01"), None, Some("2"), true),
            ("week", "2024-W03", None, Some("2024-W01"), None, Some("2"), false),
            ("week", "2020-W53", None, Some("2020-W52"), None, Some("2"), true),
            ("week", "2021-W01", None, Some("2020-W52"), None, Some("2"), false),
            ("week", "1970-W01", Some(""), None, None, Some("2"), false),
            ("week", "1970-W02", Some(""), None, None, Some("2"), true),
            ("week", "1970-W03", Some(""), None, None, Some("2"), false),
            ("week", "1969-W52", Some(""), None, None, Some("2"), true),
            ("week", "1969-W51", Some(""), None, None, Some("2"), false),
            // time (default step 60s, fractional steps, overnight linear check)
            ("time", "09:30:05", Some(""), None, None, None, true),
            ("time", "09:30:00", Some(""), None, None, None, false),
            ("time", "09:30:00.5", Some(""), None, None, Some(".5"), false),
            ("time", "09:30:05.123", Some(""), None, None, Some("0.001"), false),
            ("time", "09:30:00.002", Some(""), None, None, Some("0.0015"), false),
            ("time", "09:30:00.003", Some(""), None, None, Some("0.0015"), true),
            ("time", "09:30:00.002", Some(""), None, None, Some("0.0025"), true),
            ("time", "09:30:00.003", Some(""), None, None, Some("0.0025"), false),
            ("time", "09:30:05.123", Some(""), None, None, Some("0.0004"), false),
            ("time", "09:30:00.001", Some(""), None, None, Some("2e-3"), true),
            ("time", "09:30:00.002", Some(""), None, None, Some("2e-3"), false),
            ("time", "09:30:05.123", Some(""), None, None, Some("any"), false),
            ("time", "09:30:05", Some(""), None, None, Some(" any "), true),
            ("time", "01:00", None, Some("22:00"), Some("02:00"), Some("3600"), false),
            ("time", "01:30", None, Some("22:00"), Some("02:00"), Some("3600"), true),
            ("time", "00:30", None, Some("22:00"), Some("02:00"), Some("5400"), true),
            ("time", "01:00", None, Some("22:00"), Some("02:00"), Some("5400"), false),
            ("time", "23:30", None, Some("22:00"), Some("02:00"), Some("5400"), false),
            ("time", "23:56:40", Some(""), Some("22:00"), Some("02:00"), Some("7000"), false),
            ("time", "00:36:40", Some(""), Some("22:00"), Some("02:00"), Some("7000"), false),
            ("time", "01:53:20", Some(""), Some("22:00"), Some("02:00"), Some("7000"), true),
            ("time", "00:46:40", Some(""), Some("22:00"), Some("02:00"), Some("10000"), true),
            // datetime-local
            ("datetime-local", "2024-01-01T09:30:05", Some(""), None, None, None, true),
            ("datetime-local", "2024-01-01T09:30", Some(""), None, None, None, false),
            ("datetime-local", "2024-01-01T09:30:05", Some(""), None, None, Some("1"), false),
            ("datetime-local", "2024-01-01T09:30:05.5", Some(""), None, None, Some("0.5"), false),
            ("datetime-local", "2024-01-01T09:30:05.2", Some(""), None, None, Some("0.5"), true),
            ("datetime-local", "2024-03-01T12:00", None, Some("2024-02-28T12:00"), None, Some("172800"), false),
            ("datetime-local", "2024-02-29T12:00", None, Some("2024-02-28T12:00"), None, Some("172800"), true),
            ("datetime-local", "2024-01-01T09:30:05.123", Some(""), None, None, Some("any"), false),
        ];
        for &(ty, live_val, attr_val, min, max, step, expect_invalid) in cases {
            let mut attrs = format!(r#"id="t" type="{ty}""#);
            if let Some(v) = attr_val {
                if !v.is_empty() {
                    attrs.push_str(&format!(r#" value="{v}""#));
                }
            } else {
                attrs.push_str(&format!(r#" value="{live_val}""#));
            }
            if let Some(m) = min {
                attrs.push_str(&format!(r#" min="{m}""#));
            }
            if let Some(m) = max {
                attrs.push_str(&format!(r#" max="{m}""#));
            }
            if let Some(s) = step {
                attrs.push_str(&format!(r#" step="{s}""#));
            }
            let mut doc = parse_html(&format!(r#"<!doctype html><body><input {attrs}></body>"#));
            let t = doc.get_element_by_id("t").unwrap();
            if attr_val.is_some() {
                let el = doc.as_element_mut(t).unwrap();
                el.input_value = live_val.to_string();
                el.dirty_value = true;
            }
            assert_eq!(
                element_matches_selector(&doc, t, ":invalid").unwrap(),
                expect_invalid,
                "{ty} val={live_val} attr={attr_val:?} min={min:?} max={max:?} step={step:?} :invalid"
            );
            assert_eq!(
                element_matches_selector(&doc, t, ":valid").unwrap(),
                !expect_invalid,
                "{ty} val={live_val} attr={attr_val:?} min={min:?} max={max:?} step={step:?} :valid"
            );
        }
    }

    #[test]
    fn typed_input_bad_input_matches_invalid_selector() {
        for (ty, valid_val) in [("number", "42"), ("date", "2024-01-15")] {
            let mut doc = parse_html(&format!(
                r#"<!doctype html><body><form id="f"><input id="i" type="{ty}" value="{valid_val}"></form></body>"#
            ));
            let f = doc.get_element_by_id("f").unwrap();
            let i = doc.get_element_by_id("i").unwrap();
            assert!(element_matches_selector(&doc, i, ":valid").unwrap());
            assert!(element_matches_selector(&doc, f, ":valid").unwrap());

            doc.as_element_mut(i).unwrap().bad_input = true;
            assert!(element_matches_selector(&doc, i, ":invalid").unwrap());
            assert!(element_matches_selector(&doc, f, ":invalid").unwrap());

            doc.as_element_mut(i).unwrap().bad_input = false;
            assert!(element_matches_selector(&doc, i, ":valid").unwrap());
            assert!(element_matches_selector(&doc, f, ":valid").unwrap());
        }
    }

    #[test]
    fn number_step_mismatch_above_2p24_matches_chrome_159() {
        for (min, step, val, expect_invalid) in [
            ("0", "1", "16777216.5", true),
            ("0", "1", "16777216", false),
            ("0", "1", "4503599627370496.5", true),
            ("0", "3", "100000000000000000", false),
        ] {
            let doc = parse_html(&format!(
                r#"<!doctype html><body><form id="f"><input id="n" type="number" min="{min}" step="{step}" value="{val}"></form></body>"#
            ));
            let f = doc.get_element_by_id("f").unwrap();
            let n = doc.get_element_by_id("n").unwrap();
            assert_eq!(
                element_matches_selector(&doc, n, ":invalid").unwrap(),
                expect_invalid,
                "min={min} step={step} val={val} :invalid"
            );
            assert_eq!(
                element_matches_selector(&doc, f, ":invalid").unwrap(),
                expect_invalid,
                "min={min} step={step} val={val} form :invalid"
            );
        }
    }
}
