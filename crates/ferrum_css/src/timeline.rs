//! Scroll-driven animation timeline values (`animation-timeline`,
//! `scroll-timeline-*`, `view-timeline-*`, `animation-range*`).
//!
//! Parsing keeps lengths unresolved until the runtime knows the element's
//! font/viewport context. Range resolution is pure arithmetic shared by the
//! CSS engine and the JS runtime.
use crate::values::{parse_length, split_top_level_commas, split_top_level_spaces};
use crate::UnitContext;
use crate::LengthVal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineAxis {
    Block,
    Inline,
    X,
    Y,
}
impl Default for TimelineAxis {
    fn default() -> Self {
        Self::Block
    }
}
impl TimelineAxis {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "block" => Some(Self::Block),
            "inline" => Some(Self::Inline),
            "x" => Some(Self::X),
            "y" => Some(Self::Y),
            _ => None,
        }
    }
    pub fn css_text(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::X => "x",
            Self::Y => "y",
        }
    }
    pub fn horizontal(self, writing_mode: crate::WritingMode) -> bool {
        match self {
            Self::X => true,
            Self::Y => false,
            Self::Inline => !writing_mode.is_vertical(),
            Self::Block => writing_mode.is_vertical(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScrollScroller {
    Auto,
    Nearest,
    SelfEl,
    Root,
    Named(String),
}
impl Default for ScrollScroller {
    fn default() -> Self {
        Self::Auto
    }
}
impl ScrollScroller {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let low = s.to_ascii_lowercase();
        Some(match low.as_str() {
            "auto" => Self::Auto,
            "nearest" => Self::Nearest,
            "self" => Self::SelfEl,
            "root" => Self::Root,
            _ => {
                if is_dashed_ident(s) {
                    Self::Named(s.to_owned())
                } else {
                    return None;
                }
            }
        })
    }
    pub fn css_text(&self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::Nearest => "nearest".into(),
            Self::SelfEl => "self".into(),
            Self::Root => "root".into(),
            Self::Named(n) => n.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ViewInsetValue {
    Auto,
    Length(LengthVal),
}
impl Default for ViewInsetValue {
    fn default() -> Self {
        Self::Auto
    }
}
impl ViewInsetValue {
    pub fn parse(raw: &str, ctx: UnitContext) -> Option<Self> {
        if raw.trim().eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let length = parse_length(raw, ctx)?;
        if matches!(length, LengthVal::Auto | LengthVal::None) {
            return None;
        }
        Some(Self::Length(length))
    }
    pub fn css_text(&self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::Length(v) => v.css_text(),
        }
    }
    pub fn resolve_px(&self, base: f32) -> f32 {
        match self {
            Self::Auto => 0.0,
            Self::Length(v) => v.resolve_or(base, 0.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ViewTimelineInset {
    pub start: ViewInsetValue,
    pub end: ViewInsetValue,
}
impl ViewTimelineInset {
    pub fn is_auto(&self) -> bool {
        matches!(self.start, ViewInsetValue::Auto) && matches!(self.end, ViewInsetValue::Auto)
    }
    pub fn css_text(&self) -> String {
        match (&self.start, &self.end) {
            (ViewInsetValue::Auto, ViewInsetValue::Auto) => "auto".into(),
            (a, b) if a == b => a.css_text(),
            (a, b) => format!("{} {}", a.css_text(), b.css_text()),
        }
    }
    pub fn resolve_px(&self, scrollport: f32) -> (f32, f32) {
        (
            self.start.resolve_px(scrollport),
            self.end.resolve_px(scrollport),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TimelineReference {
    Auto,
    None,
    Named(String),
    Scroll {
        scroller: ScrollScroller,
        axis: Option<TimelineAxis>,
    },
    View {
        scroller: ScrollScroller,
        axis: Option<TimelineAxis>,
        inset: ViewTimelineInset,
    },
}
impl Default for TimelineReference {
    fn default() -> Self {
        Self::Auto
    }
}
impl TimelineReference {
    pub fn css_text(&self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::None => "none".into(),
            Self::Named(n) => n.clone(),
            Self::Scroll { scroller, axis } => {
                let mut out = format!("scroll({}", scroller.css_text());
                if let Some(axis) = axis {
                    out.push(' ');
                    out.push_str(axis.css_text());
                }
                out.push(')');
                out
            }
            Self::View {
                scroller,
                axis,
                inset,
            } => {
                let mut out = format!("view({}", scroller.css_text());
                if let Some(axis) = axis {
                    out.push(' ');
                    out.push_str(axis.css_text());
                }
                if !inset.is_auto() {
                    out.push(' ');
                    out.push_str(&inset.css_text());
                }
                out.push(')');
                out
            }
        }
    }
}

fn parse_function(raw: &str) -> Option<(&str, &str)> {
    let s = raw.trim();
    let open = s.find('(')?;
    if !s.ends_with(')') {
        return None;
    }
    let name = s[..open].trim();
    let inner = &s[open + 1..s.len() - 1];
    Some((name, inner))
}

fn parse_inset_tokens(tokens: &[&str], ctx: UnitContext) -> Option<ViewTimelineInset> {
    match tokens {
        [] => Some(ViewTimelineInset::default()),
        [a] => Some(ViewTimelineInset {
            start: ViewInsetValue::parse(*a, ctx)?,
            end: ViewInsetValue::parse(*a, ctx)?,
        }),
        [a, b] => Some(ViewTimelineInset {
            start: ViewInsetValue::parse(*a, ctx)?,
            end: ViewInsetValue::parse(*b, ctx)?,
        }),
        _ => None,
    }
}

/// Parses one item of `animation-timeline`.
pub fn parse_timeline_reference(raw: &str, ctx: UnitContext) -> Option<TimelineReference> {
    let s = raw.trim();
    let low = s.to_ascii_lowercase();
    if low == "auto" {
        return Some(TimelineReference::Auto);
    }
    if low == "none" {
        return Some(TimelineReference::None);
    }
    if is_dashed_ident(s) {
        return Some(TimelineReference::Named(s.to_owned()));
    }
    let (name, inner) = parse_function(s)?;
    let tokens = split_top_level_spaces(inner);
    match name.to_ascii_lowercase().as_str() {
        "scroll" => {
            if tokens.len() > 2 {
                return None;
            }
            let mut scroller = ScrollScroller::default();
            let mut axis = None;
            for token in tokens {
                if let Some(a) = TimelineAxis::parse(token) {
                    if axis.replace(a).is_some() {
                        return None;
                    }
                } else if let Some(sc) = ScrollScroller::parse(token) {
                    scroller = sc;
                } else {
                    return None;
                }
            }
            Some(TimelineReference::Scroll { scroller, axis })
        }
        "view" => {
            let mut scroller = ScrollScroller::default();
            let mut axis = None;
            let mut i = 0usize;
            if let Some(first) = tokens.first()
                && TimelineAxis::parse(*first).is_none()
                && let Some(sc) = ScrollScroller::parse(*first)
            {
                scroller = sc;
                i += 1;
            }
            if let Some(token) = tokens.get(i)
                && let Some(a) = TimelineAxis::parse(*token)
            {
                axis = Some(a);
                i += 1;
            }
            let inset = parse_inset_tokens(&tokens[i..], ctx)?;
            Some(TimelineReference::View {
                scroller,
                axis,
                inset,
            })
        }
        _ => None,
    }
}

/// Parses a comma-separated `animation-timeline` list.
pub fn parse_timeline_list(raw: &str, ctx: UnitContext) -> Option<Vec<TimelineReference>> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    parts
        .into_iter()
        .map(|part| parse_timeline_reference(part, ctx))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeName {
    Cover,
    Contain,
    Entry,
    Exit,
    EntryCrossing,
    ExitCrossing,
}
impl RangeName {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_ascii_lowercase().as_str() {
            "cover" => Self::Cover,
            "contain" => Self::Contain,
            "entry" => Self::Entry,
            "exit" => Self::Exit,
            "entry-crossing" => Self::EntryCrossing,
            "exit-crossing" => Self::ExitCrossing,
            _ => return None,
        })
    }
    pub fn css_text(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Entry => "entry",
            Self::Exit => "exit",
            Self::EntryCrossing => "entry-crossing",
            Self::ExitCrossing => "exit-crossing",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RangeOffset {
    Percent(f32),
    Length(LengthVal),
}
impl RangeOffset {
    pub fn parse(raw: &str, ctx: UnitContext) -> Option<Self> {
        let s = raw.trim();
        if let Some(pct) = s.strip_suffix('%') {
            let v = pct.trim().parse::<f32>().ok()?;
            if v.is_finite() {
                return Some(Self::Percent(v));
            }
            return None;
        }
        let length = parse_length(s, ctx)?;
        if matches!(length, LengthVal::Auto | LengthVal::None) {
            return None;
        }
        Some(Self::Length(length))
    }
    pub fn css_text(&self) -> String {
        match self {
            Self::Percent(p) => format_number(*p as f64) + "%",
            Self::Length(v) => v.css_text(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum RangeBoundary {
    #[default]
    Normal,
    Offset(RangeOffset),
    Named {
        name: RangeName,
        offset: Option<RangeOffset>,
    },
}
impl RangeBoundary {
    pub fn css_text(&self, is_start: bool) -> String {
        let _ = is_start;
        match self {
            Self::Normal => "normal".into(),
            Self::Offset(off) => off.css_text(),
            Self::Named { name, offset } => match offset {
                Some(off) => format!("{} {}", name.css_text(), off.css_text()),
                None => name.css_text().into(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScrollTimelineSpec {
    pub reference: TimelineReference,
    pub range_start: RangeBoundary,
    pub range_end: RangeBoundary,
}

fn format_number(n: f64) -> String {
    let r = (n * 1000.0).round() / 1000.0;
    if r == 0.0 {
        "0".into()
    } else {
        format!("{r}")
    }
}

fn parse_range_boundary_tokens(
    tokens: &[String],
    pos: &mut usize,
    ctx: UnitContext,
) -> Option<RangeBoundary> {
    let token = tokens.get(*pos)?;
    let low = token.to_ascii_lowercase();
    if low == "normal" {
        *pos += 1;
        return Some(RangeBoundary::Normal);
    }
    if let Some(name) = RangeName::parse(&low) {
        *pos += 1;
        let offset = if let Some(next) = tokens.get(*pos)
            && let Some(off) = RangeOffset::parse(next, ctx)
        {
            *pos += 1;
            Some(off)
        } else {
            None
        };
        return Some(RangeBoundary::Named { name, offset });
    }
    let off = RangeOffset::parse(token, ctx)?;
    *pos += 1;
    Some(RangeBoundary::Offset(off))
}

/// Parses a single `animation-range-start` / `animation-range-end` value.
pub fn parse_range_boundary_value(
    raw: &str,
    is_start: bool,
    ctx: UnitContext,
) -> Option<RangeBoundary> {
    let tokens: Vec<String> = split_top_level_spaces(raw)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let boundary = parse_range_boundary_tokens(&tokens, &mut pos, ctx)?;
    if pos != tokens.len() {
        return None;
    }
    let _ = is_start;
    Some(boundary)
}

/// Parses `animation-range`: one or two boundary values.
pub fn parse_range_pair(raw: &str, ctx: UnitContext) -> Option<(RangeBoundary, Option<RangeBoundary>)> {
    let tokens: Vec<String> = split_top_level_spaces(raw)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let start = parse_range_boundary_tokens(&tokens, &mut pos, ctx)?;
    let end = if pos < tokens.len() {
        Some(parse_range_boundary_tokens(&tokens, &mut pos, ctx)?)
    } else {
        None
    };
    if pos != tokens.len() {
        return None;
    }
    Some((start, end))
}

/// Parses a comma-separated `animation-range` list for multiple animations.
pub fn parse_range_list(
    raw: &str,
    ctx: UnitContext,
) -> Option<Vec<(RangeBoundary, Option<RangeBoundary>)>> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    parts
        .into_iter()
        .map(|part| parse_range_pair(part, ctx))
        .collect()
}

#[derive(Clone, Copy, Debug)]
pub struct ViewRangeGeometry {
    pub viewport: f32,
    pub subject: f32,
}
impl ViewRangeGeometry {
    pub fn distance(self) -> f32 {
        (self.viewport + self.subject).max(0.0)
    }
    pub fn named_fraction(self, name: RangeName) -> (f32, f32) {
        let d = self.distance();
        if d <= 0.0 {
            return (0.0, 1.0);
        }
        let s = self.subject / d;
        let v = self.viewport / d;
        match name {
            RangeName::Cover => (0.0, 1.0),
            RangeName::Contain => (s.min(v), s.max(v)),
            RangeName::Entry => (0.0, s.min(v)),
            RangeName::Exit => (s.max(v), 1.0),
            RangeName::EntryCrossing => (0.0, s),
            RangeName::ExitCrossing => (v, 1.0),
        }
    }
}

fn offset_fraction(offset: &RangeOffset, distance: f32) -> f32 {
    match offset {
        RangeOffset::Percent(p) => *p / 100.0,
        RangeOffset::Length(v) => {
            if distance.abs() <= f32::EPSILON {
                0.0
            } else {
                v.resolve_or(distance, 0.0) / distance
            }
        }
    }
}

/// Resolves a boundary to a fraction of the full timeline range. `view` is
/// `Some` for view timelines; `scroll_len` is the scrollable distance for
/// scroll timelines (`None` when unavailable).
pub fn resolve_range_fraction(
    boundary: &RangeBoundary,
    is_start: bool,
    view: Option<ViewRangeGeometry>,
    scroll_len: Option<f32>,
) -> f32 {
    let distance = match (view, scroll_len) {
        (Some(v), _) => v.distance(),
        (None, Some(len)) => len.max(0.0),
        _ => 0.0,
    };
    match boundary {
        RangeBoundary::Normal => {
            if is_start {
                0.0
            } else {
                1.0
            }
        }
        RangeBoundary::Offset(off) => offset_fraction(off, distance),
        RangeBoundary::Named { name, offset } => {
            let (ns, ne) = match view {
                Some(v) => v.named_fraction(*name),
                None => (0.0, 1.0),
            };
            match offset {
                None => {
                    if is_start {
                        ns
                    } else {
                        ne
                    }
                }
                Some(off) => ns + offset_fraction(off, distance) * (ne - ns),
            }
        }
    }
}

/// Resolves `animation-range` start/end fractions and normalizes the current
/// timeline fraction into an animation active-range progress value (0=start,
/// 1=end, outside values represent before/after phases for fill handling).
pub fn active_progress(
    timeline_fraction: f32,
    view: Option<ViewRangeGeometry>,
    scroll_len: Option<f32>,
    spec: &ScrollTimelineSpec,
) -> f32 {
    let start = resolve_range_fraction(&spec.range_start, true, view, scroll_len);
    let end = resolve_range_fraction(&spec.range_end, false, view, scroll_len);
    let span = end - start;
    if span.abs() < 1e-6 {
        if timeline_fraction >= end {
            1.0
        } else {
            -1.0
        }
    } else {
        (timeline_fraction - start) / span
    }
}

pub fn is_dashed_ident(s: &str) -> bool {
    let s = s.trim();
    s.starts_with("--") && s.len() > 2 && is_css_ident(s)
}

pub fn is_css_ident(s: &str) -> bool {
    let s = s.trim();
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '-' || !first.is_ascii()) {
        return false;
    }
    if first == '-'
        && let Some(second) = chars.clone().next()
        && !(second.is_ascii_alphabetic() || second == '_' || second == '-' || !second.is_ascii())
    {
        return false;
    }
    chars.all(|c| {
        c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii()
    })
}

pub fn parse_inset_value(raw: &str, ctx: UnitContext) -> Option<ViewTimelineInset> {
    let tokens = split_top_level_spaces(raw);
    match tokens.len() {
        0 => None,
        1 => {
            let v = ViewInsetValue::parse(tokens[0], ctx)?;
            Some(ViewTimelineInset {
                start: v.clone(),
                end: v,
            })
        }
        2 => Some(ViewTimelineInset {
            start: ViewInsetValue::parse(tokens[0], ctx)?,
            end: ViewInsetValue::parse(tokens[1], ctx)?,
        }),
        _ => None,
    }
}

/// Parses `scroll-timeline` shorthand: `<name> [<axis>]?`.
pub fn parse_scroll_timeline_shorthand(raw: &str) -> Option<(Option<String>, TimelineAxis)> {
    let tokens = split_top_level_spaces(raw);
    match tokens.as_slice() {
        [name] => Some((parse_timeline_name(*name)?, TimelineAxis::Block)),
        [name, axis] => Some((
            parse_timeline_name(*name)?,
            TimelineAxis::parse(*axis)?,
        )),
        _ => None,
    }
}

/// Parses `view-timeline` shorthand: `<name> [<axis>]? [<inset>]?`.
pub fn parse_view_timeline_shorthand(
    raw: &str,
    ctx: UnitContext,
) -> Option<(Option<String>, TimelineAxis, ViewTimelineInset)> {
    let tokens = split_top_level_spaces(raw);
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let name = parse_timeline_name(tokens[0])?;
    let mut axis = TimelineAxis::Block;
    let mut i = 1;
    if let Some(a) = tokens.get(i).and_then(|t| TimelineAxis::parse(*t)) {
        axis = a;
        i += 1;
    }
    let rest = &tokens[i..];
    let inset = match rest.len() {
        0 => ViewTimelineInset::default(),
        1 => {
            let v = ViewInsetValue::parse(rest[0], ctx)?;
            ViewTimelineInset {
                start: v.clone(),
                end: v,
            }
        }
        2 => ViewTimelineInset {
            start: ViewInsetValue::parse(rest[0], ctx)?,
            end: ViewInsetValue::parse(rest[1], ctx)?,
        },
        _ => return None,
    };
    Some((name, axis, inset))
}

pub fn parse_timeline_name(raw: &str) -> Option<Option<String>> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    if is_dashed_ident(s) || is_css_ident(s) {
        return Some(Some(s.to_owned()));
    }
    None
}

pub fn parse_inset_list(raw: &str, ctx: UnitContext) -> Option<Vec<ViewTimelineInset>> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    parts
        .into_iter()
        .map(|part| parse_inset_value(part, ctx))
        .collect()
}

pub fn parse_timeline_name_list(raw: &str) -> Option<Vec<Option<String>>> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    parts.into_iter().map(parse_timeline_name).collect()
}

pub fn parse_axis_list(raw: &str) -> Option<Vec<TimelineAxis>> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    parts.into_iter().map(TimelineAxis::parse).collect()
}

/// Parses a comma-separated `scroll-timeline` shorthand list.
pub fn parse_scroll_timeline_shorthand_list(
    raw: &str,
) -> Option<(Vec<Option<String>>, Vec<TimelineAxis>)> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    let mut names = Vec::with_capacity(parts.len());
    let mut axes = Vec::with_capacity(parts.len());
    for part in parts {
        let (name, axis) = parse_scroll_timeline_shorthand(part)?;
        names.push(name);
        axes.push(axis);
    }
    Some((names, axes))
}

/// Parses a comma-separated `view-timeline` shorthand list.
pub fn parse_view_timeline_shorthand_list(
    raw: &str,
    ctx: UnitContext,
) -> Option<(Vec<Option<String>>, Vec<TimelineAxis>, Vec<ViewTimelineInset>)> {
    let parts = split_top_level_commas(raw);
    if parts.is_empty() {
        return None;
    }
    let mut names = Vec::with_capacity(parts.len());
    let mut axes = Vec::with_capacity(parts.len());
    let mut insets = Vec::with_capacity(parts.len());
    for part in parts {
        let (name, axis, inset) = parse_view_timeline_shorthand(part, ctx)?;
        names.push(name);
        axes.push(axis);
        insets.push(inset);
    }
    Some((names, axes, insets))
}

/// Parses a comma-separated timeline name list (`none` or idents). Returns the
/// canonical serialized text.
pub fn validate_timeline_names(raw: &str) -> Option<String> {
    let names = parse_timeline_name_list(raw)?;
    Some(
        names
            .into_iter()
            .map(|n| n.unwrap_or_else(|| "none".to_owned()))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

pub fn validate_axis_list(raw: &str) -> Option<String> {
    let axes = parse_axis_list(raw)?;
    Some(
        axes.into_iter()
            .map(TimelineAxis::css_text)
            .collect::<Vec<_>>()
            .join(", "),
    )
}
