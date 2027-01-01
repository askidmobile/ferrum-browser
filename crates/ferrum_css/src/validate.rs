//! CSSOM Property-Value Grammar Validation, Canonicalization, and CSS Display Level 3 Parsing.
//!
//! Validates declaration values at parse time so invalid syntax is cleanly dropped in
//! stylesheets, `el.style.setProperty`, `el.style.<prop> = ...`, `CSS.supports()`, and `@supports`.

use crate::style::Display;
use crate::values::split_top_level_spaces;

impl Display {
    /// Parses a CSS Display Level 3 value (single-keyword legacy/box/internal values or
    /// multi-keyword `<display-outside> || <display-inside>` / `<display-listitem>`).
    /// Returns `None` for invalid combinations or unsupported values (e.g. `run-in`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut iter = trimmed.split_ascii_whitespace();
        let t1 = iter.next()?;
        let t2 = iter.next();
        let t3 = iter.next();
        if iter.next().is_some() {
            return None;
        }

        // Single-token fast path (handles legacy/box/internal values that cannot combine).
        if t2.is_none() {
            return match t1.to_ascii_lowercase().as_str() {
                "none" => Some(Self::None),
                "contents" => Some(Self::Contents),
                "block" | "flow" => Some(Self::Block),
                "inline" => Some(Self::Inline),
                "inline-block" => Some(Self::InlineBlock),
                "flow-root" => Some(Self::FlowRoot),
                "list-item" => Some(Self::ListItem),
                "flex" | "-webkit-box" | "-webkit-flex" => Some(Self::Flex),
                "inline-flex" | "-webkit-inline-flex" | "-webkit-inline-box" => {
                    Some(Self::InlineFlex)
                }
                "grid" => Some(Self::Grid),
                "inline-grid" => Some(Self::InlineGrid),
                "table" => Some(Self::Table),
                "inline-table" => Some(Self::InlineTable),
                "table-row-group" => Some(Self::TableRowGroup),
                "table-header-group" => Some(Self::TableHeaderGroup),
                "table-footer-group" => Some(Self::TableFooterGroup),
                "table-row" => Some(Self::TableRow),
                "table-column-group" => Some(Self::TableColumnGroup),
                "table-column" => Some(Self::TableColumn),
                "table-cell" => Some(Self::TableCell),
                "table-caption" => Some(Self::TableCaption),
                "ruby" => Some(Self::Ruby),
                "ruby-base" => Some(Self::RubyBase),
                "ruby-text" => Some(Self::RubyText),
                "math" => Some(Self::Math),
                _ => None,
            };
        }

        // Multi-keyword CSS Display 3 grammar:
        //   <display-outside> || <display-inside>
        //   <display-outside>? && [ flow | flow-root ]? && list-item
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Outside {
            Block,
            Inline,
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Inside {
            Flow,
            FlowRoot,
            Table,
            Flex,
            Grid,
            Ruby,
            Math,
        }

        let mut outside: Option<Outside> = None;
        let mut inside: Option<Inside> = None;
        let mut list_item = false;

        for tok in [Some(t1), t2, t3].into_iter().flatten() {
            match tok.to_ascii_lowercase().as_str() {
                "block" => {
                    if outside.replace(Outside::Block).is_some() {
                        return None;
                    }
                }
                "inline" => {
                    if outside.replace(Outside::Inline).is_some() {
                        return None;
                    }
                }
                "flow" => {
                    if inside.replace(Inside::Flow).is_some() {
                        return None;
                    }
                }
                "flow-root" => {
                    if inside.replace(Inside::FlowRoot).is_some() {
                        return None;
                    }
                }
                "table" => {
                    if inside.replace(Inside::Table).is_some() {
                        return None;
                    }
                }
                "flex" => {
                    if inside.replace(Inside::Flex).is_some() {
                        return None;
                    }
                }
                "grid" => {
                    if inside.replace(Inside::Grid).is_some() {
                        return None;
                    }
                }
                "ruby" => {
                    if inside.replace(Inside::Ruby).is_some() {
                        return None;
                    }
                }
                "math" => {
                    if inside.replace(Inside::Math).is_some() {
                        return None;
                    }
                }
                "list-item" => {
                    if list_item {
                        return None;
                    }
                    list_item = true;
                }
                _ => return None,
            }
        }

        if list_item {
            let out = outside.unwrap_or(Outside::Block);
            let ins = inside.unwrap_or(Inside::Flow);
            return match (out, ins) {
                (Outside::Block, Inside::Flow) => Some(Self::ListItem),
                (Outside::Block, Inside::FlowRoot) => Some(Self::FlowRootListItem),
                (Outside::Inline, Inside::Flow) => Some(Self::InlineListItem),
                (Outside::Inline, Inside::FlowRoot) => Some(Self::InlineFlowRootListItem),
                _ => None,
            };
        }

        let ins = inside.unwrap_or(Inside::Flow);
        let out = outside.unwrap_or(match ins {
            Inside::Ruby | Inside::Math => Outside::Inline,
            _ => Outside::Block,
        });
        Some(match (out, ins) {
            (Outside::Block, Inside::Flow) => Self::Block,
            (Outside::Block, Inside::FlowRoot) => Self::FlowRoot,
            (Outside::Block, Inside::Flex) => Self::Flex,
            (Outside::Block, Inside::Grid) => Self::Grid,
            (Outside::Block, Inside::Table) => Self::Table,
            (Outside::Block, Inside::Ruby) => Self::BlockRuby,
            (Outside::Block, Inside::Math) => Self::BlockMath,
            (Outside::Inline, Inside::Flow) => Self::Inline,
            (Outside::Inline, Inside::FlowRoot) => Self::InlineBlock,
            (Outside::Inline, Inside::Flex) => Self::InlineFlex,
            (Outside::Inline, Inside::Grid) => Self::InlineGrid,
            (Outside::Inline, Inside::Table) => Self::InlineTable,
            (Outside::Inline, Inside::Ruby) => Self::Ruby,
            (Outside::Inline, Inside::Math) => Self::Math,
        })
    }

    /// Canonical CSS Display Level 3 serialization (both specified and computed).
    pub const fn css_text(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::InlineBlock => "inline-block",
            Self::FlowRoot => "flow-root",
            Self::ListItem => "list-item",
            Self::InlineListItem => "inline list-item",
            Self::FlowRootListItem => "flow-root list-item",
            Self::InlineFlowRootListItem => "inline flow-root list-item",
            Self::Flex => "flex",
            Self::InlineFlex => "inline-flex",
            Self::Grid => "grid",
            Self::InlineGrid => "inline-grid",
            Self::Table => "table",
            Self::InlineTable => "inline-table",
            Self::TableRowGroup => "table-row-group",
            Self::TableHeaderGroup => "table-header-group",
            Self::TableFooterGroup => "table-footer-group",
            Self::TableRow => "table-row",
            Self::TableColumnGroup => "table-column-group",
            Self::TableColumn => "table-column",
            Self::TableCell => "table-cell",
            Self::TableCaption => "table-caption",
            Self::Math => "math",
            Self::BlockMath => "block math",
            Self::Ruby => "ruby",
            Self::BlockRuby => "block ruby",
            Self::RubyBase => "ruby-base",
            Self::RubyText => "ruby-text",
            Self::Contents => "contents",
            Self::None => "none",
        }
    }

    /// CSS Display Level 3 §2.7 / CSS 2.1 §9.7 blockification (for floats, abspos,
    /// flex/grid items, fullscreen, etc.). Does NOT alter `none` or `contents`
    /// (root `contents` is handled separately).
    pub const fn blockify(self) -> Self {
        match self {
            Self::Inline
            | Self::InlineBlock
            | Self::TableRowGroup
            | Self::TableHeaderGroup
            | Self::TableFooterGroup
            | Self::TableRow
            | Self::TableColumnGroup
            | Self::TableColumn
            | Self::TableCell
            | Self::TableCaption
            | Self::RubyBase
            | Self::RubyText => Self::Block,
            Self::InlineTable => Self::Table,
            Self::InlineFlex => Self::Flex,
            Self::InlineGrid => Self::Grid,
            Self::InlineListItem => Self::ListItem,
            Self::InlineFlowRootListItem => Self::FlowRootListItem,
            Self::Ruby => Self::BlockRuby,
            Self::Math => Self::BlockMath,
            other => other,
        }
    }

    /// CSS Display Level 3 §2.7 / CSS Ruby 1 §2.2 inlinification (for descendants of ruby).
    pub const fn inlinify(self) -> Self {
        match self {
            Self::Block | Self::FlowRoot => Self::InlineBlock,
            Self::Flex => Self::InlineFlex,
            Self::Grid => Self::InlineGrid,
            Self::Table => Self::InlineTable,
            Self::ListItem => Self::InlineListItem,
            Self::FlowRootListItem => Self::InlineFlowRootListItem,
            Self::BlockRuby => Self::Ruby,
            Self::BlockMath => Self::Math,
            other => other,
        }
    }

    /// True if the outer display type is inline-level.
    pub const fn is_inline_outside(self) -> bool {
        matches!(
            self,
            Self::Inline
                | Self::InlineBlock
                | Self::InlineFlex
                | Self::InlineGrid
                | Self::InlineTable
                | Self::InlineListItem
                | Self::InlineFlowRootListItem
                | Self::Ruby
                | Self::Math
        )
    }

    /// True if the outer display type is block-level.
    pub const fn is_block_outside(self) -> bool {
        matches!(
            self,
            Self::Block
                | Self::FlowRoot
                | Self::ListItem
                | Self::FlowRootListItem
                | Self::Flex
                | Self::Grid
                | Self::Table
                | Self::BlockRuby
                | Self::BlockMath
        )
    }

    /// True if this display creates an atomic inline-level box.
    pub const fn is_atomic_inline(self) -> bool {
        matches!(
            self,
            Self::InlineBlock
                | Self::InlineFlex
                | Self::InlineGrid
                | Self::InlineTable
                | Self::InlineFlowRootListItem
        )
    }

    pub const fn is_table(self) -> bool {
        matches!(self, Self::Table | Self::InlineTable)
    }

    pub const fn is_table_row_group(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup | Self::TableHeaderGroup | Self::TableFooterGroup
        )
    }

    pub const fn is_table_internal(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup
                | Self::TableHeaderGroup
                | Self::TableFooterGroup
                | Self::TableRow
                | Self::TableColumnGroup
                | Self::TableColumn
                | Self::TableCell
                | Self::TableCaption
        )
    }

    pub const fn is_layout_internal(self) -> bool {
        self.is_table_internal() || matches!(self, Self::RubyBase | Self::RubyText)
    }

    pub const fn is_list_item(self) -> bool {
        matches!(
            self,
            Self::ListItem
                | Self::FlowRootListItem
                | Self::InlineListItem
                | Self::InlineFlowRootListItem
        )
    }

    pub const fn is_flow_root(self) -> bool {
        matches!(
            self,
            Self::FlowRoot | Self::FlowRootListItem | Self::InlineFlowRootListItem
        )
    }

    pub const fn establishes_bfc(self) -> bool {
        matches!(
            self,
            Self::FlowRoot
                | Self::FlowRootListItem
                | Self::InlineBlock
                | Self::InlineFlowRootListItem
                | Self::Table
                | Self::InlineTable
                | Self::TableCell
                | Self::TableCaption
                | Self::Flex
                | Self::InlineFlex
                | Self::Grid
                | Self::InlineGrid
        )
    }

    pub const fn is_ruby_container(self) -> bool {
        matches!(
            self,
            Self::Ruby | Self::BlockRuby | Self::RubyBase | Self::RubyText
        )
    }
}

