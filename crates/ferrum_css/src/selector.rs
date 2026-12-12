//! Full CSS3 Selector Parser & Matcher (`querySelector`, `querySelectorAll`, cascade matching).

use crate::values::split_top_level_commas;
use ferrum_html::{Document, ElementData, NodeId, NodeKind};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Specificity(pub u32, pub u32, pub u32);

impl Specificity {
    pub fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0, self.1 + rhs.1, self.2 + rhs.2)
    }
}

#[derive(Debug, Clone, Default)]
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
    Hover,
    Active,
    Focus,
    FocusWithin,
    Link,
    Visited,
    Checked,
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
    Has {
        direct_child: bool,
        selectors: Vec<ComplexSelector>,
    },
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
    let mut list = Vec::new();
    for part in split_top_level_commas(input) {
        if part.is_empty() {
            continue;
        }
        list.push(parse_complex_selector(part)?);
    }
    if list.is_empty() {
        Err(String::from("Empty CSS selector"))
    } else {
        Ok(list)
    }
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

fn parse_complex_selector(raw: &str) -> Result<ComplexSelector, String> {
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

        let (compound, pe, next_i) = parse_compound(s, i)?;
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
            PseudoClass::Not(inner)
            | PseudoClass::Is(inner)
            | PseudoClass::Has {
                selectors: inner,
                ..
            } => {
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
) -> Result<(CompoundSelector, Option<PseudoElement>, usize), String> {
    let bytes = s.as_bytes();
    let start_i = i;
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
                let close = s[i..]
                    .find(']')
                    .ok_or_else(|| String::from("Unclosed attribute selector '['"))?;
                let inner = s[i..i + close].trim();
                i += close + 1;
                comp.attrs.push(parse_attr_matcher(inner)?);
            }
            b':' => {
                let double_colon = i + 1 < bytes.len() && bytes[i + 1] == b':';
                i += if double_colon { 2 } else { 1 };
                let (name, mut next) = read_ident(s, i);
                let lname = name.to_ascii_lowercase();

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
                if double_colon {
                    // Unsupported pseudo-element (e.g. `::-webkit-scrollbar`) -> guarantee non-match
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
                    ("hover", None) => PseudoClass::Hover,
                    ("active", None) => PseudoClass::Active,
                    ("focus" | "focus-visible", None) => PseudoClass::Focus,
                    ("focus-within", None) => PseudoClass::FocusWithin,
                    ("link", None) | ("any-link", None) => PseudoClass::Link,
                    ("visited", None) => PseudoClass::Visited,
                    ("checked", None) => PseudoClass::Checked,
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
                    ("not", Some(inner)) => PseudoClass::Not(parse_selector_list(inner)?),
                    ("is" | "matches", Some(inner)) => PseudoClass::Is(parse_selector_list(inner)?),
                    ("where", Some(inner)) => PseudoClass::Where(parse_selector_list(inner)?),
                    ("has", Some(inner)) => {
                        let trimmed = inner.trim();
                        let (direct_child, rest) = if let Some(r) = trimmed.strip_prefix('>') {
                            (true, r.trim())
                        } else {
                            (false, trimmed)
                        };
                        match parse_selector_list(rest) {
                            Ok(selectors) => PseudoClass::Has {
                                direct_child,
                                selectors,
                            },
                            Err(_) => PseudoClass::Unknown(lname),
                        }
                    }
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
    matches_step(doc, node, sel, sel.parts.len() - 1, state)
}

fn matches_step(
    doc: &Document,
    node: NodeId,
    sel: &ComplexSelector,
    idx: usize,
    state: &InteractionState,
) -> bool {
    let Some(el) = doc.as_element(node) else {
        return false;
    };
    if !matches_compound(doc, node, el, &sel.parts[idx], state) {
        return false;
    }
    if idx == 0 {
        return true;
    }

    let comb = sel.combinators[idx - 1];
    match comb {
        Combinator::Child => {
            if let Some(parent) = doc.nodes[node.0].parent {
                matches_step(doc, parent, sel, idx - 1, state)
            } else {
                false
            }
        }
        Combinator::Descendant => {
            let mut cur = doc.nodes[node.0].parent;
            while let Some(p) = cur {
                if doc.as_element(p).is_some() && matches_step(doc, p, sel, idx - 1, state) {
                    return true;
                }
                cur = doc.nodes[p.0].parent;
            }
            false
        }
        Combinator::NextSibling => {
            if let Some(prev_el) = prev_element_sibling(doc, node) {
                matches_step(doc, prev_el, sel, idx - 1, state)
            } else {
                false
            }
        }
        Combinator::SubsequentSibling => {
            let mut cur = prev_element_sibling(doc, node);
            while let Some(prev_el) = cur {
                if matches_step(doc, prev_el, sel, idx - 1, state) {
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
    for ps in &comp.pseudos {
        if !matches_pseudo(doc, node, el, ps, state) {
            return false;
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

fn matches_pseudo(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    ps: &PseudoClass,
    state: &InteractionState,
) -> bool {
    let parent_is_el = doc.nodes[node.0]
        .parent
        .is_some_and(|p| matches!(doc.nodes[p.0].kind, NodeKind::Element(_)));
    match ps {
        PseudoClass::Root => {
            doc.document_element() == Some(node)
                || doc.nodes[node.0]
                    .parent
                    .is_some_and(|p| matches!(doc.nodes[p.0].kind, NodeKind::Document))
        }
        PseudoClass::Hover => state.hovered.contains(&node),
        PseudoClass::Active => state.active == Some(node),
        PseudoClass::Focus => state.focused == Some(node),
        PseudoClass::FocusWithin => state
            .focused
            .is_some_and(|f| f == node || doc.ancestors(f).into_iter().any(|a| a == node)),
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
        PseudoClass::Checked => match el.tag_name.as_str() {
            "input" => {
                let t = el.get_attr("type").unwrap_or("text");
                (t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"))
                    && el.checked
            }
            "option" => el.selected,
            _ => false,
        },
        PseudoClass::Disabled => is_form_enableable(el) && el.disabled,
        PseudoClass::Enabled => is_form_enableable(el) && !el.disabled,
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
            .any(|s| s.pseudo_element.is_none() && matches_complex(doc, node, s, state)),
        PseudoClass::Is(list) | PseudoClass::Where(list) => list
            .iter()
            .any(|s| s.pseudo_element.is_none() && matches_complex(doc, node, s, state)),
        PseudoClass::Has {
            direct_child,
            selectors,
        } => {
            let candidates = if *direct_child {
                doc.element_children(node)
            } else {
                doc.descendants(node)
            };
            candidates.into_iter().any(|cand| {
                doc.as_element(cand).is_some()
                    && selectors
                        .iter()
                        .any(|s| s.pseudo_element.is_none() && matches_complex(doc, cand, s, state))
            })
        }
        PseudoClass::Unknown(_) => false,
    }
}

fn is_form_enableable(el: &ElementData) -> bool {
    match el.tag_name.as_str() {
        "button" | "select" | "textarea" | "optgroup" | "option" | "fieldset" => true,
        "input" => !el
            .get_attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        _ => false,
    }
}

fn matches_an_plus_b(index: i32, a: i32, b: i32) -> bool {
    if a == 0 {
        index == b
    } else {
        let diff = index - b;
        diff % a == 0 && diff / a >= 0
    }
}

pub fn query_selector(
    doc: &Document,
    root: NodeId,
    selector_str: &str,
) -> Result<Option<NodeId>, String> {
    let list = parse_selector_list(selector_str)?;
    let state = InteractionState::default();
    for id in doc.descendants(root) {
        if doc.as_element(id).is_some()
            && list
                .iter()
                .any(|s| s.pseudo_element.is_none() && matches_complex(doc, id, s, &state))
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub fn query_selector_all(
    doc: &Document,
    root: NodeId,
    selector_str: &str,
) -> Result<Vec<NodeId>, String> {
    let list = parse_selector_list(selector_str)?;
    let state = InteractionState::default();
    let mut out = Vec::new();
    for id in doc.descendants(root) {
        if doc.as_element(id).is_some()
            && list
                .iter()
                .any(|s| s.pseudo_element.is_none() && matches_complex(doc, id, s, &state))
        {
            out.push(id);
        }
    }
    Ok(out)
}

pub fn element_matches_selector(
    doc: &Document,
    node: NodeId,
    selector_str: &str,
) -> Result<bool, String> {
    let list = parse_selector_list(selector_str)?;
    let state = InteractionState::default();
    Ok(list
        .iter()
        .any(|s| s.pseudo_element.is_none() && matches_complex(doc, node, s, &state)))
}
