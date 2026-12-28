//! Full CSS3 Selector Parser & Matcher (`querySelector`, `querySelectorAll`, cascade matching).

use crate::values::split_top_level_commas;
use ferrum_html::{Document, ElementData, NodeId, NodeKind};
use std::collections::HashSet;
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
    Indeterminate,
    Disabled,
    Enabled,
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
                    ("indeterminate", None) => PseudoClass::Indeterminate,
                    ("disabled", None) => PseudoClass::Disabled,
                    ("enabled", None) => PseudoClass::Enabled,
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
            "input" => {
                let t = el.get_attr("type").unwrap_or("text");
                (t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"))
                    && el.checked
            }
            "option" => el.selected,
            _ => false,
        },
        PseudoClass::Indeterminate => {
            el.tag_name == "progress" && el.get_attr("value").is_none()
        }
        PseudoClass::Disabled => is_form_enableable(el) && is_actually_disabled(doc, node, el),
        PseudoClass::Enabled => is_form_enableable(el) && !is_actually_disabled(doc, node, el),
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
}