pub fn is_css_wide_keyword(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

pub fn has_balanced_delimiters(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;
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
            b'"' | b'\'' => quote = Some(b),
            b'\\' if i + 1 < bytes.len() => {
                i += 2;
                continue;
            }
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'{' => stack.push(b'}'),
            b')' | b']' | b'}' => {
                if stack.pop() != Some(b) {
                    return false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    quote.is_none() && stack.is_empty()
}

pub fn contains_var_or_env(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    if lower.contains("env(") {
        return true;
    }
    let mut rest = lower.as_str();
    while let Some(idx) = rest.find("var(") {
        let after = rest[idx + 4..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if after.starts_with("--") {
            return true;
        }
        rest = &rest[idx + 4..];
    }
    false
}

fn is_math_fn(tok: &str) -> bool {
    !tok.starts_with('(')
        && tok.contains('(')
        && tok.ends_with(')')
        && has_balanced_delimiters(tok)
}

pub(crate) fn is_valid_number(tok: &str) -> Option<f64> {
    let bytes = tok.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = usize::from(matches!(bytes[0], b'+' | b'-'));
    let mut has_int_digits = false;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        has_int_digits = true;
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        // CSS Syntax 3 §4.3.3: a decimal point must be followed by at least one digit.
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    } else if !has_int_digits {
        return None;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let v: f64 = tok.parse().ok()?;
    v.is_finite().then_some(v)
}

fn is_valid_integer(tok: &str) -> Option<i32> {
    if tok.is_empty() {
        return None;
    }
    let digits = tok
        .strip_prefix('+')
        .or_else(|| tok.strip_prefix('-'))
        .unwrap_or(tok);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tok.parse::<i32>().ok()
}

/// Validates an integer/number-only math function like `calc(34.1)`, `calc(1e-2)`,
/// `calc(36px / 1rem)`, `sign(10px)`, `sqrt(4)`, or `calc(sibling-index() - 2)`
/// via `ferrum_css::values::math`.
fn is_unitless_math_fn(tok: &str) -> bool {
    is_math_fn(tok)
        && crate::values::math::integer_with_sibling(
            tok,
            crate::UnitContext::default(),
            1,
            -10_000,
            10_000,
        )
        .is_some()
}

const LENGTH_UNITS: &[&str] = &[
    "px", "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh",
    "vw", "vh", "vi", "vb", "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax",
    "lvw", "lvh", "lvi", "lvb", "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax",
    "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "cm", "mm", "q", "in", "pt", "pc",
];

pub(crate) fn is_unitless_zero(tok: &str) -> bool {
    if is_valid_number(tok).is_none() {
        return false;
    }
    let mantissa = tok.split_once(['e', 'E']).map_or(tok, |(m, _)| m);
    !mantissa.bytes().any(|b| matches!(b, b'1'..=b'9'))
}

fn parse_length_or_pct_value(tok: &str) -> Option<(f64, bool)> {
    if is_unitless_zero(tok) {
        return Some((0.0, false));
    }
    if let Some(num) = tok.strip_suffix('%') {
        return Some((is_valid_number(num)?, true));
    }
    // Split the complete alphabetic unit suffix so `2rem`, `rex`, `rch`, and `svw`
    // match their full unit instead of short-circuiting on `em`, `ex`, `ch`, or `vw`.
    let unit_start = tok.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len();
    if unit_start == 0 || unit_start == tok.len() {
        return None;
    }
    let unit = tok[unit_start..].to_ascii_lowercase();
    if LENGTH_UNITS.contains(&unit.as_str()) {
        return Some((is_valid_number(&tok[..unit_start])?, false));
    }
    None
}

fn is_nonneg_length_or_pct(tok: &str) -> bool {
    canonical_length_or_pct(tok, false).is_some()
}

pub(crate) fn canonical_length_or_pct(tok: &str, allow_negative: bool) -> Option<String> {
    let tok = tok.trim();
    if tok.is_empty() {
        return None;
    }
    if is_unitless_zero(tok) {
        return Some("0px".to_owned());
    }
    if is_math_fn(tok) {
        // Pure unitless `<number>` math expressions (e.g. `calc(0)`, `calc(10)`) are NOT `<length-percentage>`.
        if crate::values::math::number(tok, crate::UnitContext::default()).is_some() {
            return None;
        }
        return crate::values::parse_length(tok, crate::UnitContext::default())
            .filter(|v| !matches!(v, crate::LengthVal::Auto | crate::LengthVal::None))
            .map(|_| tok.to_owned());
    }
    let (val, is_pct) = parse_length_or_pct_value(tok)?;
    if !allow_negative && val < 0.0 {
        return None;
    }
    if is_pct {
        Some(tok.to_owned())
    } else {
        let unit_start = tok.trim_end_matches(|c: char| c.is_ascii_alphabetic()).len();
        let num_part = &tok[..unit_start];
        let unit_low = tok[unit_start..].to_ascii_lowercase();
        Some(format!("{num_part}{unit_low}"))
    }
}

fn canonical_fit_content_fn(tok: &str) -> Option<String> {
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("fit-content(") && tok.ends_with(')') {
        let inner = canonical_length_or_pct(tok[12..tok.len() - 1].trim(), false)?;
        Some(format!("fit-content({inner})"))
    } else {
        None
    }
}

fn canonical_stretch_fn(tok: &str) -> Option<String> {
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("stretch(") && tok.ends_with(')') {
        let inner = canonical_length_or_pct(tok[8..tok.len() - 1].trim(), false)?;
        Some(format!("stretch({inner})"))
    } else {
        None
    }
}

fn is_fit_content_fn(tok: &str) -> bool {
    canonical_fit_content_fn(tok).is_some()
}

pub(crate) fn canonical_size_item(tok: &str, is_max: bool) -> Option<String> {
    let tok = tok.trim();
    let low = tok.to_ascii_lowercase();
    if !is_max && low == "auto" {
        return Some("auto".to_owned());
    }
    if is_max && low == "none" {
        return Some("none".to_owned());
    }
    if matches!(
        low.as_str(),
        "min-content" | "max-content" | "fit-content" | "stretch" | "-webkit-fill-available"
    ) {
        return Some(low);
    }
    if let Some(fc) = canonical_fit_content_fn(tok) {
        return Some(fc);
    }
    if let Some(st) = canonical_stretch_fn(tok) {
        return Some(st);
    }
    canonical_length_or_pct(tok, false)
}

pub(crate) fn canonical_inset_or_margin_item(tok: &str) -> Option<String> {
    let tok = tok.trim();
    if tok.eq_ignore_ascii_case("auto") {
        Some("auto".to_owned())
    } else {
        canonical_length_or_pct(tok, true)
    }
}

pub(crate) fn canonical_gap_item(tok: &str) -> Option<String> {
    let tok = tok.trim();
    if tok.eq_ignore_ascii_case("normal") {
        Some("normal".to_owned())
    } else {
        canonical_length_or_pct(tok, false)
    }
}

pub(crate) fn canonical_scroll_padding_item(tok: &str) -> Option<String> {
    let tok = tok.trim();
    if tok.eq_ignore_ascii_case("auto") {
        return Some("auto".to_owned());
    }
    let canon = canonical_length_or_pct(tok, false)?;
    if is_math_fn(tok)
        && let Some(value) = crate::values::parse_length(&canon, crate::UnitContext::default())
    {
        match value {
            crate::LengthVal::Px(v) if v < 0.0 => return None,
            crate::LengthVal::Percent(v) if v < 0.0 => return None,
            crate::LengthVal::Calc { px, percent } if px < 0.0 || percent < 0.0 => return None,
            _ => {}
        }
    }
    Some(canon)
}

pub(crate) fn canonical_scroll_margin_item(tok: &str) -> Option<String> {
    let tok = tok.trim();
    if tok.is_empty() || tok.contains('%') || tok.eq_ignore_ascii_case("auto") {
        return None;
    }
    canonical_length_or_pct(tok, true)
}

pub(crate) fn canonical_overscroll_behavior_item(tok: &str) -> Option<String> {
    let low = tok.trim().to_ascii_lowercase();
    matches!(low.as_str(), "auto" | "contain" | "none").then_some(low)
}

fn canonical_scroll_snap_type(val: &str) -> Option<String> {
    let parsed = crate::style::ScrollSnapType::parse(val)?;
    Some(parsed.css_text())
}

fn canonical_scroll_snap_align(val: &str) -> Option<String> {
    let toks = split_top_level_spaces(val);
    match toks.as_slice() {
        [only] => crate::style::ScrollSnapAlign::parse(*only).map(|v| v.css().to_owned()),
        [block, inline] => {
            let block = crate::style::ScrollSnapAlign::parse(*block)?;
            let inline = crate::style::ScrollSnapAlign::parse(*inline)?;
            Some(if block == inline {
                block.css().to_owned()
            } else {
                format!("{} {}", block.css(), inline.css())
            })
        }
        _ => None,
    }
}

pub(crate) fn canonical_box_shorthand(
    val: &str,
    max_items: usize,
    item_fn: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let toks = split_top_level_spaces(val);
    if toks.is_empty() || toks.len() > max_items {
        return None;
    }
    let mut items = Vec::with_capacity(toks.len());
    for t in toks {
        items.push(item_fn(t)?);
    }
    match max_items {
        2 => match items.as_slice() {
            [a] => Some(a.clone()),
            [a, b] if a == b => Some(a.clone()),
            [a, b] => Some(format!("{a} {b}")),
            _ => None,
        },
        4 => {
            let (t, r, b, l) = match items.as_slice() {
                [a] => (a.as_str(), a.as_str(), a.as_str(), a.as_str()),
                [a, b] => (a.as_str(), b.as_str(), a.as_str(), b.as_str()),
                [a, b, c] => (a.as_str(), b.as_str(), c.as_str(), b.as_str()),
                [a, b, c, d] => (a.as_str(), b.as_str(), c.as_str(), d.as_str()),
                _ => return None,
            };
            Some(crate::shorthand::serialize_box_4(t, r, b, l))
        }
        _ => None,
    }
}

fn is_nonneg_flex_unit(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower
        .strip_suffix("fr")
        .and_then(is_valid_number)
        .is_some_and(|v| v >= 0.0)
}

fn is_valid_custom_ident(tok: &str) -> bool {
    canonical_custom_ident(tok).is_some()
}

pub(crate) fn canonical_custom_ident(tok: &str) -> Option<String> {
    if tok.is_empty() {
        return None;
    }
    // Raw unescaped token cannot start with an unescaped ASCII digit or `-` followed by an unescaped digit,
    // nor be a lone unescaped `-` (whereas `\31st`, `\31 st`, and `\-` ARE valid CSS `<ident-token>`s!).
    let raw_bytes = tok.as_bytes();
    if raw_bytes[0].is_ascii_digit() {
        return None;
    }
    if raw_bytes[0] == b'-' && (raw_bytes.len() == 1 || raw_bytes[1].is_ascii_digit()) {
        return None;
    }
    // Validate unescaped characters in the raw token: unescaped characters must be ident chars;
    // escapes (`\...`) may produce any code point.
    let mut i = 0usize;
    while i < raw_bytes.len() {
        let b = raw_bytes[i];
        if b == b'\\' {
            if i + 1 >= raw_bytes.len() || matches!(raw_bytes[i + 1], b'\r' | b'\n' | 0x0c) {
                return None;
            }
            i = crate::values::advance_css_escape(tok, i);
            continue;
        }
        let ch = tok[i..].chars().next()?;
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') || !ch.is_ascii()) {
            return None;
        }
        i += ch.len_utf8();
    }
    let unescaped = crate::values::unescape_css_ident(tok);
    if unescaped.is_empty() {
        return None;
    }
    // If unescaped value matches a CSS-wide keyword or `default` WITHOUT having been escaped
    //? Wait: in CSS Values 4 §4.2, `<custom-ident>` compares the *unescaped* identifier value
    // case-insensitively against excluded keywords (`initial`, `inherit`, `unset`, `revert`, `revert-layer`, `default`).
    let lower = unescaped.to_ascii_lowercase();
    if is_css_wide_keyword(&lower) || lower == "default" {
        return None;
    }
    Some(crate::values::serialize_css_ident(&unescaped))
}

fn canonical_grid_math_integer(tok: &str) -> Option<String> {
    if !is_unitless_math_fn(tok) {
        return None;
    }
    let low = tok.trim().to_ascii_lowercase();
    if low.contains("sibling-index()") {
        // Canonicalize simple linear sums with `sibling-index()` per CSS Values 4 §10.1
        // (number term before `sibling-index()`, e.g. `calc(sibling-index() - 2)` -> `calc(-2 + sibling-index())`).
        if let Some(inner) = low.strip_prefix("calc(").and_then(|s| s.strip_suffix(')')) {
            let inner_trim = inner.trim();
            if let Some(rest) = inner_trim.strip_prefix("sibling-index()") {
                let rest = rest.trim();
                if let Some(num_s) = rest.strip_prefix('-') {
                    if let Ok(n) = num_s.trim().parse::<f32>()
                        && n.is_finite()
                    {
                        let neg = -n;
                        return Some(format!("calc({neg} + sibling-index())"));
                    }
                } else if let Some(num_s) = rest.strip_prefix('+') {
                    if let Ok(n) = num_s.trim().parse::<f32>()
                        && n.is_finite()
                    {
                        return Some(format!("calc({n} + sibling-index())"));
                    }
                }
            }
        }
        return Some(tok.trim().to_owned());
    }
    // Check if the expression contains any dimension/unit letters (excluding function names).
    let has_units = {
        let mut s = low.as_str();
        for fn_name in [
            "calc", "min", "max", "clamp", "abs", "sign", "sqrt", "exp", "log", "sin", "cos",
            "tan", "pow", "mod", "rem", "pi",
        ] {
            let pat = format!("{fn_name}(");
            if s.contains(&pat) {
                s = "";
                break;
            }
        }
        let _ = s;
        // Pure-number check: evaluate with two distinct UnitContexts; if equal and no unit suffix appears, fold!
        let mut has_unit_token = false;
        let bytes = low.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            if bytes[idx].is_ascii_digit() {
                while idx < bytes.len()
                    && (bytes[idx].is_ascii_digit() || bytes[idx] == b'.')
                {
                    idx += 1;
                }
                if idx < bytes.len() && bytes[idx] == b'e' {
                    let next = bytes.get(idx + 1).copied();
                    if next.is_some_and(|c| c.is_ascii_digit())
                        || (matches!(next, Some(b'+' | b'-'))
                            && bytes.get(idx + 2).is_some_and(|c| c.is_ascii_digit()))
                    {
                        idx += 2;
                        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                            idx += 1;
                        }
                    }
                }
                if idx < bytes.len() && (bytes[idx].is_ascii_alphabetic() || bytes[idx] == b'%') {
                    has_unit_token = true;
                    break;
                }
            } else {
                idx += 1;
            }
        }
        has_unit_token
    };
    if !has_units {
        if let Some(n) = crate::values::math::number(tok, crate::UnitContext::default()) {
            let rounded = (n as f64 + 0.5).floor();
            if rounded.is_finite() && rounded.abs() <= (i32::MAX as f64) {
                return Some(format!("calc({})", rounded as i32));
            }
        }
    }
    Some(tok.trim().to_owned())
}

pub(crate) fn canonical_grid_line(segment: &str) -> Option<String> {
    let toks = split_top_level_spaces(segment);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    if toks.len() == 1 {
        let t = toks[0];
        if t.eq_ignore_ascii_case("auto") {
            return Some("auto".to_owned());
        }
        if t.eq_ignore_ascii_case("span") {
            return None;
        }
        if let Some(n) = is_valid_integer(t) {
            return (n != 0).then(|| n.to_string());
        }
        if let Some(m) = canonical_grid_math_integer(t) {
            return Some(m);
        }
        return canonical_custom_ident(t);
    }
    let span_count = toks.iter().filter(|t| t.eq_ignore_ascii_case("span")).count();
    if span_count > 1 {
        return None;
    }
    if span_count == 1 {
        // CSS Grid §8.3 grammar: `span && [ <integer [1,∞]> || <custom-ident> ]`
        // Notice `&&` requires `span` either BEFORE or AFTER `[ <integer> || <custom-ident> ]`,
        // NEVER in the middle of 3 tokens (e.g. `first span 1` and `2 span last` are invalid!).
        if toks.len() == 3 && toks[1].eq_ignore_ascii_case("span") {
            return None;
        }
        let mut int_str: Option<(Option<i32>, String)> = None;
        let mut ident_str: Option<String> = None;
        for t in toks {
            if t.eq_ignore_ascii_case("span") {
                continue;
            }
            if let Some(n) = is_valid_integer(t) {
                if n <= 0 || int_str.is_some() {
                    return None;
                }
                int_str = Some((Some(n), n.to_string()));
            } else if let Some(m) = canonical_grid_math_integer(t) {
                if int_str.is_some() {
                    return None;
                }
                int_str = Some((None, m));
            } else if !t.eq_ignore_ascii_case("auto")
                && let Some(id) = canonical_custom_ident(t)
            {
                if ident_str.is_some() {
                    return None;
                }
                ident_str = Some(id);
            } else {
                return None;
            }
        }
        return match (int_str, ident_str) {
            (Some((Some(1), _)), Some(id)) => Some(format!("span {id}")),
            (Some((_, n_s)), Some(id)) => Some(format!("span {n_s} {id}")),
            (Some((_, n_s)), None) => Some(format!("span {n_s}")),
            (None, Some(id)) => Some(format!("span {id}")),
            (None, None) => None,
        };
    }
    // `<integer != 0> && <custom-ident>` (2 tokens)
    if toks.len() != 2 {
        return None;
    }
    let parse_int = |t: &str| -> Option<String> {
        if let Some(n) = is_valid_integer(t) {
            (n != 0).then(|| n.to_string())
        } else {
            canonical_grid_math_integer(t)
        }
    };
    let parse_id = |t: &str| -> Option<String> {
        if t.eq_ignore_ascii_case("auto") || t.eq_ignore_ascii_case("span") {
            None
        } else {
            canonical_custom_ident(t)
        }
    };
    if let (Some(n_s), Some(id)) = (parse_int(toks[0]), parse_id(toks[1])) {
        Some(format!("{n_s} {id}"))
    } else if let (Some(id), Some(n_s)) = (parse_id(toks[0]), parse_int(toks[1])) {
        Some(format!("{n_s} {id}"))
    } else {
        None
    }
}

fn validate_grid_shorthand(val: &str, max_parts: usize) -> Option<String> {
    let parts = crate::values::split_top_level_char(val, b'/');
    if parts.is_empty() || parts.len() > max_parts {
        return None;
    }
    let mut canon = Vec::with_capacity(parts.len());
    for part in &parts {
        canon.push(canonical_grid_line(part)?);
    }
    match max_parts {
        2 => {
            let s = &canon[0];
            let e = if canon.len() == 2 {
                canon[1].clone()
            } else {
                crate::shorthand::grid_line_default_end(s)
            };
            Some(crate::shorthand::serialize_grid_pair(s, &e))
        }
        4 => {
            let rs = &canon[0];
            let cs = if canon.len() >= 2 {
                canon[1].clone()
            } else {
                crate::shorthand::grid_line_default_end(rs)
            };
            let re = if canon.len() >= 3 {
                canon[2].clone()
            } else {
                crate::shorthand::grid_line_default_end(rs)
            };
            let ce = if canon.len() >= 4 {
                canon[3].clone()
            } else {
                crate::shorthand::grid_line_default_end(&cs)
            };
            Some(crate::shorthand::serialize_grid_area(rs, &cs, &re, &ce))
        }
        _ => None,
    }
}

fn is_valid_track_breadth(tok: &str, allow_flex: bool) -> bool {
    let lower = tok.to_ascii_lowercase();
    matches!(lower.as_str(), "auto" | "min-content" | "max-content")
        || is_nonneg_length_or_pct(tok)
        || (allow_flex && is_nonneg_flex_unit(tok))
}

fn is_valid_track_size(tok: &str) -> bool {
    if is_valid_track_breadth(tok, true) {
        return true;
    }
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("minmax(") && tok.ends_with(')') {
        let inner = &tok[7..tok.len() - 1];
        let parts = crate::values::split_top_level_commas(inner);
        return parts.len() == 2
            && is_valid_track_breadth(parts[0].trim(), false)
            && is_valid_track_breadth(parts[1].trim(), true);
    }
    if is_fit_content_fn(tok) {
        return true;
    }
    false
}

fn is_valid_line_names(tok: &str) -> bool {
    let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return false;
    };
    inner.split_ascii_whitespace().all(|id| {
        !id.eq_ignore_ascii_case("span")
            && !id.eq_ignore_ascii_case("auto")
            && is_valid_custom_ident(id)
    })
}

