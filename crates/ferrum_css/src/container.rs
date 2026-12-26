//! CSS Conditional Rules 5. Query subjects inherit a chain of flat-tree
//! ancestors. Each size query selects *one* eligible container for all of
//! its conditions; container units choose a container per axis.
use crate::{
    ComputedStyle, Display, MediaViewport,
    values::{UnitContext, parse_px},
};
use ferrum_html::NodeId;
use std::{collections::HashMap, sync::Arc};

pub type Sizes = HashMap<NodeId, (f32, f32)>;
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    InlineSize,
    Size,
}

impl ContainerType {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "inline-size" => Some(Self::InlineSize),
            "size" => Some(Self::Size),
            _ => None,
        }
    }
    pub fn css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::InlineSize => "inline-size",
            Self::Size => "size",
        }
    }
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "none"
                | "initial"
                | "inherit"
                | "unset"
                | "revert"
                | "revert-layer"
                | "default"
                | "and"
                | "or"
                | "not"
        )
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .chars()
            .all(|c| c == '_' || c == '-' || c.is_ascii_alphanumeric() || !c.is_ascii())
}
fn names(raw: &str) -> Option<String> {
    if raw.trim().eq_ignore_ascii_case("none") {
        return Some(String::new());
    }
    let names: Vec<_> = raw.split_ascii_whitespace().collect();
    (!names.is_empty() && names.iter().all(|n| valid_name(n))).then(|| names.join(" "))
}
pub(crate) fn apply(style: &mut ComputedStyle, property: &str, raw: &str) {
    match property {
        "container-type" => {
            if let Some(kind) = ContainerType::parse(raw) {
                style.container_type = kind;
            }
        }
        "container-name" => {
            if let Some(v) = names(raw) {
                style.container_name = v;
            }
        }
        "container" => {
            let (names_raw, kind) = raw.split_once('/').unwrap_or((raw, "normal"));
            if let (Some(kind), Some(names)) = (ContainerType::parse(kind), names(names_raw)) {
                style.container_type = kind;
                style.container_name = names;
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone)]
pub struct Query {
    name: Option<String>,
    axes: u8,
    tests: Condition,
}

impl Query {
    /// Approximate heap footprint of this container query (for cache budgets).
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.name.as_ref().map_or(0, |n| n.len().saturating_add(24)));
        bytes = bytes.saturating_add(self.tests.estimated_bytes());
        bytes
    }
}

impl Condition {
    fn estimated_bytes(&self) -> usize {
        match self {
            Condition::All(list) | Condition::Any(list) => list.iter().fold(
                std::mem::size_of::<Self>(),
                |acc, item| acc.saturating_add(item.estimated_bytes()),
            ),
            Condition::Not(inner) => std::mem::size_of::<Self>()
                .saturating_add(inner.estimated_bytes()),
            Condition::Style(name, value) => std::mem::size_of::<Self>()
                .saturating_add(name.len().saturating_add(24))
                .saturating_add(value.as_ref().map_or(0, |v| v.len().saturating_add(24))),
            Condition::Size(_, tests) => tests.iter().fold(
                std::mem::size_of::<Self>(),
                |acc, (_, value)| acc.saturating_add(value.len().saturating_add(32)),
            ),
            Condition::Orientation(_) => std::mem::size_of::<Self>(),
        }
    }
}
#[derive(Debug, Clone)]
enum Condition {
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
    Style(String, Option<String>),
    Size(Feature, Vec<(Op, String)>),
    Orientation(bool),
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Feature {
    Width,
    Height,
    Ratio,
}
const INLINE: u8 = 1;
const BLOCK: u8 = 2;
impl Feature {
    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "width" | "inline-size" => Some(Self::Width),
            "height" | "block-size" => Some(Self::Height),
            "aspect-ratio" => Some(Self::Ratio),
            _ => None,
        }
    }
    fn axis(self) -> u8 {
        match self {
            Self::Width => INLINE,
            Self::Height => BLOCK,
            Self::Ratio => INLINE | BLOCK,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}
impl Op {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "<" => Some(Self::Lt),
            "<=" => Some(Self::Le),
            "=" => Some(Self::Eq),
            ">=" => Some(Self::Ge),
            ">" => Some(Self::Gt),
            _ => None,
        }
    }
    fn swap(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Eq => Self::Eq,
            Self::Ge => Self::Le,
            Self::Gt => Self::Lt,
        }
    }
    fn test(self, a: f32, b: f32) -> bool {
        match self {
            Self::Lt => a < b,
            Self::Le => a <= b,
            Self::Eq => a == b,
            Self::Ge => a >= b,
            Self::Gt => a > b,
        }
    }
}
impl Query {
    pub(crate) fn parse(raw: &str) -> Option<Arc<Self>> {
        let raw = raw.trim();
        if raw.len() > 8192 {
            return None;
        }
        let mut parts = raw.splitn(2, char::is_whitespace);
        let first = parts.next()?;
        let (name, condition) = if first.starts_with('(')
            || first.eq_ignore_ascii_case("not")
            || first.to_ascii_lowercase().starts_with("style(")
        {
            (None, raw)
        } else if valid_name(first) {
            (Some(first.to_owned()), parts.next()?.trim())
        } else {
            return None;
        };
        let mut axes = 0;
        let tests = Condition::parse(condition, 0, &mut axes)?;
        Some(Arc::new(Self { name, axes, tests }))
    }
}