/// Splits a Grid track list or subgrid line-name list into top-level tokens, separating
/// `[line-names]` groups even when written without surrounding whitespace (e.g.
/// `[col-start]1fr[col-end]` or `[a]repeat(2,[b]100px)`).
fn split_track_tokens(val: &str) -> Option<Vec<&str>> {
    let bytes = val.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] == b'[' {
            let mut bracket_depth = 0i32;
            let mut quote: Option<u8> = None;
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
                    b'"' | b'\'' => quote = Some(b),
                    b'[' => bracket_depth += 1,
                    b']' => {
                        bracket_depth -= 1;
                        i += 1;
                        if bracket_depth == 0 {
                            break;
                        }
                        continue;
                    }
                    _ => {}
                }
                i += 1;
            }
            if bracket_depth != 0 || quote.is_some() {
                return None;
            }
            out.push(&val[start..i]);
        } else {
            let mut paren_depth = 0i32;
            let mut quote: Option<u8> = None;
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
                    b'"' | b'\'' => quote = Some(b),
                    b'(' => paren_depth += 1,
                    b')' => {
                        paren_depth -= 1;
                        if paren_depth < 0 {
                            return None;
                        }
                    }
                    b'[' if paren_depth == 0 => break,
                    _ if paren_depth == 0 && b.is_ascii_whitespace() => break,
                    _ => {}
                }
                i += 1;
            }
            if paren_depth != 0 || quote.is_some() {
                return None;
            }
            out.push(&val[start..i]);
        }
    }
    Some(out)
}

fn validate_track_list(val: &str, allow_repeat: bool) -> bool {
    let Some(toks) = split_track_tokens(val) else {
        return false;
    };
    if toks.is_empty() {
        return false;
    }
    let mut prev_was_names = false;
    let mut has_track = false;
    for tok in toks {
        if tok.starts_with('[') {
            if prev_was_names || !is_valid_line_names(tok) {
                return false;
            }
            prev_was_names = true;
            continue;
        }
        prev_was_names = false;
        if allow_repeat {
            let lower = tok.to_ascii_lowercase();
            if lower.starts_with("repeat(") && tok.ends_with(')') {
                let inner = &tok[7..tok.len() - 1];
                let parts = crate::values::split_top_level_commas(inner);
                if parts.len() != 2 {
                    return false;
                }
                let c = parts[0].trim();
                let c_low = c.to_ascii_lowercase();
                let count_ok = matches!(c_low.as_str(), "auto-fill" | "auto-fit")
                    || is_valid_integer(c).is_some_and(|n| n > 0)
                    || is_unitless_math_fn(c);
                if !count_ok || !validate_track_list(parts[1].trim(), false) {
                    return false;
                }
                has_track = true;
                continue;
            }
        }
        if !is_valid_track_size(tok) {
            return false;
        }
        has_track = true;
    }
    has_track
}