// Consume one parenthesized term without splitting nested calc(), style()
// or quoted custom property values. Reject incomplete rules.
fn group(text: &str) -> Option<(&str, &str)> {
    let mut depth = 1;
    let mut quote = None;
    let mut escaped = false;
    for (i, c) in text.strip_prefix('(')?.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if let Some(mark) = quote {
            if c == mark {
                quote = None
            }
            continue;
        }
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[1..i + 1], text[i + 2..].trim_start()));
                }
            }
            '"' | '\'' => quote = Some(c),
            _ => {}
        }
    }
    None
}
fn keyword<'a>(value: &'a str, word: &str) -> Option<&'a str> {
    if !value.get(..word.len())?.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = &value[word.len()..];
    rest.starts_with(char::is_whitespace)
        .then(|| rest.trim_start())
}
impl Condition {
    fn parse(raw: &str, depth: u8, axes: &mut u8) -> Option<Self> {
        if depth > 28 || raw.is_empty() {
            return None;
        }
        let neg = keyword(raw, "not");
        let mut rest = neg.unwrap_or(raw);
        let mut items = Vec::new();
        let mut all = None;
        loop {
            let is_style = rest
                .get(..6)
                .is_some_and(|s| s.eq_ignore_ascii_case("style("));
            if is_style {
                rest = &rest[5..];
            }
            let (term, tail) = group(rest)?;
            let term = term.trim();
            let c = if is_style {
                let (name, value) = if let Some((name, v)) = term.split_once(':') {
                    (name.trim(), Some(v.trim().to_owned()))
                } else {
                    (term, None)
                };
                if !name.starts_with("--") || !valid_name(name) {
                    return None;
                }
                Self::Style(name.to_owned(), value)
            } else if term.starts_with('(')
                || keyword(term, "not").is_some()
                || term
                    .get(..6)
                    .is_some_and(|s| s.eq_ignore_ascii_case("style("))
            {
                Self::parse(term, depth + 1, axes)?
            } else {
                Self::size(&term.to_ascii_lowercase(), axes)?
            };
            items.push(c);
            if tail.is_empty() {
                break;
            }
            if neg.is_some() || items.len() > 128 {
                return None;
            }
            let is_and = keyword(tail, "and");
            if all.is_some_and(|prev| prev != is_and.is_some()) {
                return None;
            }
            all = Some(is_and.is_some());
            rest = is_and.or_else(|| keyword(tail, "or"))?;
        }
        if neg.is_some() {
            Some(Self::Not(Box::new(items.pop()?)))
        } else if items.len() == 1 {
            items.pop()
        } else if all? {
            Some(Self::All(items))
        } else {
            Some(Self::Any(items))
        }
    }

    fn size(raw: &str, axes: &mut u8) -> Option<Self> {
        if let Some((name, value)) = raw.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if value.is_empty() {
                return None;
            }
            if name == "orientation" {
                *axes |= INLINE | BLOCK;
                return match value {
                    "portrait" => Some(Self::Orientation(true)),
                    "landscape" => Some(Self::Orientation(false)),
                    _ => None,
                };
            }
            let (op, feature) = if let Some(n) = name.strip_prefix("min-") {
                (Op::Ge, n)
            } else if let Some(n) = name.strip_prefix("max-") {
                (Op::Le, n)
            } else {
                (Op::Eq, name)
            };
            let f = Feature::parse(feature)?;
            *axes |= f.axis();
            return Some(Self::Size(f, vec![(op, value.to_owned())]));
        }
        if raw == "orientation" {
            *axes |= INLINE | BLOCK;
            return Some(Self::All(Vec::new()));
        }
        if let Some(f) = Feature::parse(raw) {
            *axes |= f.axis();
            return Some(Self::Size(f, Vec::new()));
        }
        let mut parts = Vec::new();
        let mut ops = Vec::new();
        let mut rest = raw;
        while let Some(at) = rest.find(['<', '>', '=']) {
            let a = rest[..at].trim();
            if a.is_empty() || ops.len() > 1 {
                return None;
            }
            parts.push(a);
            let n = if rest[at + 1..].starts_with('=') {
                2
            } else {
                1
            };
            ops.push(Op::parse(&rest[at..at + n])?);
            rest = rest[at + n..].trim_start();
        }
        if rest.is_empty() {
            return None;
        }
        parts.push(rest);
        let (f, checks) = match (&parts[..], &ops[..]) {
            ([a, b], &[op]) => {
                if let Some(f) = Feature::parse(a) {
                    (f, vec![(op, (*b).into())])
                } else {
                    (Feature::parse(b)?, vec![(op.swap(), (*a).into())])
                }
            }
            ([lo, feature, hi], &[l, r])
                if (matches!(l, Op::Lt | Op::Le) && matches!(r, Op::Lt | Op::Le))
                    || (matches!(l, Op::Gt | Op::Ge) && matches!(r, Op::Gt | Op::Ge)) =>
            {
                (
                    Feature::parse(feature)?,
                    vec![(l.swap(), (*lo).into()), (r, (*hi).into())],
                )
            }
            _ => return None,
        };
        *axes |= f.axis();
        Some(Self::Size(f, checks))
    }

    fn eval(&self, ancestor: &Ancestor, ctx: UnitContext) -> Option<bool> {
        let (w, h) = ancestor.size.unwrap_or_default();
        match self {
            Self::Not(c) => Some(!c.eval(ancestor, ctx)?),
            Self::All(cs) | Self::Any(cs) => {
                let all = matches!(self, Self::All(_));
                let mut unknown = false;
                for c in cs {
                    match c.eval(ancestor, ctx) {
                        Some(v) if v != all => return Some(v),
                        None => unknown = true,
                        _ => {}
                    }
                }
                (!unknown).then_some(all)
            }
            Self::Style(key, expected) => Some(
                ancestor
                    .style
                    .custom_props
                    .get(key)
                    .is_some_and(|s| expected.as_deref().is_none_or(|v| s.trim() == v)),
            ),
            Self::Orientation(portrait) => Some((h >= w) == *portrait),
            Self::Size(f, checks) => {
                let a = match f {
                    Feature::Width => w,
                    Feature::Height => h,
                    Feature::Ratio => w / h,
                };
                if checks.is_empty() {
                    return Some(a != 0. && !a.is_nan());
                }
                for (op, raw) in checks {
                    let v = if *f == Feature::Ratio {
                        let (u, d) = raw.split_once('/').unwrap_or((raw, "1"));
                        let (u, d) = (u.trim().parse::<f32>().ok()?, d.trim().parse::<f32>().ok()?);
                        if u < 0. || d < 0. || !u.is_finite() || !d.is_finite() {
                            return None;
                        }
                        u / d
                    } else {
                        if raw.contains('%') {
                            return None;
                        }
                        parse_px(raw, ctx)?
                    };
                    if !op.test(a, v) {
                        return Some(false);
                    }
                }
                Some(true)
            }
        }
    }
}
#[derive(Clone)]
struct Ancestor {
    style: ComputedStyle,
    size: Option<(f32, f32)>,
    units: (f32, f32),
}
#[derive(Clone)]
pub(crate) struct Context<'a> {
    path: Vec<Ancestor>,
    sizes: &'a Sizes,
    viewport: MediaViewport,
}
impl<'a> Context<'a> {
    pub fn new(sizes: &'a Sizes, viewport: MediaViewport) -> Self {
        Self {
            path: Vec::new(),
            sizes,
            viewport,
        }
    }
    pub fn truncate(&mut self, depth: usize) {
        self.path.truncate(depth)
    }
    pub fn parent_style(&self) -> Option<&ComputedStyle> {
        self.path.last().map(|a| &a.style)
    }
    pub fn units(&self) -> (f32, f32) {
        self.path
            .last()
            .map_or((self.viewport.width, self.viewport.height), |a| a.units)
    }
    pub fn enter(&mut self, id: NodeId, style: &ComputedStyle) {
        let mut units = self.units();
        let size = self.sizes.get(&id).copied();
        if let Some((w, h)) = size {
            match style.container_type {
                ContainerType::Normal => {}
                ContainerType::Size => units = (w, h),
                ContainerType::InlineSize => units.0 = w,
            }
        }
        self.path.push(Ancestor {
            style: style.clone(),
            size,
            units,
        });
    }
    pub fn matches(&self, query: &Query, root: f32) -> bool {
        for a in self.path.iter().rev() {
            if query.name.as_ref().is_some_and(|name| {
                !a.style
                    .container_name
                    .split_ascii_whitespace()
                    .any(|s| s == name)
            }) {
                continue;
            }
            if query.axes != 0 {
                match a.style.container_type {
                    ContainerType::Normal => continue,
                    ContainerType::InlineSize if query.axes & BLOCK != 0 => continue,
                    _ => {}
                }
                // A matching container with no measurable principal box
                // makes the result unknown, not a match on a further ancestor.
                if a.size.is_none()
                    || matches!(
                        a.style.display,
                        Display::None
                            | Display::Contents
                            | Display::Inline
                            | Display::InlineListItem
                            | Display::Ruby
                            | Display::RubyBase
                            | Display::RubyText
                    )
                {
                    return false;
                }
            }
            return query.tests.eval(
                a,
                UnitContext {
                    font_size: a.style.font_size,
                    root_font_size: root,
                    viewport_w: self.viewport.width,
                    viewport_h: self.viewport.height,
                    container: Some(a.units),
                },
            ) == Some(true);
        }
        false
    }
}