/// Parse the same local line list for @supports and track construction.
/// Fixed name repeats are bounded by the grid's track limit and a separate
/// byte budget. Auto-fill needs the resolved parent span and is not exposed.
pub(crate) fn subgrid_line_names(rest: &str) -> Option<Vec<Vec<String>>> {
    let mut names = Vec::new();
    let mut remaining = 64 * 1024usize;
    for tok in split_track_tokens(rest)? {
        let (count, pattern) = if tok.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("repeat(")) {
            let (count, items) = tok[7..].strip_suffix(')')?.split_once(',')?;
            let count = usize::try_from(is_valid_integer(count.trim())?).ok()?;
            (count, split_track_tokens(items)?)
        } else {
            (1, vec![tok])
        };
        if count == 0 || pattern.is_empty() || count > (1025 - names.len()) / pattern.len() {
            return None;
        }
        let mut group = Vec::new();
        for token in pattern {
            if !is_valid_line_names(token) { return None; }
            let mut line = Vec::new();
            for raw in token[1..token.len()-1].split_ascii_whitespace() {
                let id = crate::values::unescape_css_ident(raw);
                if id.len() > 256 || line.len() >= 64 { return None; }
                remaining = remaining.checked_sub(count.checked_mul(id.len() + 24)?)?;
                line.push(id);
            }
            group.push(line);
        }
        for _ in 1..count {
            names.extend_from_slice(&group);
        }
        names.extend(group);
    }
    Some(names)
}

fn validate_grid_template_areas(val: &str) -> bool {
    if val.eq_ignore_ascii_case("none") {
        return true;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let q = bytes[i];
        if q != b'"' && q != b'\'' {
            return false;
        }
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != q {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                i += 1;
            }
        }
        if i >= bytes.len() {
            return false;
        }
        let content = &val[start..i];
        i += 1;
        let mut cells = Vec::new();
        for tok in content.split_ascii_whitespace() {
            if tok.bytes().all(|b| b == b'.') {
                cells.push(".".to_owned());
            } else if tok.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii()) {
                cells.push(tok.to_owned());
            } else {
                return false;
            }
        }
        if cells.is_empty() {
            return false;
        }
        rows.push(cells);
    }
    if rows.is_empty() {
        return false;
    }
    let cols = rows[0].len();
    if rows.iter().any(|r| r.len() != cols) {
        return false;
    }
    // Each named area must form a single axis-aligned rectangle.
    let mut bounds: std::collections::HashMap<&str, (usize, usize, usize, usize, usize)> =
        std::collections::HashMap::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell == "." {
                continue;
            }
            let e = bounds.entry(cell.as_str()).or_insert((r, r, c, c, 0));
            e.0 = e.0.min(r);
            e.1 = e.1.max(r);
            e.2 = e.2.min(c);
            e.3 = e.3.max(c);
            e.4 += 1;
        }
    }
    bounds.values().all(|&(r0, r1, c0, c1, count)| {
        (r1 - r0 + 1) * (c1 - c0 + 1) == count
    })
}

fn validate_align_position(toks: &[&str], allow_left_right: bool, allow_self: bool) -> bool {
    match toks {
        [pos] => {
            let p = pos.to_ascii_lowercase();
            matches!(p.as_str(), "center" | "start" | "end" | "flex-start" | "flex-end")
                || (allow_self && matches!(p.as_str(), "self-start" | "self-end"))
                || (allow_left_right && matches!(p.as_str(), "left" | "right"))
        }
        [ov, pos] => {
            matches!(ov.to_ascii_lowercase().as_str(), "safe" | "unsafe")
                && validate_align_position(&[pos], allow_left_right, allow_self)
        }
        _ => false,
    }
}

fn validate_baseline(toks: &[&str]) -> bool {
    match toks {
        [b] => b.eq_ignore_ascii_case("baseline"),
        [q, b] => {
            matches!(q.to_ascii_lowercase().as_str(), "first" | "last")
                && b.eq_ignore_ascii_case("baseline")
        }
        _ => false,
    }
}

fn validate_content_dist(tok: &str) -> bool {
    matches!(
        tok.to_ascii_lowercase().as_str(),
        "space-between" | "space-around" | "space-evenly" | "stretch"
    )
}

pub(crate) fn canonical_flex_basis(val: &str) -> Option<String> {
    let val = val.trim();
    let low = val.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "auto" | "content" | "min-content" | "max-content" | "fit-content" | "stretch"
    ) {
        Some(low)
    } else if let Some(fc) = canonical_fit_content_fn(val) {
        Some(fc)
    } else if let Some(st) = canonical_stretch_fn(val) {
        Some(st)
    } else {
        canonical_length_or_pct(val, false)
    }
}

pub(crate) fn parse_flex_shorthand_parts(val: &str) -> Option<(String, String, String)> {
    let toks = split_top_level_spaces(val);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    if toks.len() == 1 && toks[0].eq_ignore_ascii_case("none") {
        return Some(("0".to_owned(), "0".to_owned(), "auto".to_owned()));
    }
    let parse_num = |t: &str| -> Option<String> {
        if is_valid_number(t).is_some_and(|v| v >= 0.0) || is_unitless_math_fn(t) {
            Some(t.trim().to_owned())
        } else {
            None
        }
    };
    let parse_non_zero_basis = |t: &str| -> Option<String> {
        if is_unitless_zero(t) {
            return None;
        }
        canonical_flex_basis(t)
    };
    // Grammar: <flex-grow> <flex-shrink>? || <flex-basis>
    // Numbers must be contiguous (`flex: 1 10px 2` is invalid!), and a unitless
    // zero only counts as `<flex-basis>` when preceded by two flex factors.
    let mut i = 0;
    let mut grow: Option<String> = None;
    let mut shrink: Option<String> = None;
    let mut basis: Option<String> = None;
    let mut num_count = 0u8;
    while i < toks.len() {
        let t = toks[i];
        if num_count == 0
            && let Some(g) = parse_num(t)
        {
            grow = Some(g);
            num_count = 1;
            i += 1;
            if i < toks.len()
                && let Some(s) = parse_num(toks[i])
            {
                shrink = Some(s);
                num_count = 2;
                i += 1;
            }
        } else if basis.is_none() {
            if let Some(b) = parse_non_zero_basis(t) {
                basis = Some(b);
                i += 1;
            } else if num_count == 2 && is_unitless_zero(t) {
                basis = Some("0px".to_owned());
                i += 1;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    let g = grow.unwrap_or_else(|| "1".to_owned());
    let s = shrink.unwrap_or_else(|| "1".to_owned());
    let b = basis.unwrap_or_else(|| "0%".to_owned());
    Some((g, s, b))
}

fn validate_flex_shorthand(val: &str) -> Option<String> {
    let (g, s, b) = parse_flex_shorthand_parts(val)?;
    Some(format!("{g} {s} {b}"))
}

/// The shorthand resets both longhands, unlike white-space which changes
/// only the mode. Defer variable substitution to the cascade as usual.
pub(crate) fn text_wrap(prop: &str, val: &str) -> Option<(bool, bool)> {
    let mut mode = None;
    let mut style = None;
    for word in val.split_ascii_whitespace() {
        match word.to_ascii_lowercase().as_str() {
            s @ ("nowrap" | "wrap") if mode.is_none() && prop != "text-wrap-style" => {
                mode = Some(s == "wrap");
            }
            s @ ("auto" | "balance") if style.is_none() && prop != "text-wrap-mode" => {
                style = Some(s == "balance");
            }
            _ => return None,
        }
    }
    (mode.is_some() || style.is_some()).then_some((mode.unwrap_or(true), style.unwrap_or(false)))
}

/// Validates and canonicalizes a single CSS declaration value.
/// Returns `Some(canonical)` if valid, `None` if syntactically invalid for `property`.
pub fn validate_property_value(property: &str, raw_value: &str) -> Option<String> {
    let val = raw_value.trim();
    if val.is_empty() {
        return None;
    }
    if property.starts_with("--") {
        return has_balanced_delimiters(val).then(|| val.to_owned());
    }
    if !has_balanced_delimiters(val) {
        return None;
    }
    // CSS-wide keywords are valid on every standard property.
    if is_css_wide_keyword(val) {
        return Some(val.to_ascii_lowercase());
    }
    // Declarations containing `var(--...)` or `env(...)` are valid at parse time.
    if contains_var_or_env(val) {
        return Some(val.to_owned());
    }

    match property {
        "font-variation-settings" => crate::FontVariations::parse(val).map(|_| val.to_owned()),
        "font-stretch" | "font-width" => crate::FontFeatures::parse_width(val).map(|_| val.to_ascii_lowercase()),
        // `all` ONLY accepts CSS-wide keywords (`initial`, `inherit`, `unset`, `revert`, `revert-layer`)
        // or `var(--...)`/`env(...)`, both handled above. Any other value is invalid!
        "all" => None,
        "text-wrap" | "text-wrap-mode" | "text-wrap-style" => {
            text_wrap(property, val).map(|_| val.to_ascii_lowercase())
        }
        "word-break" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "normal" | "break-all" | "keep-all" | "break-word")
                .then_some(low)
        }
        "overflow-wrap" | "word-wrap" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "normal" | "anywhere" | "break-word").then_some(low)
        }
        "hyphens" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "none" | "manual" | "auto").then_some(low)
        }
        "line-break" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "auto" | "loose" | "normal" | "strict" | "anywhere")
                .then_some(low)
        }
        "writing-mode" => {
            let low = val.to_ascii_lowercase();
            crate::style::WritingMode::parse(&low).map(|_| low)
        }
        "text-orientation" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "mixed" | "upright" | "sideways").then_some(low)
        }
        "scroll-snap-type" => canonical_scroll_snap_type(val),
        "scroll-snap-align" => canonical_scroll_snap_align(val),
        "scroll-snap-stop" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "normal" | "always").then_some(low)
        }
        "scroll-padding" => {
            canonical_box_shorthand(val, 4, canonical_scroll_padding_item)
        }
        "scroll-padding-top"
        | "scroll-padding-right"
        | "scroll-padding-bottom"
        | "scroll-padding-left"
        | "scroll-padding-block-start"
        | "scroll-padding-block-end"
        | "scroll-padding-inline-start"
        | "scroll-padding-inline-end" => canonical_scroll_padding_item(val),
        "scroll-padding-block" | "scroll-padding-inline" => {
            canonical_box_shorthand(val, 2, canonical_scroll_padding_item)
        }
        "scroll-margin" => canonical_box_shorthand(val, 4, canonical_scroll_margin_item),
        "scroll-margin-top"
        | "scroll-margin-right"
        | "scroll-margin-bottom"
        | "scroll-margin-left"
        | "scroll-margin-block-start"
        | "scroll-margin-block-end"
        | "scroll-margin-inline-start"
        | "scroll-margin-inline-end" => canonical_scroll_margin_item(val),
        "scroll-margin-block" | "scroll-margin-inline" => {
            canonical_box_shorthand(val, 2, canonical_scroll_margin_item)
        }
        "overscroll-behavior" => {
            canonical_box_shorthand(val, 2, canonical_overscroll_behavior_item)
        }
        "overscroll-behavior-x"
        | "overscroll-behavior-y"
        | "overscroll-behavior-block"
        | "overscroll-behavior-inline" => canonical_overscroll_behavior_item(val),
        "accent-color" if val.eq_ignore_ascii_case("auto") => Some("auto".to_owned()),
        "color" | "background-color" | "accent-color" | "outline-color"
        | "border-top-color" | "border-right-color" | "border-bottom-color"
        | "border-left-color" | "border-inline-start-color" | "border-inline-end-color" => {
            crate::values::parse_color(val, crate::CssColor::BLACK).map(|_| val.to_owned())
        }
        "border-color" => {
            let tokens = crate::values::split_top_level_spaces(val);
            ((1..=4).contains(&tokens.len()) && tokens.iter().all(|c| {
                crate::values::parse_color(c, crate::CssColor::BLACK).is_some()
            })).then(|| val.to_owned())
        }
        "direction" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "ltr" | "rtl").then_some(low)
        }
        "unicode-bidi" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "normal"
                    | "embed"
                    | "isolate"
                    | "bidi-override"
                    | "isolate-override"
                    | "plaintext"
            )
            .then_some(low)
        }
        "top"
        | "right"
        | "bottom"
        | "left"
        | "inset-block-start"
        | "inset-block-end"
        | "inset-inline-start"
        | "inset-inline-end"
        | "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "margin-block-start"
        | "margin-block-end"
        | "margin-inline-start"
        | "margin-inline-end" => canonical_inset_or_margin_item(val),
        "inset" | "margin" => canonical_box_shorthand(val, 4, canonical_inset_or_margin_item),
        "inset-block" | "inset-inline" | "margin-block" | "margin-inline" => {
            canonical_box_shorthand(val, 2, canonical_inset_or_margin_item)
        }
        "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "padding-block-start"
        | "padding-block-end"
        | "padding-inline-start"
        | "padding-inline-end" => canonical_length_or_pct(val, false),
        "padding" => canonical_box_shorthand(val, 4, |t| canonical_length_or_pct(t, false)),
        "padding-block" | "padding-inline" => {
            canonical_box_shorthand(val, 2, |t| canonical_length_or_pct(t, false))
        }
        "width"
        | "height"
        | "min-width"
        | "min-height"
        | "inline-size"
        | "block-size"
        | "min-inline-size"
        | "min-block-size" => canonical_size_item(val, false),
        "max-width" | "max-height" | "max-inline-size" | "max-block-size" => {
            canonical_size_item(val, true)
        }
        "max-size" => canonical_box_shorthand(val, 2, |t| canonical_size_item(t, true)),
        "row-gap" | "grid-row-gap" | "column-gap" | "grid-column-gap" => canonical_gap_item(val),
        "gap" | "grid-gap" => canonical_box_shorthand(val, 2, canonical_gap_item),
        "place-items" => {
            let (a, j) = crate::shorthand::parse_place_shorthand(val, "align-items", "justify-items", false)?;
            Some(if a == j { a } else { format!("{a} {j}") })
        }
        "place-self" => {
            let (a, j) = crate::shorthand::parse_place_shorthand(val, "align-self", "justify-self", false)?;
            Some(if a == j { a } else { format!("{a} {j}") })
        }
        "place-content" => {
            let (a, j) = crate::shorthand::parse_place_shorthand(val, "align-content", "justify-content", true)?;
            Some(crate::shorthand::serialize_place_content(&a, &j))
        }
        "display" => {
            let low = val.to_ascii_lowercase();
            // Preserve legacy `-webkit-box` / `-webkit-inline-box` verbatim so `-webkit-line-clamp`
            // keeps recognizing the legacy box model in `style.rs`.
            if matches!(
                low.as_str(),
                "-webkit-box" | "-webkit-inline-box" | "-webkit-flex" | "-webkit-inline-flex"
            ) {
                return Some(low);
            }
            Display::parse(val).map(|d| d.css_text().to_owned())
        }
        "reading-flow" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "normal"
                    | "flex-visual"
                    | "flex-flow"
                    | "grid-rows"
                    | "grid-columns"
                    | "grid-order"
                    | "source-order"
            )
            .then_some(low)
        }
        "reading-order" => {
            if is_valid_integer(val).is_some() || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "position" => {
            let low = val.to_ascii_lowercase();
            match low.as_str() {
                "static" | "relative" | "absolute" | "fixed" | "sticky" => Some(low),
                "-webkit-sticky" => Some("sticky".to_owned()),
                _ => None,
            }
        }
        "float" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "none" | "left" | "right" | "inline-start" | "inline-end"
            )
            .then_some(low)
        }
        "clear" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "none" | "left" | "right" | "both" | "inline-start" | "inline-end"
            )
            .then_some(low)
        }
        "box-sizing" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "content-box" | "border-box").then_some(low)
        }
        "visibility" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "visible" | "hidden" | "collapse").then_some(low)
        }
        "scrollbar-width" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "auto" | "thin" | "none").then_some(low)
        }
        "scrollbar-color" => {
            if val.eq_ignore_ascii_case("auto") {
                Some("auto".to_owned())
            } else {
                let parts = split_top_level_spaces(val);
                (parts.len() == 2
                    && parts
                        .iter()
                        .all(|c| crate::values::parse_color(c, crate::CssColor::BLACK).is_some()))
                .then(|| val.to_owned())
            }
        }
        "scrollbar-gutter" => {
            let low = val.to_ascii_lowercase();
            match low.as_str() {
                "auto" => Some("auto".to_owned()),
                "stable" => Some("stable".to_owned()),
                "stable both-edges" | "both-edges stable" => Some("stable both-edges".to_owned()),
                _ => None,
            }
        }
        "color-scheme" => crate::style::ColorScheme::parse(val)
            .map(|scheme| scheme.css_text().to_owned()),
        "overflow-x" | "overflow-y" | "overflow-inline" | "overflow-block" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
            )
            .then_some(low)
        }
        "overflow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let valid = |t: &str| {
                matches!(
                    t.to_ascii_lowercase().as_str(),
                    "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
                )
            };
            match toks.as_slice() {
                [a] if valid(a) => Some(a.to_ascii_lowercase()),
                [a, b] if valid(a) && valid(b) => {
                    let al = a.to_ascii_lowercase();
                    let bl = b.to_ascii_lowercase();
                    if al == bl {
                        Some(al)
                    } else {
                        Some(format!("{al} {bl}"))
                    }
                }
                _ => None,
            }
        }
        "text-align" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "start"
                    | "end"
                    | "left"
                    | "right"
                    | "center"
                    | "justify"
                    | "match-parent"
                    | "-webkit-center"
                    | "-webkit-left"
                    | "-webkit-right"
                    | "-webkit-match-parent"
                    | "-moz-center"
                    | "-moz-left"
                    | "-moz-right"
            )
            .then_some(low)
        }
        "flex-direction" | "-webkit-flex-direction" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "row" | "row-reverse" | "column" | "column-reverse"
            )
            .then_some(low)
        }
        "flex-wrap" | "-webkit-flex-wrap" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse").then_some(low)
        }
        "flex-flow" | "-webkit-flex-flow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            if toks.is_empty() || toks.len() > 2 {
                return None;
            }
            let mut dir: Option<String> = None;
            let mut wrap: Option<String> = None;
            for t in toks {
                let low = t.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "row" | "row-reverse" | "column" | "column-reverse"
                ) {
                    if dir.replace(low).is_some() {
                        return None;
                    }
                } else if matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse") {
                    if wrap.replace(low).is_some() {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            match (dir, wrap) {
                (Some(d), Some(w)) => Some(format!("{d} {w}")),
                (Some(d), None) => Some(d),
                (None, Some(w)) => Some(w),
                (None, None) => None,
            }
        }
        "flex-grow" | "-webkit-flex-grow" | "flex-shrink" | "-webkit-flex-shrink" => {
            if is_valid_number(val).is_some_and(|v| v >= 0.0) || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "flex-basis" | "-webkit-flex-basis" => canonical_flex_basis(val),
        "flex" | "-webkit-flex" => validate_flex_shorthand(val),
        "order" | "-webkit-order" => {
            if is_valid_integer(val).is_some() || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "align-items" | "-webkit-align-items" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "align-self" | "-webkit-align-self" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "auto" | "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-items" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "normal" | "stretch" | "legacy" | "anchor-center"
                ) =>
                {
                    true
                }
                [a, b]
                    if a.eq_ignore_ascii_case("legacy")
                        && matches!(b.to_ascii_lowercase().as_str(), "left" | "right" | "center") =>
                {
                    true
                }
                [a, b]
                    if b.eq_ignore_ascii_case("legacy")
                        && matches!(a.to_ascii_lowercase().as_str(), "left" | "right" | "center") =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, true, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-self" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "auto" | "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, true, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-content" | "-webkit-justify-content" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if k.eq_ignore_ascii_case("normal") || validate_content_dist(k) => true,
                _ => validate_align_position(&toks, true, false),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "align-content" | "-webkit-align-content" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if k.eq_ignore_ascii_case("normal") || validate_content_dist(k) => true,
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, false),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "grid-auto-flow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let mut axis: Option<&str> = None;
            let mut dense = false;
            if toks.is_empty() || toks.len() > 2 {
                return None;
            }
            for t in toks {
                match t.to_ascii_lowercase().as_str() {
                    "row" => {
                        if axis.replace("row").is_some() {
                            return None;
                        }
                    }
                    "column" => {
                        if axis.replace("column").is_some() {
                            return None;
                        }
                    }
                    "dense" => {
                        if dense {
                            return None;
                        }
                        dense = true;
                    }
                    _ => return None,
                }
            }
            match (axis, dense) {
                (Some("column"), true) => Some("column dense".to_owned()),
                (Some("column"), false) => Some("column".to_owned()),
                (Some("row") | None, true) => Some("dense".to_owned()),
                (Some("row"), false) => Some("row".to_owned()),
                _ => None,
            }
        }
        "grid-row-start" | "grid-row-end" | "grid-column-start" | "grid-column-end" => {
            canonical_grid_line(val)
        }
        "grid-row" | "grid-column" => validate_grid_shorthand(val, 2),
        "grid-area" => validate_grid_shorthand(val, 4),
        "grid-auto-columns" | "grid-auto-rows" => {
            let toks = split_top_level_spaces(val);
            (!toks.is_empty() && toks.iter().all(|t| is_valid_track_size(t)))
                .then(|| toks.join(" "))
        }
        "grid-template-columns" | "grid-template-rows" => {
            let low = val.to_ascii_lowercase();
            if low == "none" {
                Some("none".to_owned())
            } else if low == "subgrid"
                || low
                    .strip_prefix("subgrid")
                    .is_some_and(|r| r.starts_with('[') || r.starts_with(|c: char| c.is_ascii_whitespace()))
            {
                let rest = &val["subgrid".len()..];
                subgrid_line_names(rest).map(|_| val.to_owned())
            } else if validate_track_list(val, true) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "grid-template-areas" => {
            validate_grid_template_areas(val).then(|| val.to_owned())
        }
        "transition-behavior" => {
            let parts = crate::values::split_top_level_commas(val);
            if parts.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(parts.len());
            for part in parts {
                let low = part.trim().to_ascii_lowercase();
                if matches!(low.as_str(), "normal" | "allow-discrete") {
                    out.push(low);
                } else {
                    return None;
                }
            }
            Some(out.join(", "))
        }
        "animation-timeline" => {
            let items = crate::timeline::parse_timeline_list(val, crate::UnitContext::default())?;
            Some(
                items
                    .iter()
                    .map(|item| item.css_text())
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "animation-range-start" | "animation-range-end" => {
            let is_start = property == "animation-range-start";
            let boundary = crate::timeline::parse_range_boundary_value(
                val,
                is_start,
                crate::UnitContext::default(),
            )?;
            Some(boundary.css_text(is_start))
        }
        "animation-range" => {
            let (start, end) =
                crate::timeline::parse_range_pair(val, crate::UnitContext::default())?;
            let mut out = start.css_text(true);
            if let Some(end) = end {
                out.push(' ');
                out.push_str(&end.css_text(false));
            }
            Some(out)
        }
        "view-transition-name" => {
            let s = val.trim();
            if s.eq_ignore_ascii_case("none") {
                Some("none".into())
            } else if s.eq_ignore_ascii_case("auto") {
                Some("auto".into())
            } else if crate::timeline::is_css_ident(s) {
                Some(s.to_owned())
            } else {
                None
            }
        }
        "view-transition-class" => {
            let tokens = split_top_level_spaces(val);
            if tokens.is_empty() {
                return None;
            }
            if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
                return Some("none".into());
            }
            if tokens
                .iter()
                .all(|token| crate::timeline::is_css_ident(*token))
            {
                Some(tokens.join(" "))
            } else {
                None
            }
        }
        "scroll-timeline-name" | "view-timeline-name" => {
            crate::timeline::validate_timeline_names(val)
        }
        "scroll-timeline-axis" | "view-timeline-axis" => {
            crate::timeline::validate_axis_list(val)
        }
        "view-timeline-inset" => {
            let insets = crate::timeline::parse_inset_list(val, crate::UnitContext::default())?;
            Some(
                insets
                    .into_iter()
                    .map(|inset| inset.css_text())
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "scroll-timeline" => {
            let (names, axes) = crate::timeline::parse_scroll_timeline_shorthand_list(val)?;
            Some(
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| match name {
                        Some(name) => format!("{name} {}", axes[i % axes.len()].css_text()),
                        None => "none".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "view-timeline" => {
            let (names, axes, insets) =
                crate::timeline::parse_view_timeline_shorthand_list(
                    val,
                    crate::UnitContext::default(),
                )?;
            Some(
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| match name {
                        Some(name) => {
                            let mut out = format!("{name} {}", axes[i % axes.len()].css_text());
                            let inset = &insets[i % insets.len()];
                            if !inset.is_auto() {
                                out.push(' ');
                                out.push_str(&inset.css_text());
                            }
                            out
                        }
                        None => "none".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        // Properties whose full grammar isn't yet restricted here pass through unchanged.
        _ => Some(val.to_owned()),
    }
}

/// Honest check of whether Ferrum's CSS engine supports `prop` (kebab-case CSS property name
/// or custom property `--*`). Shared by `@supports` and `CSS.supports()`.
pub fn is_supported_css_property(prop: &str) -> bool {
    let raw = prop.trim();
    if raw.is_empty() {
        return false;
    }
    if raw.starts_with("--") {
        return !raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b':' | b';' | b'{' | b'}' | b'(' | b')'));
    }
    let p = raw.to_ascii_lowercase();
    matches!(
        p.as_str(),
        "all"
            | "direction"
            | "unicode-bidi"
            | "display"
            | "reading-flow"
            | "reading-order"
            | "position"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
            | "inset-inline"
            | "inset-block"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inset-block-start"
            | "inset-block-end"
            | "z-index"
            | "float"
            | "clear"
            | "width"
            | "min-width"
            | "max-width"
            | "height"
            | "min-height"
            | "max-height"
            | "inline-size"
            | "min-inline-size"
            | "max-inline-size"
            | "block-size"
            | "min-block-size"
            | "max-block-size"
            | "max-size"
            | "aspect-ratio"
            | "box-sizing"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline"
            | "margin-block"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block-start"
            | "margin-block-end"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline"
            | "padding-block"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block-start"
            | "padding-block-end"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-inline-start"
            | "border-inline-end"
            | "border-block-start"
            | "border-block-end"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-inline-start-width"
            | "border-inline-end-width"
            | "border-style"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-inline-start-color"
            | "border-inline-end-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "border-collapse"
            | "border-spacing"
            | "table-layout"
            | "caption-side"
            | "color"
            | "color-scheme"
            | "accent-color"
            | "background"
            | "background-color"
            | "background-image"
            | "background-repeat"
            | "background-position"
            | "background-position-x"
            | "background-position-y"
            | "background-size"
            | "background-attachment"
            | "background-origin"
            | "background-clip"
            | "-webkit-background-clip"
            | "mask"
            | "mask-image"
            | "-webkit-mask"
            | "-webkit-mask-image"
            | "clip"
            | "clip-path"
            | "-webkit-clip-path"
            | "filter"
            | "-webkit-filter"
            | "backdrop-filter"
            | "-webkit-backdrop-filter"
            | "mix-blend-mode"
            | "appearance"
            | "-webkit-appearance"
            | "-moz-appearance"
            | "pointer-events"
            | "outline"
            | "outline-width"
            | "outline-style"
            | "outline-color"
            | "outline-offset"
            | "object-fit"
            | "-o-object-fit"
            | "object-position"
            | "-o-object-position"
            | "isolation"
            | "contain"
            | "will-change"
            | "text-overflow"
            | "line-clamp"
            | "-webkit-line-clamp"
            | "-webkit-box-orient"
            | "box-orient"
            | "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-dashoffset"
            | "stroke-dasharray"
            | "text-anchor"
            | "dominant-baseline"
            | "transform"
            | "-webkit-transform"
            | "transform-origin"
            | "-webkit-transform-origin"
            | "transform-style"
            | "-webkit-transform-style"
            | "perspective"
            | "-webkit-perspective"
            | "translate"
            | "rotate"
            | "scale"
            | "animation"
            | "animation-name"
            | "animation-duration"
            | "animation-timing-function"
            | "animation-delay"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "animation-timeline"
            | "animation-range"
            | "animation-range-start"
            | "animation-range-end"
            | "scroll-timeline"
            | "scroll-timeline-name"
            | "scroll-timeline-axis"
            | "view-timeline"
            | "view-timeline-name"
            | "view-timeline-axis"
            | "view-timeline-inset"
            | "view-transition-name"
            | "view-transition-class"
            | "transition"
            | "transition-property"
            | "transition-duration"
            | "transition-timing-function"
            | "transition-delay"
            | "transition-behavior"
            | "box-shadow"
            | "text-shadow"
            | "opacity"
            | "visibility"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "overflow-inline"
            | "overflow-block"
            | "scrollbar-width"
            | "scrollbar-color"
            | "scrollbar-gutter"
            | "font"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-kerning"
            | "font-variant-ligatures"
            | "font-feature-settings"
            | "font-variation-settings"
            | "font-stretch" | "font-width"
            | "line-height"
            | "letter-spacing"
            | "text-align"
            | "text-decoration"
            | "text-decoration-line"
            | "text-transform"
            | "text-wrap"
            | "text-wrap-mode"
            | "text-wrap-style"
            | "word-break"
            | "overflow-wrap"
            | "word-wrap"
            | "hyphens"
            | "line-break"
            | "writing-mode"
            | "text-orientation"
            | "white-space"
            | "scroll-snap-type"
            | "scroll-snap-align"
            | "scroll-snap-stop"
            | "scroll-padding"
            | "scroll-padding-top"
            | "scroll-padding-right"
            | "scroll-padding-bottom"
            | "scroll-padding-left"
            | "scroll-padding-block"
            | "scroll-padding-block-start"
            | "scroll-padding-block-end"
            | "scroll-padding-inline"
            | "scroll-padding-inline-start"
            | "scroll-padding-inline-end"
            | "scroll-margin"
            | "scroll-margin-top"
            | "scroll-margin-right"
            | "scroll-margin-bottom"
            | "scroll-margin-left"
            | "scroll-margin-block"
            | "scroll-margin-block-start"
            | "scroll-margin-block-end"
            | "scroll-margin-inline"
            | "scroll-margin-inline-start"
            | "scroll-margin-inline-end"
            | "overscroll-behavior"
            | "overscroll-behavior-x"
            | "overscroll-behavior-y"
            | "overscroll-behavior-block"
            | "overscroll-behavior-inline"
            | "vertical-align"
            | "list-style"
            | "list-style-type"
            | "columns"
            | "column-count"
            | "column-width"
            | "column-fill"
            | "cursor"
            | "content"
            | "container"
            | "container-name"
            | "container-type"
            | "flex"
            | "-webkit-flex"
            | "flex-direction"
            | "-webkit-flex-direction"
            | "flex-wrap"
            | "-webkit-flex-wrap"
            | "flex-flow"
            | "-webkit-flex-flow"
            | "flex-grow"
            | "-webkit-flex-grow"
            | "flex-shrink"
            | "-webkit-flex-shrink"
            | "flex-basis"
            | "-webkit-flex-basis"
            | "order"
            | "-webkit-order"
            | "justify-content"
            | "-webkit-justify-content"
            | "align-content"
            | "-webkit-align-content"
            | "place-content"
            | "place-items"
            | "place-self"
            | "justify-items"
            | "justify-self"
            | "align-items"
            | "-webkit-align-items"
            | "align-self"
            | "-webkit-align-self"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid"
            | "grid-template"
            | "grid-template-columns"
            | "grid-template-rows"
            | "grid-template-areas"
            | "grid-auto-flow"
            | "grid-auto-rows"
            | "grid-auto-columns"
            | "grid-area"
            | "grid-column"
            | "grid-column-start"
            | "grid-column-end"
            | "grid-row"
            | "grid-row-start"
            | "grid-row-end"
            | "grid-gap"
            | "grid-row-gap"
            | "grid-column-gap"
    )
}

/// Replaces CSS `/* ... */` comments outside quoted strings with a single ASCII space so
/// adjacent tokens stay separated.
fn strip_css_comments(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch_start = i;
                i += 1;
                let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
                out.push_str(&s[ch_start..i]);
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&s[i..i + ch_len]);
            i += ch_len;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            out.push(' ');
            continue;
        }
        let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&s[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn is_valid_property_ident(prop: &str) -> bool {
    if prop.is_empty() {
        return false;
    }
    if prop.starts_with("--") {
        return !prop
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b':' | b';' | b'{' | b'}' | b'(' | b')'));
    }
    let bytes = prop.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'-' || bytes[0] == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Evaluates a single `property: value [!important]` declaration for `@supports` and `CSS.supports`.
/// Returns `None` if not syntactically a valid single declaration, or `Some(supported)`.
fn eval_supports_decl_parts(prop: &str, raw_val: &str) -> Option<bool> {
    let p_raw = prop.trim();
    if !is_valid_property_ident(p_raw) {
        return None;
    }
    let v_raw = raw_val.trim();
    if v_raw.is_empty() || !has_balanced_delimiters(v_raw) {
        return None;
    }
    // Reject top-level `;` (multiple declarations) and locate top-level `!` (`!important`).
    let bytes = v_raw.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    let mut bang_idx: Option<usize> = None;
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
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b';' if depth == 0 => return None,
            b'!' if depth == 0 => {
                if bang_idx.is_some() {
                    return Some(false);
                }
                bang_idx = Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    let val = if let Some(idx) = bang_idx {
        let priority = v_raw[idx + 1..].trim();
        if !priority.eq_ignore_ascii_case("important") {
            return Some(false);
        }
        v_raw[..idx].trim()
    } else {
        v_raw
    };
    if val.is_empty() {
        return Some(false);
    }
    if !is_supported_css_property(p_raw) {
        return Some(false);
    }
    let prop_key = if p_raw.starts_with("--") {
        p_raw.to_owned()
    } else {
        p_raw.to_ascii_lowercase()
    };
    Some(validate_property_value(&prop_key, val).is_some())
}

/// Evaluates `CSS.supports(property, value)` per CSS Conditional Rules 3 §7.1.
pub fn eval_supports_declaration(prop: &str, val: &str) -> bool {
    let clean_val = strip_css_comments(val);
    eval_supports_decl_parts(prop, &clean_val) == Some(true)
}

/// Evaluates `CSS.supports(conditionText)` (1-argument form) per CSS Conditional Rules 3 §7.1:
/// accepts either a `<supports-condition>` or a single unparenthesized `<declaration>`.
pub fn eval_supports_single_arg(cond: &str) -> bool {
    let clean = strip_css_comments(cond);
    let trimmed = clean.trim();
    if let Some(res) = eval_supports_expr(trimmed) {
        return res;
    }
    if let Some((prop, val)) = trimmed.split_once(':') {
        return eval_supports_decl_parts(prop, val) == Some(true);
    }
    false
}

/// Evaluates an `@import ... supports(<import-supports-arg>)` condition per CSS Cascade 4/5:
/// accepts either a `<supports-condition>` or a bare `<declaration>`.
/// Returns `None` if syntactically invalid (e.g. `supports()`), or `Some(supported)`.
pub fn eval_import_supports_arg(arg: &str) -> Option<bool> {
    let clean = strip_css_comments(arg);
    let s = clean.trim();
    if s.is_empty() || !has_balanced_delimiters(s) {
        return None;
    }
    if let Some(res) = eval_supports_expr(s) {
        return Some(res);
    }
    if let Some((prop, val)) = s.split_once(':') {
        return eval_supports_decl_parts(prop, val);
    }
    None
}

/// Evaluates an `@supports` condition string per CSS Conditional Rules 3 §6
/// (strictly requires parenthesized declarations, supports `not`, `and`, `or`, `selector(...)`,
/// comments, and `!important`, and rejects unknown properties and mixed top-level `and`/`or`).
pub fn eval_supports_condition(cond: &str) -> bool {
    let clean = strip_css_comments(cond);
    eval_supports_expr(clean.trim()) == Some(true)
}

fn eval_supports_expr(s: &str) -> Option<bool> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let or_parts = split_top_level_combinator(s, "or");
    let and_parts = split_top_level_combinator(s, "and");
    if or_parts.is_some() && and_parts.is_some() {
        return None;
    }
    if let Some(parts) = or_parts {
        let mut any_true = false;
        for part in parts {
            if eval_supports_in_parens(part)? {
                any_true = true;
            }
        }
        return Some(any_true);
    }
    if let Some(parts) = and_parts {
        let mut all_true = true;
        for part in parts {
            if !eval_supports_in_parens(part)? {
                all_true = false;
            }
        }
        return Some(all_true);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("not")
        && rest.starts_with(|c: char| c.is_ascii_whitespace())
    {
        return Some(!eval_supports_in_parens(&s[3..])?);
    }
    eval_supports_in_parens(s)
}

fn is_css_ident_token(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if first.is_ascii_digit() {
        return false;
    }
    if first == b'-' && (bytes.len() == 1 || bytes[1].is_ascii_digit()) {
        return false;
    }
    tok.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\\') || !c.is_ascii())
}

fn eval_supports_in_parens(s: &str) -> Option<bool> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // CSS Conditional Rules 3/4 `<supports-feature>` / `<general-enclosed>` function form:
    // `<function-token> <any-value>? )` — `selector(...)` checks selector support, while
    // any other syntactically valid function (e.g. `font-tech(...)`, `font-format(...)`)
    // evaluates to `false` rather than invalidating the whole `@supports` condition.
    if let Some(paren_idx) = s.find('(')
        && paren_idx > 0
        && is_css_ident_token(&s[..paren_idx])
    {
        let raw_inner = strip_one_wrapping_parens(&s[paren_idx..])?;
        if !has_balanced_delimiters(raw_inner) {
            return None;
        }
        if s[..paren_idx].eq_ignore_ascii_case("selector") {
            return Some(crate::selector::is_supported_selector(raw_inner));
        }
        return Some(false);
    }
    let inner = strip_one_wrapping_parens(s)?.trim();
    if !has_balanced_delimiters(inner) {
        return None;
    }
    if inner.is_empty() {
        return Some(false);
    }
    if let Some(res) = eval_supports_expr(inner) {
        return Some(res);
    }
    if let Some((prop, val)) = inner.split_once(':')
        && let Some(res) = eval_supports_decl_parts(prop, val)
    {
        return Some(res);
    }
    // Syntactically valid parenthesized `<general-enclosed>` evaluates to `false`.
    Some(false)
}

fn strip_one_wrapping_parens(s: &str) -> Option<&str> {
    let s = s.trim();
    if !(s.starts_with('(') && s.ends_with(')')) {
        return None;
    }
    let bytes = s.as_bytes();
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
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 && i + 1 < bytes.len() {
                    return None;
                }
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if quote.is_none() && depth == 0 {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn split_top_level_combinator<'a>(s: &'a str, kw: &str) -> Option<Vec<&'a str>> {
    let bytes = s.as_bytes();
    let kw_len = kw.len();
    let mut parts = Vec::new();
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
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            _ if depth == 0 && i + kw_len <= bytes.len() => {
                if bytes[i..i + kw_len].eq_ignore_ascii_case(kw.as_bytes()) {
                    let before_ok = i > 0
                        && (bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')');
                    let after_ok = i + kw_len < bytes.len()
                        && bytes[i + kw_len].is_ascii_whitespace();
                    if before_ok && after_ok {
                        parts.push(s[start..i].trim());
                        start = i + kw_len;
                        i += kw_len;
                        continue;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    if parts.is_empty() {
        None
    } else {
        parts.push(s[start..].trim());
        Some(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_display_3_parse_and_canonical_serialization() {
        let cases = [
            ("block flow", Display::Block, "block"),
            ("flow block", Display::Block, "block"),
            ("inline flow", Display::Inline, "inline"),
            ("flow", Display::Block, "block"),
            ("flow-root", Display::FlowRoot, "flow-root"),
            ("block flow-root", Display::FlowRoot, "flow-root"),
            ("inline flow-root", Display::InlineBlock, "inline-block"),
            ("flow-root inline", Display::InlineBlock, "inline-block"),
            ("block flex", Display::Flex, "flex"),
            ("inline flex", Display::InlineFlex, "inline-flex"),
            ("block grid", Display::Grid, "grid"),
            ("inline grid", Display::InlineGrid, "inline-grid"),
            ("block table", Display::Table, "table"),
            ("inline table", Display::InlineTable, "inline-table"),
            ("inline list-item", Display::InlineListItem, "inline list-item"),
            ("flow-root list-item", Display::FlowRootListItem, "flow-root list-item"),
            (
                "inline flow-root list-item",
                Display::InlineFlowRootListItem,
                "inline flow-root list-item",
            ),
            ("block flow list-item", Display::ListItem, "list-item"),
            ("math", Display::Math, "math"),
            ("inline math", Display::Math, "math"),
            ("block math", Display::BlockMath, "block math"),
            ("ruby", Display::Ruby, "ruby"),
            ("block ruby", Display::BlockRuby, "block ruby"),
            ("table-header-group", Display::TableHeaderGroup, "table-header-group"),
            ("table-footer-group", Display::TableFooterGroup, "table-footer-group"),
            ("contents", Display::Contents, "contents"),
            ("none", Display::None, "none"),
        ];
        for (raw, expected, canonical) in cases {
            assert_eq!(Display::parse(raw), Some(expected), "parse({raw:?})");
            assert_eq!(expected.css_text(), canonical, "css_text({raw:?})");
            assert_eq!(
                validate_property_value("display", raw).as_deref(),
                Some(canonical),
                "validate(display: {raw:?})"
            );
        }

        // Invalid multi-keyword combinations must be rejected cleanly.
        for bad in [
            "auto",
            "block block",
            "inline block",
            "flex grid",
            "table-row block",
            "contents block",
            "none flex",
            "flex list-item",
            "grid list-item",
            "table list-item",
            "math list-item",
            "block flow-root flex",
            "10px",
        ] {
            assert_eq!(Display::parse(bad), None, "expected None for {bad:?}");
            assert_eq!(
                validate_property_value("display", bad),
                None,
                "expected invalid for {bad:?}"
            );
        }
    }

    #[test]
    fn css_display_3_blockify_and_inlinify() {
        assert_eq!(Display::Inline.blockify(), Display::Block);
        assert_eq!(Display::InlineBlock.blockify(), Display::Block);
        assert_eq!(Display::InlineFlex.blockify(), Display::Flex);
        assert_eq!(Display::InlineGrid.blockify(), Display::Grid);
        assert_eq!(Display::InlineTable.blockify(), Display::Table);
        assert_eq!(Display::InlineListItem.blockify(), Display::ListItem);
        assert_eq!(
            Display::InlineFlowRootListItem.blockify(),
            Display::FlowRootListItem
        );
        assert_eq!(Display::TableCell.blockify(), Display::Block);
        assert_eq!(Display::Math.blockify(), Display::BlockMath);
        assert_eq!(Display::Ruby.blockify(), Display::BlockRuby);
        assert_eq!(Display::Contents.blockify(), Display::Contents);
        assert_eq!(Display::None.blockify(), Display::None);

        assert_eq!(Display::Block.inlinify(), Display::InlineBlock);
        assert_eq!(Display::FlowRoot.inlinify(), Display::InlineBlock);
        assert_eq!(Display::Flex.inlinify(), Display::InlineFlex);
        assert_eq!(Display::Grid.inlinify(), Display::InlineGrid);
        assert_eq!(Display::Table.inlinify(), Display::InlineTable);
        assert_eq!(Display::ListItem.inlinify(), Display::InlineListItem);
        assert_eq!(
            Display::FlowRootListItem.inlinify(),
            Display::InlineFlowRootListItem
        );
    }

    #[test]
    fn cssom_property_validation_and_supports() {
        assert_eq!(
            validate_property_value("reading-flow", "FLEX-VISUAL").as_deref(),
            Some("flex-visual")
        );
        assert_eq!(validate_property_value("reading-flow", "auto"), None);
        assert_eq!(
            validate_property_value("reading-order", "42").as_deref(),
            Some("42")
        );
        assert_eq!(validate_property_value("reading-order", "1.5"), None);
        assert_eq!(validate_property_value("flex-grow", "-1"), None);
        assert_eq!(validate_property_value("flex-grow", "2").as_deref(), Some("2"));
        assert_eq!(validate_property_value("grid-auto-flow", "dense row").as_deref(), Some("dense"));
        assert_eq!(validate_property_value("grid-auto-flow", "row column"), None);

        assert!(eval_supports_condition("(display: inline flow-root)"));
        assert!(!eval_supports_condition("(display: invalid-display)"));
        assert!(eval_supports_condition(
            "(display: flex) and (not (display: invalid-display))"
        ));
        assert!(eval_supports_condition(
            "(--日本語: 1) and (display: flow-root)"
        ));
        assert!(eval_supports_condition(
            "(content: \"😀\") and (display: inline-table)"
        ));
        assert!(!eval_supports_condition("(display-visibility: none)"));
    }

    #[test]
    fn supports_unknown_properties_comments_important_and_parens() {
        // Unknown / unsupported properties must evaluate to false everywhere.
        assert!(!is_supported_css_property("position-anchor"));
        assert!(!is_supported_css_property("anchor-name"));
        assert!(!is_supported_css_property("field-sizing"));
        assert!(!is_supported_css_property("display-visibility"));
        assert!(!eval_supports_condition("(position-anchor: --tooltip)"));
        assert!(eval_supports_condition("not (position-anchor: --tooltip)"));
        assert!(!eval_supports_condition("(field-sizing: content)"));
        assert!(eval_supports_condition("not (field-sizing: content)"));

        // Supported newly added properties.
        assert!(is_supported_css_property("transition-behavior"));
        assert!(eval_supports_condition("(transition-behavior: allow-discrete)"));
        assert!(!eval_supports_condition("(transition-behavior: bogus)"));
        assert!(eval_supports_declaration("transition-behavior", "allow-discrete"));
        assert!(!eval_supports_declaration("transition-behavior", "bogus"));

        // `!important` and CSS comments.
        assert!(eval_supports_declaration("display", "flex !important"));
        assert!(!eval_supports_declaration("display", "flex !important junk"));
        assert!(!eval_supports_declaration("display", "flex; color: red"));
        assert!(eval_supports_condition("(display: /* comment */ flex !important)"));
        assert!(eval_supports_single_arg("display: /* c */ flex !important"));
        assert!(eval_supports_single_arg("/* c */ display: flex"));

        // Bare unparenthesized declarations are rejected in `@supports` & compound conditions.
        assert!(!eval_supports_condition("display: flex"));
        assert!(!eval_supports_condition("not display: flex"));
        assert!(!eval_supports_condition("(display: flex) and color: red"));
        assert!(!eval_supports_condition("(display: flex) and (color: red) or (display: grid)"));
        assert!(eval_supports_condition("(display: flex) and ((color: red) or (display: grid))"));
        assert!(eval_supports_single_arg("display: flex"));
        assert!(!eval_supports_single_arg("not display: flex"));
        assert!(!eval_supports_single_arg("(display: flex) and color: red"));

        // Escaped backslash before closing quote inside outer parens.
        assert!(eval_supports_condition(r#"(content: "\\")"#));
        assert!(eval_supports_condition(r#"(content: "\\") and (display: block)"#));
        assert!(!eval_supports_condition("selector(div) selector(span)"));
    }

    #[test]
    fn validate_var_whitespace_grid_minified_math_numbers_and_fit_content() {
        // Whitespace inside `var( --w )`.
        assert!(validate_property_value("display", "var( --disp )").is_some());
        assert!(validate_property_value("flex-basis", "var(\t--w, 10px)").is_some());
        assert!(validate_property_value("display", "var(not-custom)").is_none());

        // Minified Grid tracks & subgrid & math-fn repeat counts.
        assert!(validate_property_value("grid-template-columns", "[col-start]1fr[col-end]").is_some());
        assert!(validate_property_value("grid-template-columns", "[a]repeat(2,[b]100px)").is_some());
        assert!(validate_property_value("grid-template-columns", "repeat(calc(2), 1fr)").is_some());
        assert!(validate_property_value("grid-template-columns", "repeat(max(1, 2), 1fr)").is_some());
        assert!(validate_property_value("grid-template-columns", "subgrid[a]").is_some());
        assert!(validate_property_value("grid-template-columns", "subgrid [a] [b]").is_some());
        assert!(eval_supports_declaration("grid-template-columns", "subgrid repeat(2,[x]) [y]"));
        for unsupported in ["subgrid repeat(0,[a])", "subgrid repeat(auto-fill,[x])",
            "subgrid repeat(99999999,[x])", "subgrid repeat(2,[x],)", "subgrid repeat(2,10px)"]
        {
            assert!(!eval_supports_declaration("grid-template-columns", unsupported));
        }
        assert!(validate_property_value("grid-template-columns", "[a][b] 1fr").is_none());
        assert!(validate_property_value("grid-template-columns", "subgrid 100px").is_none());

        // Unitless math functions & typed length math validation.
        assert!(validate_property_value("flex-grow", "calc(1e-2)").is_some());
        assert!(validate_property_value("flex-grow", "calc(36px / 1rem)").is_some());
        assert!(validate_property_value("order", "sign(10px)").is_some());
        assert!(validate_property_value("flex-grow", "sqrt(4)").is_some());
        assert!(validate_property_value("order", "calc(10px + 20px)").is_none());
        assert!(validate_property_value("order", "(1)").is_none());
        assert!(validate_property_value("flex-basis", "calc(100% - 20px)").is_some());
        assert!(validate_property_value("flex-basis", "calc(-10px)").is_some());
        assert!(validate_property_value("flex-basis", "calc(2px + 3)").is_none());
        assert!(validate_property_value("flex-basis", "calc(auto)").is_none());
        assert!(validate_property_value("flex-basis", "calc(2px+2px)").is_none());

        // CSS Syntax 3 §4.3.3 invalid trailing-dot numbers.
        assert!(validate_property_value("flex-grow", "1.").is_none());
        assert!(validate_property_value("flex-grow", "1.e2").is_none());
        assert!(validate_property_value("flex-basis", "100.px").is_none());
        assert!(validate_property_value("flex-basis", ".5px").is_some());
        assert!(validate_property_value("flex-grow", "1.5e-2").is_some());

        // `fit-content(<length-percentage>)` on `flex-basis` and `flex`.
        assert!(validate_property_value("flex-basis", "fit-content(100px)").is_some());
        assert!(validate_property_value("flex-basis", "fit-content(50%)").is_some());
        assert!(validate_property_value("flex-basis", "fit-content(-10px)").is_none());
        assert!(validate_property_value("flex-basis", "fit-content(auto)").is_none());
        assert!(validate_property_value("flex", "1 0 fit-content(120px)").is_some());

        // Prefixed units (`rem`, `rex`, `rch`, `svw`, `lvh`, `dvw`, `cqw`) must not fail on shorter suffixes.
        for unit_val in ["2rem", "2em", "1.5rex", "3rch", "10svw", "10lvh", "10dvw", "5cqw", "1e2rem"] {
            assert!(
                validate_property_value("flex-basis", unit_val).is_some(),
                "expected valid length unit {unit_val}"
            );
        }
        assert!(validate_property_value("flex", "1 1 2rem").is_some());
        assert!(validate_property_value("grid-template-columns", "1rem 1fr").is_some());
        let decls = crate::parse_declarations(
            "flex-basis: 2rem; flex: 1 1 2rem; grid-template-columns: 1rem 1fr",
        );
        assert_eq!(decls.len(), 3);

        // Double-hyphen `<custom-ident>` prefixes are valid in Grid line names & placements.
        assert!(validate_property_value("grid-template-columns", "[--start] 40px [--end]").is_some());
        assert!(validate_property_value("grid-column", "--start / --end").is_some());
        assert!(validate_property_value("grid-column", "-1bad / --end").is_none());
        let grid_decls = crate::parse_declarations(
            "grid-template-columns: [--start] 40px [--end]; grid-column: --start / --end",
        );
        assert_eq!(grid_decls.len(), 2);

        // Decimal and scientific unitless zero spellings are valid `<length>` values.
        for zero in ["0", "+0", "-0", "0.0", "+0.0", "-0.0", ".0", "00.00", "0e0", "0.0e+5"] {
            assert!(
                validate_property_value("flex-basis", zero).is_some(),
                "expected valid unitless zero {zero}"
            );
            assert!(
                validate_property_value("flex", &format!("1 1 {zero}")).is_some(),
                "expected valid flex basis zero {zero}"
            );
            assert!(
                validate_property_value("grid-template-columns", &format!("{zero} 1fr")).is_some(),
                "expected valid grid track zero {zero}"
            );
        }
        assert!(validate_property_value("flex-basis", "0.").is_none());
        assert!(validate_property_value("flex-basis", "1e-1000").is_none());
        assert!(validate_property_value("flex", "1 10px 0.0").is_none());
        assert!(validate_property_value("flex", "0.0 1 2").is_none());
        let zero_decls = crate::parse_declarations(
            "flex-basis: 0.0; flex: 1 1 0.0; grid-template-columns: 0.0 1fr",
        );
        assert_eq!(zero_decls.len(), 3);

        // `@supports selector(...)` requires a single supported complex selector.
        assert!(eval_supports_condition("selector(div > .item)"));
        assert!(eval_supports_condition("selector(:has(> span))"));
        assert!(eval_supports_condition("selector(::before)"));
        assert!(eval_supports_condition("selector(:is(:totally-unknown))"));
        assert!(!eval_supports_condition("selector(:totally-unknown)"));
        assert!(!eval_supports_condition("selector(::totally-unknown)"));
        assert!(!eval_supports_condition("selector(:not(:totally-unknown))"));
        assert!(!eval_supports_condition("selector(a, b)"));
        assert!(!eval_supports_condition("selector(a,)"));
        assert!(!eval_supports_condition("selector()"));
        assert!(eval_supports_condition("not selector(:totally-unknown)"));
        assert!(eval_supports_condition("not selector(::totally-unknown)"));

        // Unsupported support functions and valid `<general-enclosed>` evaluate to `false`
        // without invalidating enclosing `or`/`not` expressions; malformed syntax still fails.
        assert!(!eval_supports_condition("font-tech(color-COLRv1)"));
        assert!(eval_supports_condition("(display: flex) or font-tech(color-COLRv1)"));
        assert!(eval_supports_condition("font-tech(color-COLRv1) or (display: flex)"));
        assert!(eval_supports_condition("not font-tech(color-COLRv1)"));
        assert!(eval_supports_condition("(display: flex) or (future-syntax)"));
        assert!(eval_supports_condition("not (future-syntax)"));
        assert!(!eval_supports_condition("not font-tech(color-COLRv1"));
        assert!(!eval_supports_condition("not font-tech(a) junk"));
        assert!(!eval_supports_condition("not 123(foo)"));
        assert!(!eval_supports_condition("(display: flex) or font-tech([unbalanced)"));
    }

    #[test]
    fn uppercase_var_revert_and_legacy_box_reset() {
        let doc = ferrum_html::parse_html(
            "<!doctype html><div id='a'></div><div id='b'></div>",
        );
        let sheet = crate::parse_stylesheet(
            r#"
            #a { --r: revert; display: -webkit-box; -webkit-box-orient: vertical; display: VAR(--r); }
            #b { content: url("a.png"); content: revert; }
            "#,
        );
        let styles = crate::compute_styles(
            &doc,
            &[sheet],
            crate::MediaViewport {
                width: 800.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &crate::InteractionState::default(),
        );
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        assert_eq!(styles[&a].display, Display::Block);
        assert_eq!(styles[&a].flex_direction, crate::FlexDirection::Row);
        assert_eq!(styles[&b].content_url, None);
    }

    #[test]
    fn pseudo_elements_resolve_em_lengths_against_own_font_size() {
        let doc = ferrum_html::parse_html(
            "<!doctype html><p id='p1'>Hello</p><p id='p2'>World</p>",
        );
        let sheet = crate::parse_stylesheet(
            r#"
            #p1, #p2 { font-size: 16px; }
            #p1::first-line { font-size: 2em; letter-spacing: 1em; }
            #p1::first-letter { font-size: 2em; padding-right: 1em; }
            #p2::first-line { letter-spacing: 1em; font-size: 2em; }
            #p2::first-letter { margin-right: 1em; font-size: 2em; }
            "#,
        );
        let styles = crate::compute_styles(
            &doc,
            &[sheet],
            crate::MediaViewport {
                width: 800.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &crate::InteractionState::default(),
        );
        let p1 = doc.get_element_by_id("p1").unwrap();
        let p2 = doc.get_element_by_id("p2").unwrap();
        let fl1 = styles[&p1].first_line.as_deref().unwrap();
        let fl2 = styles[&p2].first_line.as_deref().unwrap();
        assert_eq!(fl1.font_size, 32.0);
        assert_eq!(fl1.letter_spacing, 32.0);
        assert_eq!(fl2.font_size, 32.0);
        assert_eq!(fl2.letter_spacing, 32.0);
        let l1 = styles[&p1].first_letter.as_deref().unwrap();
        let l2 = styles[&p2].first_letter.as_deref().unwrap();
        assert_eq!(l1.font_size, 32.0);
        assert_eq!(l1.padding_right, crate::LengthVal::Px(32.0));
        assert_eq!(l2.font_size, 32.0);
        assert_eq!(l2.margin_right, crate::LengthVal::Px(32.0));
    }
}
