//! CSS3 Cascade, Inheritance, Custom Properties (`var(--...)`), and `ComputedStyle` resolution.

use crate::parser::{
    matches_media_query, parse_declarations, parse_stylesheet, Declaration, MediaViewport,
    Stylesheet,
};
use crate::selector::{
    matches_scoped, InteractionState, PseudoElement, Specificity,
};
use crate::gradient::{Gradient, parse_layers};
use crate::ua::USER_AGENT_CSS;
use crate::values::{
    ascii_lower,
    parse_box_shadows, parse_color_themed, parse_length, parse_px,
    split_top_level_spaces, BoxShadow, CssColor, LengthVal, UnitContext,
};
/// Case-insensitive ASCII substring check without allocating a lowercased copy.
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    !n.is_empty() && n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// `sibling-index()` / `sibling-count()` need the live sibling position even
/// when the element's own attributes did not change.
fn contains_sibling_fn(value: &str) -> bool {
    contains_ascii_ci(value, "sibling-index") || contains_ascii_ci(value, "sibling-count")
}

use ferrum_html::{CompatMode, Document, NodeId};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Diagnostics enabled by `FERRUM_STYLE_DEBUG=1`: per-phase timings of
/// `compute_node` accumulated between `StyleCache::compute` calls.
pub(crate) mod perf_debug {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    pub fn enabled() -> bool {
        static ONCE: OnceLock<bool> = OnceLock::new();
        *ONCE.get_or_init(|| std::env::var_os("FERRUM_STYLE_DEBUG").is_some())
    }
    pub static PHASES_NS: [AtomicU64; 4] = [
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ];
    pub static CALLS: AtomicU64 = AtomicU64::new(0);
    pub fn reset() {
        for phase in &PHASES_NS {
            phase.store(0, Ordering::Relaxed);
        }
        CALLS.store(0, Ordering::Relaxed);
    }
    pub fn add(index: usize, elapsed: std::time::Duration) {
        PHASES_NS[index].fetch_add(elapsed.as_nanos().min(u64::MAX as u128) as u64, Ordering::Relaxed);
    }
    pub fn mark(last: &mut Option<Instant>, index: usize) {
        if let Some(prev) = last.as_mut() {
            let now = Instant::now();
            add(index, now.saturating_duration_since(*prev));
            *prev = now;
        }
    }
    pub fn report(tag: &str) {
        let calls = CALLS.load(Ordering::Relaxed).max(1);
        let ms = |i: usize| PHASES_NS[i].load(Ordering::Relaxed) as f64 / 1e6;
        eprintln!(
            "[style-debug] {tag}: calls={calls} inherit={:.2}ms cand={:.2}ms decl={:.2}ms pseudo={:.2}ms total={:.2}ms",
            ms(0),
            ms(1),
            ms(2),
            ms(3),
            ms(0) + ms(1) + ms(2) + ms(3)
        );
    }
}
mod grid;
pub use grid::{GridLine, GridPlacement};
mod background;
pub use background::{BgBox, BgPattern, BgRepeat};
pub(crate) mod vector;
pub use vector::VectorStyle;

#[inline]
fn contains_ascii_ci_var(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 4
        && b.windows(4).any(|w| {
            (w[0] | 0x20) == b'v'
                && (w[1] | 0x20) == b'a'
                && (w[2] | 0x20) == b'r'
                && w[3] == b'('
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarWidth {
    Auto,
    Thin,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarGutter {
    #[default]
    Auto,
    Stable,
    BothEdges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorScheme {
    #[default]
    Normal,
    Light,
    Dark,
    LightDark,
}

impl ColorScheme {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut light = false;
        let mut dark = false;
        let mut any = false;
        for tok in raw.split_ascii_whitespace() {
            match tok.to_ascii_lowercase().as_str() {
                "normal" => {
                    if any {
                        return None;
                    }
                    return Some(Self::Normal);
                }
                "only" => {}
                "light" => {
                    light = true;
                    any = true;
                }
                "dark" => {
                    dark = true;
                    any = true;
                }
                _ => return None,
            }
        }
        if !any {
            return None;
        }
        Some(match (light, dark) {
            (true, true) => Self::LightDark,
            (false, true) => Self::Dark,
            _ => Self::Light,
        })
    }

    pub fn css_text(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::LightDark => "light dark",
        }
    }

    pub fn effective_dark(self, viewport_dark: bool) -> bool {
        match self {
            Self::Dark => true,
            Self::LightDark => viewport_dark,
            Self::Normal | Self::Light => false,
        }
    }
}

/// Computed values of the legacy `::-webkit-scrollbar*` pseudo-elements.
/// Only the properties that the scrollbar painter understands are retained.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WebkitScrollbarStyle {
    pub hide_x: bool,
    pub hide_y: bool,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub thumb_color: Option<CssColor>,
    pub track_color: Option<CssColor>,
    pub corner_color: Option<CssColor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow { Visible, Hidden, Clip, Scroll, Auto }
impl Overflow {
    fn parse(value:&str)->Option<Self>{
        Some(match value {
            "visible"=>Self::Visible, "hidden"=>Self::Hidden, "clip"=>Self::Clip,
            "scroll"=>Self::Scroll, "auto" | "overlay"=>Self::Auto, _=>return None
        })
    }
    fn computed(self,other:Self)->Self{
        if matches!(other,Self::Clip|Self::Visible){return self}
        match self {
            Self::Visible=>Self::Auto,
            Self::Clip=>Self::Hidden,
            _=>self,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    FlowRoot,
    ListItem,
    InlineListItem,
    FlowRootListItem,
    InlineFlowRootListItem,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableColumnGroup,
    TableColumn,
    TableCell,
    TableCaption,
    Math,
    BlockMath,
    Ruby,
    BlockRuby,
    RubyBase,
    RubyText,
    Contents,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadingFlow {
    Normal,
    FlexVisual,
    FlexFlow,
    GridRows,
    GridColumns,
    GridOrder,
    SourceOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellAlign {
    Top,
    Middle,
    Bottom,
    Baseline,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
    Offset(LengthVal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizing {
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatMode {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearMode {
    None,
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    pub fn is_none(self) -> bool {
        matches!(self, Self::None | Self::Hidden)
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Hidden => "hidden",
            Self::Solid => "solid",
            Self::Dashed => "dashed",
            Self::Dotted => "dotted",
            Self::Double => "double",
            Self::Groove => "groove",
            Self::Ridge => "ridge",
            Self::Inset => "inset",
            Self::Outset => "outset",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    End,
    Left,
    Center,
    Right,
    Justify,
    /// Blink's legacy `-webkit-*` aliases. They serialize verbatim and
    /// `-webkit-center` additionally centers block-level tables; `physical`
    /// maps them to the matching standard alignment for rendering.
    WebkitLeft,
    WebkitCenter,
    WebkitRight,
}

impl TextAlign {
    pub fn physical(self, rtl: bool) -> Self {
        match (self, rtl) {
            (Self::Start, false) | (Self::End, true) => Self::Left,
            (Self::Start, true) | (Self::End, false) => Self::Right,
            (Self::WebkitLeft, _) => Self::Left,
            (Self::WebkitCenter, _) => Self::Center,
            (Self::WebkitRight, _) => Self::Right,
            _ => self,
        }
    }

    pub fn is_webkit(self) -> bool {
        matches!(self, Self::WebkitLeft | Self::WebkitCenter | Self::WebkitRight)
    }

    pub fn css_text(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::Justify => "justify",
            Self::WebkitLeft => "-webkit-left",
            Self::WebkitCenter => "-webkit-center",
            Self::WebkitRight => "-webkit-right",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MultiColumn {
    /// Zero means automatic; a fixed width can determine the count.
    pub count: u16,
    pub width: Option<f32>,
    pub fill_auto: bool,
    pub explicit_gap: bool,
}

impl MultiColumn {
    fn set(&mut self, property: &str, value: &str, ctx: UnitContext) {
        if property == "column-fill" {
            match value.to_ascii_lowercase().as_str() {
                "auto" => self.fill_auto = true,
                "balance" | "balance-all" => self.fill_auto = false,
                _ => {}
            }
            return;
        }
        let parts = split_top_level_spaces(value);
        if parts.is_empty() || parts.len() > if property == "columns" { 2 } else { 1 } {
            return;
        }
        let mut count = None;
        let mut width = None;
        for part in parts {
            if part.eq_ignore_ascii_case("auto") {
                continue;
            }
            if property != "column-width" && let Ok(n) = part.parse::<u32>() {
                if n == 0 || count.is_some() {
                    return;
                }
                count = Some(n.min(1000) as u16);
            } else if property != "column-count"
                && width.is_none()
                && let Some(LengthVal::Px(w)) = parse_length(part, ctx)
                && w >= 0.
            {
                width = Some(w.max(1.));
            } else {
                return;
            }
        }
        if property != "column-width" { self.count = count.unwrap_or_default(); }
        if property != "column-count" { self.width = width; }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerEvents {
    Auto,
    None,
    VisiblePainted,
    VisibleFill,
    VisibleStroke,
    Visible,
    Painted,
    Fill,
    Stroke,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
}

impl WhiteSpace {
    pub fn allows_wrap(self) -> bool {
        matches!(self, Self::Normal | Self::PreWrap)
    }

    fn with_wrap(self, wrap: bool) -> Self {
        match (matches!(self, Self::Pre | Self::PreWrap), wrap) {
            (true, true) => Self::PreWrap,
            (true, false) => Self::Pre,
            (false, true) => Self::Normal,
            (false, false) => Self::Nowrap,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
    /// Legacy Chrome alias accepted by `word-break`; behaves like
    /// `overflow-wrap: anywhere` for line breaking without changing min-content.
    BreakWord,
}

impl WordBreak {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "normal" => Some(Self::Normal),
            "break-all" => Some(Self::BreakAll),
            "keep-all" => Some(Self::KeepAll),
            "break-word" => Some(Self::BreakWord),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::BreakAll => "break-all",
            Self::KeepAll => "keep-all",
            Self::BreakWord => "break-word",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverflowWrap {
    #[default]
    Normal,
    Anywhere,
    BreakWord,
}

impl OverflowWrap {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "normal" => Some(Self::Normal),
            "anywhere" => Some(Self::Anywhere),
            "break-word" => Some(Self::BreakWord),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Anywhere => "anywhere",
            Self::BreakWord => "break-word",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hyphens {
    None,
    #[default]
    Manual,
    Auto,
}

impl Hyphens {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "none" => Some(Self::None),
            "manual" => Some(Self::Manual),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineBreak {
    #[default]
    Auto,
    Loose,
    Normal,
    Strict,
    Anywhere,
}

impl LineBreak {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "auto" => Some(Self::Auto),
            "loose" => Some(Self::Loose),
            "normal" => Some(Self::Normal),
            "strict" => Some(Self::Strict),
            "anywhere" => Some(Self::Anywhere),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Loose => "loose",
            Self::Normal => "normal",
            Self::Strict => "strict",
            Self::Anywhere => "anywhere",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WritingMode {
    #[default]
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

impl WritingMode {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "horizontal-tb" | "lr" | "lr-tb" | "rl" | "rl-tb" => Some(Self::HorizontalTb),
            "vertical-rl" | "tb" | "tb-rl" => Some(Self::VerticalRl),
            "vertical-lr" => Some(Self::VerticalLr),
            "sideways-rl" => Some(Self::SidewaysRl),
            "sideways-lr" => Some(Self::SidewaysLr),
            _ => None,
        }
    }

    pub fn css_text(self) -> &'static str {
        match self {
            Self::HorizontalTb => "horizontal-tb",
            Self::VerticalRl => "vertical-rl",
            Self::VerticalLr => "vertical-lr",
            Self::SidewaysRl => "sideways-rl",
            Self::SidewaysLr => "sideways-lr",
        }
    }

    pub fn is_vertical(self) -> bool {
        !matches!(self, Self::HorizontalTb)
    }

    pub fn is_sideways(self) -> bool {
        matches!(self, Self::SidewaysRl | Self::SidewaysLr)
    }

    /// Block flow of vertical writing modes runs right-to-left for `*-rl`.
    pub fn block_rtl(self) -> bool {
        matches!(self, Self::VerticalRl | Self::SidewaysRl)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextOrientation {
    #[default]
    Mixed,
    Upright,
    Sideways,
}

impl TextOrientation {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "mixed" => Some(Self::Mixed),
            "upright" => Some(Self::Upright),
            "sideways" => Some(Self::Sideways),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Upright => "upright",
            Self::Sideways => "sideways",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollSnapAxis {
    #[default]
    None,
    X,
    Y,
    Both,
    Block,
    Inline,
}

impl ScrollSnapAxis {
    pub fn css(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::X => "x",
            Self::Y => "y",
            Self::Both => "both",
            Self::Block => "block",
            Self::Inline => "inline",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapStrictness {
    #[default]
    Proximity,
    Mandatory,
}

impl SnapStrictness {
    pub fn css(self) -> &'static str {
        match self {
            Self::Proximity => "proximity",
            Self::Mandatory => "mandatory",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollSnapType {
    pub axis: ScrollSnapAxis,
    pub strictness: SnapStrictness,
}

impl ScrollSnapType {
    pub const NONE: Self = Self {
        axis: ScrollSnapAxis::None,
        strictness: SnapStrictness::Proximity,
    };

    pub fn css_text(self) -> String {
        match self.axis {
            ScrollSnapAxis::None => "none".to_owned(),
            axis => {
                let base = axis.css();
                if self.strictness == SnapStrictness::Mandatory {
                    format!("{base} mandatory")
                } else {
                    base.to_owned()
                }
            }
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let mut words = value.split_ascii_whitespace();
        let first = words.next()?;
        let axis = match ascii_lower(first).as_ref() {
            "none" => {
                if words.next().is_some() {
                    return None;
                }
                return Some(Self::NONE);
            }
            "x" => ScrollSnapAxis::X,
            "y" => ScrollSnapAxis::Y,
            "both" => ScrollSnapAxis::Both,
            "block" => ScrollSnapAxis::Block,
            "inline" => ScrollSnapAxis::Inline,
            _ => return None,
        };
        let strictness = match words.next() {
            None => SnapStrictness::Proximity,
            Some(word) => match ascii_lower(word).as_ref() {
                "mandatory" => SnapStrictness::Mandatory,
                "proximity" => SnapStrictness::Proximity,
                _ => return None,
            },
        };
        if words.next().is_some() {
            return None;
        }
        Some(Self { axis, strictness })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollSnapAlign {
    #[default]
    None,
    Start,
    End,
    Center,
}

impl ScrollSnapAlign {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "none" => Some(Self::None),
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "center" => Some(Self::Center),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Start => "start",
            Self::End => "end",
            Self::Center => "center",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverscrollBehavior {
    #[default]
    Auto,
    Contain,
    None,
}

impl OverscrollBehavior {
    pub fn parse(value: &str) -> Option<Self> {
        match ascii_lower(value.trim()).as_ref() {
            "auto" => Some(Self::Auto),
            "contain" => Some(Self::Contain),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub fn css(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Contain => "contain",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    Nowrap,
    Wrap,
    WrapReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyContent {
    Normal,
    Stretch,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignItems {
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyleType {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GridTrack {
    /// The axis shares the tracks spanned by this item in its parent grid.
    Subgrid,
    MinMax(Box<(GridTrack, GridTrack)>),
    Math(LengthVal),
    Px(f32),
    Percent(f32),
    Calc { px: f32, percent: f32 },
    Fr(f32),
    FitContent(LengthVal),
    MinContent,
    MaxContent,
    Auto,
}

impl GridTrack {
    pub fn css_text(&self) -> String {
        let num = |n: f32| {
            let r = (n * 1000.0).round() / 1000.0;
            let v = if r == 0.0 { 0.0 } else { r };
            format!("{v}")
        };
        match self {
            Self::Subgrid => "subgrid".to_owned(),
            Self::Auto => "auto".to_owned(),
            Self::MinContent => "min-content".to_owned(),
            Self::MaxContent => "max-content".to_owned(),
            Self::Px(p) => format!("{}px", num(*p)),
            Self::Percent(p) => format!("{}%", num(*p)),
            Self::Fr(f) => format!("{}fr", num(*f)),
            Self::Calc { px, percent } => LengthVal::Calc {
                px: *px,
                percent: *percent,
            }
            .css_text(),
            Self::Math(m) => m.css_text(),
            Self::FitContent(len) => format!("fit-content({})", len.css_text()),
            Self::MinMax(pair) => format!("minmax({}, {})", pair.0.css_text(), pair.1.css_text()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnicodeBidi {
    #[default]
    Normal,
    Embed,
    Isolate,
    BidiOverride,
    IsolateOverride,
    Plaintext,
}

impl UnicodeBidi {
    pub fn css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Embed => "embed",
            Self::Isolate => "isolate",
            Self::BidiOverride => "bidi-override",
            Self::IsolateOverride => "isolate-override",
            Self::Plaintext => "plaintext",
        }
    }

    pub fn is_override(self) -> bool {
        matches!(self, Self::BidiOverride | Self::IsolateOverride)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntrinsicSize {
    #[default]
    None,
    MinContent,
    MaxContent,
    FitContent,
    Content,
    Stretch,
    FitContentFn,
    StretchFn,
}

impl IntrinsicSize {
    pub fn is_intrinsic(self) -> bool {
        self != Self::None
    }

    pub fn css(self) -> Option<&'static str> {
        match self {
            Self::None | Self::FitContentFn | Self::StretchFn => None,
            Self::MinContent => Some("min-content"),
            Self::MaxContent => Some("max-content"),
            Self::FitContent => Some("fit-content"),
            Self::Content => Some("content"),
            Self::Stretch => Some("stretch"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SizingFunctions {
    pub width: Option<LengthVal>,
    pub min_width: Option<LengthVal>,
    pub max_width: Option<LengthVal>,
    pub height: Option<LengthVal>,
    pub min_height: Option<LengthVal>,
    pub max_height: Option<LengthVal>,
    pub flex_basis: Option<LengthVal>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BgPos {
    Ratio(f32),
    Px(f32),
    Calc { px: f32, ratio: f32 },
}

impl Default for BgPos {
    fn default() -> Self {
        BgPos::Ratio(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BgDim {
    Auto,
    Px(f32),
    Percent(f32),
    Calc { px: f32, percent: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BgSize {
    #[default]
    Auto,
    Cover,
    Contain,
    Dims(BgDim, BgDim),
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundLayerImage {
    Url(String),
    Gradient(Gradient),
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundLayer {
    pub image: BackgroundLayerImage,
    pub pos_x: BgPos,
    pub pos_y: BgPos,
    pub size: BgSize,
    pub pattern: BgPattern,
    pub fixed: bool,
}

impl Default for BackgroundLayer {
    fn default() -> Self {
        Self {
            image: BackgroundLayerImage::None,
            pos_x: BgPos::Ratio(0.0),
            pos_y: BgPos::Ratio(0.0),
            size: BgSize::Auto,
            pattern: BgPattern::default(),
            fixed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionedPseudo {
    pub content: String,
    pub top: Option<f32>,
    pub left: Option<f32>,
    pub background_color: CssColor,
    pub color: CssColor,
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    Inset {
        edges: [LengthVal; 4],
        round: [LengthVal; 4],
    },
    Circle {
        radius: LengthVal,
        cx: LengthVal,
        cy: LengthVal,
    },
    Polygon {
        evenodd: bool,
        points: Vec<(LengthVal, LengthVal)>,
    },
}

impl ClipPath {
    pub fn as_inset(&self) -> Option<[LengthVal; 4]> {
        match self {
            Self::Inset { edges, .. } => Some(edges.clone()),
            Self::Polygon { points: pts, .. }
                if !pts.is_empty()
                    && pts.iter().all(|(x, y)| {
                        matches!(x, LengthVal::Px(v) | LengthVal::Percent(v) if *v == 0.)
                            && matches!(y, LengthVal::Px(v) | LengthVal::Percent(v) if *v == 0.)
                    }) =>
            {
                Some([
                    LengthVal::Percent(50.0),
                    LengthVal::Percent(50.0),
                    LengthVal::Percent(50.0),
                    LengthVal::Percent(50.0),
                ])
            }
            _ => None,
        }
    }

    pub fn css_text(&self) -> String {
        fn fmt_len(v: &LengthVal) -> String {
            match v {
                LengthVal::Ch { .. } => v.css_text(),
                LengthVal::Px(n) => {
                    let r = (n * 1000.).round() / 1000.;
                    if r == 0. { "0px".into() } else { format!("{r}px") }
                }
                LengthVal::Percent(p) => {
                    let r = (p * 1000.).round() / 1000.;
                    if r == 0. { "0%".into() } else { format!("{r}%") }
                }
                LengthVal::Calc { px, percent } => format!("calc({percent}% + {px}px)"),
                LengthVal::Math(m) => m.css_text(),
                LengthVal::Auto => "closest-side".into(),
                LengthVal::None => "farthest-side".into(),
            }
        }
        match self {
            Self::Inset { edges, round } => {
                let base = format!(
                    "{} {} {} {}",
                    fmt_len(&edges[0]),
                    fmt_len(&edges[1]),
                    fmt_len(&edges[2]),
                    fmt_len(&edges[3])
                );
                let has_round = round.iter().any(|r| !matches!(r, LengthVal::Px(v) | LengthVal::Percent(v) if *v <= 0.));
                if has_round {
                    format!(
                        "inset({base} round {} {} {} {})",
                        fmt_len(&round[0]),
                        fmt_len(&round[1]),
                        fmt_len(&round[2]),
                        fmt_len(&round[3]),
                    )
                } else {
                    format!("inset({base})")
                }
            }
            Self::Circle { radius, cx, cy } => {
                format!("circle({} at {} {})", fmt_len(radius), fmt_len(cx), fmt_len(cy))
            }
            Self::Polygon { evenodd, points } => {
                let list = points
                    .iter()
                    .map(|(x, y)| format!("{} {}", fmt_len(x), fmt_len(y)))
                    .collect::<Vec<_>>()
                    .join(", ");
                if *evenodd {
                    format!("polygon(evenodd, {list})")
                } else {
                    format!("polygon({list})")
                }
            }
        }
    }
}

/// Inherited vector paint. currentColor is resolved on the painted shape,
/// after the entire cascade (including its own color declaration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SvgPaint {
    #[default]
    Unspecified,
    CurrentColor,
    Color(CssColor),
}
impl SvgPaint {
    pub fn rgba(self, color: CssColor) -> Option<[u8;4]> {
        match self {
            Self::Unspecified => None,
            Self::CurrentColor => Some(color.to_rgba_array()),
            Self::Color(c) => Some(c.to_rgba_array()),
        }
    }
}

/// A style snapshot is shared by the cascade cache, layout, text runs and
/// CSSOM View. Local used-value adjustments, generated content and sampled
/// animations must not mutate other snapshots. This handle never crosses
/// document threads.
#[derive(Debug, Clone, Default)]
pub struct ComputedStyle(std::sync::Arc<StyleData>);
impl PartialEq for ComputedStyle {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}
impl ComputedStyle {
    /// True when both handles share the same cascade snapshot: unchanged
    /// entries keep their Arc across passes, so this is an exact O(1)
    /// "computed style did not change" test (recomputed equal values have
    /// distinct Arcs and report `false` — conservative for reuse checks).
    pub fn same_data(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl std::ops::Deref for ComputedStyle {
    type Target = StyleData;
    fn deref(&self) -> &Self::Target { &self.0 }
}
impl std::ops::DerefMut for ComputedStyle {
    fn deref_mut(&mut self) -> &mut Self::Target { std::sync::Arc::make_mut(&mut self.0) }
}

/// Bitmask of `::first-line`-relevant text properties explicitly specified
/// (non-`inherit`/non-`unset`) on an element or pseudo-element.
pub mod text_prop_bits {
    pub const COLOR: u16 = 1 << 0;
    pub const FONT_WEIGHT: u16 = 1 << 1;
    pub const FONT_STYLE: u16 = 1 << 2;
    pub const FONT_SIZE: u16 = 1 << 3;
    pub const LINE_HEIGHT: u16 = 1 << 4;
    pub const FONT_FAMILY: u16 = 1 << 5;
    pub const LETTER_SPACING: u16 = 1 << 6;
    pub const TEXT_TRANSFORM: u16 = 1 << 7;
    pub const VISIBILITY: u16 = 1 << 8;
    pub const TEXT_DECORATION: u16 = 1 << 9;
    pub const ALL_FIRST_LINE: u16 = COLOR
        | FONT_WEIGHT
        | FONT_STYLE
        | FONT_SIZE
        | LINE_HEIGHT
        | FONT_FAMILY
        | LETTER_SPACING
        | TEXT_TRANSFORM
        | VISIBILITY
        | TEXT_DECORATION;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressWebkitStyles {
    pub bar: Option<Box<ComputedStyle>>,
    pub value: Option<Box<ComputedStyle>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeterWebkitStyles {
    pub bar: Option<Box<ComputedStyle>>,
    pub optimum_value: Option<Box<ComputedStyle>>,
    pub suboptimum_value: Option<Box<ComputedStyle>>,
    pub even_less_good_value: Option<Box<ComputedStyle>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleData {
    pub display: Display,
    /// True if the element's outer display was inline-level before blockification
    /// (used by layout for hypothetical static position of abspos elements).
    pub original_display_inline: bool,
    /// Bitmask (`text_prop_bits::*`) of text properties explicitly declared on this element.
    pub own_text_props: u16,
    pub reading_flow: ReadingFlow,
    pub reading_order: i32,
    pub box_sizing: BoxSizing,
    pub position: Position,
    pub top: LengthVal,
    pub right: LengthVal,
    pub bottom: LengthVal,
    pub left: LengthVal,
    pub z_index: i32,
    pub has_z_index: bool,
    pub transforms: crate::transform::Transforms,
    pub motion: Option<std::sync::Arc<crate::motion::Declarations>>,
    /// `view-transition-name` (`None` = none; `Some("auto")` resolves from id).
    pub view_transition_name: Option<String>,
    /// Space-separated `view-transition-class` identifiers.
    pub view_transition_class: Vec<String>,
    /// Named scroll/view timelines declared on this scroll container.
    pub scroll_timeline_name: Option<String>,
    pub scroll_timeline_axis: crate::timeline::TimelineAxis,
    pub view_timeline_name: Option<String>,
    pub view_timeline_axis: crate::timeline::TimelineAxis,
    pub view_timeline_inset: crate::timeline::ViewTimelineInset,
    pub isolate: bool,
    pub has_backdrop_filter: bool,
    pub has_clip_path: bool,
    pub clip_rect: Option<Box<[LengthVal; 4]>>,
    pub clip_inset: Option<Box<[LengthVal; 4]>>,
    pub clip_path: Option<Box<ClipPath>>,
    pub mix_blend_mode_non_normal: bool,
    pub has_perspective: bool,
    pub preserve_3d: bool,
    pub contain_layout: bool,
    pub contain_paint: bool,
    pub will_change_stacking: bool,
    pub will_change_containing_block: bool,
    pub float: FloatMode,
    pub clear: ClearMode,

    pub width: LengthVal,
    pub min_width: LengthVal,
    pub max_width: LengthVal,
    pub height: LengthVal,
    pub min_height: LengthVal,
    pub max_height: LengthVal,

    pub margin_top: LengthVal,
    pub margin_right: LengthVal,
    pub margin_bottom: LengthVal,
    pub margin_left: LengthVal,

    pub padding_top: LengthVal,
    pub padding_right: LengthVal,
    pub padding_bottom: LengthVal,
    pub padding_left: LengthVal,

    pub border_top_width: f32,
    pub border_right_width: f32,
    pub border_bottom_width: f32,
    pub border_left_width: f32,
    pub raw_border_width: [f32; 4],
    pub border_styles: [BorderStyle; 4],
    pub border_current_color: [bool; 4],
    pub border_top_color: CssColor,
    pub border_right_color: CssColor,
    pub border_bottom_color: CssColor,
    pub border_left_color: CssColor,
    pub border_radius: [f32; 4],
    pub border_radius_len: [LengthVal; 4],

    pub background_color: CssColor,
    pub background_authored: bool,
    pub background_gradient: Option<std::sync::Arc<[Gradient]>>,
    pub background_image_url: Option<String>,
    pub background_layers: Vec<BackgroundLayer>,
    pub background_pattern: BgPattern,
    pub background_fixed: bool,
    pub background_size: BgSize,
    pub background_pos_x: BgPos,
    pub background_pos_y: BgPos,
    pub has_mask_image: bool,
    pub mask_image_url: Option<String>,
    pub mask_gradients: Option<std::sync::Arc<[Gradient]>>,
    pub content_url: Option<String>,
    pub appearance_none: bool,
    pub accent_color: Option<CssColor>,
    pub box_shadows: Vec<BoxShadow>,
    pub text_shadow: Option<(f32, f32, CssColor)>,
    pub vertical_align: VerticalAlign,

    pub color: CssColor,
    /// True when this element's winning `color` (or `all`) declaration resolves
    /// independently of the inherited color, so it cannot take the
    /// inherited-color fast path in the custom-property delta cascade.
    pub own_color: bool,
    /// True when the winning `color`/`all` declaration is `revert`/
    /// `revert-layer` (or an unresolved inline override): the result may or may
    /// not depend on the inherited color, so the delta must recompute.
    pub color_ambiguous: bool,
    /// True when a declaration explicitly inherits a non-inherited property
    /// (`background-color: inherit`, `background: inherit`, `all: inherit`).
    /// Such a value tracks the parent's non-inherited computed style, so the
    /// delta must recompute when its parent's style changes even if every
    /// inherited property is unchanged.
    pub(crate) parent_dependent: bool,
    pub fill: SvgPaint,
    pub stroke: SvgPaint,
    pub vector: Option<std::sync::Arc<VectorStyle>>,
    pub opacity: f32,
    pub filters: Option<crate::effects::Filters>,
    pub backdrop_filters: Option<crate::effects::Filters>,
    pub visibility_hidden: bool,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub overflow_hidden: bool,
    pub scroll_snap_type: ScrollSnapType,
    pub scroll_snap_align_block: ScrollSnapAlign,
    pub scroll_snap_align_inline: ScrollSnapAlign,
    pub scroll_snap_stop_always: bool,
    pub scroll_padding_top: LengthVal,
    pub scroll_padding_right: LengthVal,
    pub scroll_padding_bottom: LengthVal,
    pub scroll_padding_left: LengthVal,
    pub scroll_margin_top: f32,
    pub scroll_margin_right: f32,
    pub scroll_margin_bottom: f32,
    pub scroll_margin_left: f32,
    pub overscroll_behavior_x: OverscrollBehavior,
    pub overscroll_behavior_y: OverscrollBehavior,
    pub line_clamp: Option<usize>,
    pub text_overflow_ellipsis: bool,
    pub overflow_y_scrollable: bool,
    pub scrollbar_width: ScrollbarWidth,
    pub scrollbar_color: Option<(CssColor, CssColor)>,
    pub scrollbar_gutter: ScrollbarGutter,
    pub webkit_scrollbar: WebkitScrollbarStyle,

    pub font_family: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_features: crate::FontFeatures,
    pub italic: bool,
    pub line_height: f32,
    leading: FontLineHeight,
    pub letter_spacing: f32,
    pub text_align: TextAlign,
    pub direction_rtl: bool,
    pub unicode_bidi: UnicodeBidi,
    pub underline: bool,
    pub(crate) explicit_decoration_inherit: bool,
    pub line_through: bool,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub text_wrap_balance: bool,
    pub word_break: WordBreak,
    pub overflow_wrap: OverflowWrap,
    pub hyphens: Hyphens,
    pub line_break: LineBreak,
    pub writing_mode: WritingMode,
    pub text_orientation: TextOrientation,

    pub container_type: crate::ContainerType,
    pub container_name: String,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: JustifyContent,
    pub align_content: JustifyContent,
    pub align_items: AlignItems,
    pub justify_items: AlignItems,
    pub justify_self: Option<AlignItems>,
    pub align_self: Option<AlignItems>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LengthVal,
    pub order: i32,
    pub row_gap: f32,
    pub column_gap: f32,
    pub row_gap_normal: bool,
    pub column_gap_normal: bool,
    pub multicol: MultiColumn,

    pub grid_template_columns: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_col_line_names: Vec<Vec<String>>,
    pub grid_row_line_names: Vec<Vec<String>>,
    pub grid_auto_fit_min: Option<f32>,
    pub grid_auto_flow_column: bool,
    pub grid_auto_flow_dense: bool,
    pub grid_auto_columns: Vec<GridTrack>,
    pub grid_auto_rows: Vec<GridTrack>,
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_column: GridPlacement,
    pub grid_row: GridPlacement,
    pub dark_color_scheme: bool,
    pub color_scheme: ColorScheme,

    pub list_style_type: ListStyleType,
    pub border_collapse: bool,
    pub border_spacing: f32,
    pub border_spacing_y: f32,
    pub table_fixed: bool,
    pub caption_bottom: bool,
    pub cell_align: CellAlign,

    pub placeholder: Option<Box<ComputedStyle>>,
    pub before_content: Option<String>,
    pub after_content: Option<String>,
    pub before_out_of_flow: bool,
    pub after_out_of_flow: bool,
    pub after_positioned: Option<Box<PositionedPseudo>>,
    pub before_block: Option<Box<ComputedStyle>>,
    pub after_block: Option<Box<ComputedStyle>>,
    pub progress_webkit: Option<Box<ProgressWebkitStyles>>,
    pub meter_webkit: Option<Box<MeterWebkitStyles>>,
    pub first_letter: Option<Box<ComputedStyle>>,
    pub first_line: Option<Box<ComputedStyle>>,
    pub cursor_pointer: bool,
    pub cursor: String,
    pub outline_none: bool,
    pub outline_visible: bool,
    pub outline_width: f32,
    pub outline_offset: f32,
    pub outline_color: Option<CssColor>,
    pub pointer_events_none: bool,
    pub pointer_events: Option<PointerEvents>,
    pub background_clip_text: bool,
    pub aspect_ratio: Option<f32>,
    pub width_intrinsic: IntrinsicSize,
    pub min_width_intrinsic: IntrinsicSize,
    pub max_width_intrinsic: IntrinsicSize,
    pub height_intrinsic: IntrinsicSize,
    pub min_height_intrinsic: IntrinsicSize,
    pub max_height_intrinsic: IntrinsicSize,
    pub flex_basis_intrinsic: IntrinsicSize,
    pub sizing_fns: Option<Box<SizingFunctions>>,
    pub object_fit: ObjectFit,
    pub object_position: [LengthVal;2],
    pub custom_props: crate::variables::CustomProperties,
    /// Hash fingerprints of custom properties consulted by this element's
    /// own declarations (including pseudo-elements and custom property
    /// definitions). Used to invalidate only variable-dependent subtrees.
    pub var_deps: Option<Box<[u64]>>,
}

impl Default for StyleData {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            original_display_inline: false,
            own_text_props: 0,
            reading_flow: ReadingFlow::Normal,
            reading_order: 0,
            box_sizing: BoxSizing::ContentBox,
            position: Position::Static,
            top: LengthVal::Auto,
            right: LengthVal::Auto,
            bottom: LengthVal::Auto,
            left: LengthVal::Auto,
            z_index: 0,
            has_z_index: false,
            transforms: Default::default(),
            motion: None,
            view_transition_name: None,
            view_transition_class: Vec::new(),
            scroll_timeline_name: None,
            scroll_timeline_axis: crate::timeline::TimelineAxis::Block,
            view_timeline_name: None,
            view_timeline_axis: crate::timeline::TimelineAxis::Block,
            view_timeline_inset: crate::timeline::ViewTimelineInset::default(),
            isolate: false,
            has_backdrop_filter: false,
            has_clip_path: false,
            clip_rect: None,
            clip_inset: None,
            clip_path: None,
            mix_blend_mode_non_normal: false,
            has_perspective: false,
            preserve_3d: false,
            contain_layout: false,
            contain_paint: false,
            will_change_stacking: false,
            will_change_containing_block: false,
            float: FloatMode::None,
            clear: ClearMode::None,

            width: LengthVal::Auto,
            min_width: LengthVal::Auto,
            max_width: LengthVal::None,
            height: LengthVal::Auto,
            min_height: LengthVal::Auto,
            max_height: LengthVal::None,

            margin_top: LengthVal::zero(),
            margin_right: LengthVal::zero(),
            margin_bottom: LengthVal::zero(),
            margin_left: LengthVal::zero(),

            padding_top: LengthVal::zero(),
            padding_right: LengthVal::zero(),
            padding_bottom: LengthVal::zero(),
            padding_left: LengthVal::zero(),

            border_top_width: 0.0,
            border_right_width: 0.0,
            border_bottom_width: 0.0,
            border_left_width: 0.0,
            raw_border_width: [3.0; 4],
            border_styles: [BorderStyle::None; 4],
            border_top_color: CssColor::BLACK,
            border_current_color: [true; 4],
            border_right_color: CssColor::BLACK,
            border_bottom_color: CssColor::BLACK,
            border_left_color: CssColor::BLACK,
            border_radius: [0.0; 4],
            border_radius_len: [
                LengthVal::Px(0.0),
                LengthVal::Px(0.0),
                LengthVal::Px(0.0),
                LengthVal::Px(0.0),
            ],

            background_color: CssColor::TRANSPARENT,
            background_authored: false,
            background_gradient: None,
            background_image_url: None,
            background_layers: Vec::new(),
            background_pattern: BgPattern::default(),
            background_fixed: false,
            background_size: BgSize::Auto,
            background_pos_x: BgPos::Ratio(0.0),
            background_pos_y: BgPos::Ratio(0.0),
            has_mask_image: false,
            mask_image_url: None,
            mask_gradients: None,
            content_url: None,
            appearance_none: false,
            accent_color: None,
            box_shadows: Vec::new(),
            text_shadow: None,
            vertical_align: VerticalAlign::Baseline,

            color: CssColor::rgb(24, 24, 27),
            own_color: false,
            color_ambiguous: false,
            fill: SvgPaint::Unspecified,
            stroke: SvgPaint::Unspecified,
            vector: None,
            opacity: 1.0,
            filters: None,
            backdrop_filters: None,
            visibility_hidden: false,
            overflow_x:Overflow::Visible,
            overflow_y:Overflow::Visible,
            overflow_hidden: false,
            scroll_snap_type: ScrollSnapType::NONE,
            scroll_snap_align_block: ScrollSnapAlign::None,
            scroll_snap_align_inline: ScrollSnapAlign::None,
            scroll_snap_stop_always: false,
            scroll_padding_top: LengthVal::Auto,
            scroll_padding_right: LengthVal::Auto,
            scroll_padding_bottom: LengthVal::Auto,
            scroll_padding_left: LengthVal::Auto,
            scroll_margin_top: 0.0,
            scroll_margin_right: 0.0,
            scroll_margin_bottom: 0.0,
            scroll_margin_left: 0.0,
            overscroll_behavior_x: OverscrollBehavior::Auto,
            overscroll_behavior_y: OverscrollBehavior::Auto,
            line_clamp: None,
            text_overflow_ellipsis: false,
            overflow_y_scrollable: false,
            scrollbar_width: ScrollbarWidth::Auto,
            scrollbar_color: None,
            scrollbar_gutter: ScrollbarGutter::Auto,
            webkit_scrollbar: WebkitScrollbarStyle::default(),

            font_family: String::from("Segoe UI"),
            font_size: 16.0,
            font_weight: 400,
            font_features: Default::default(),
            italic: false,
            line_height: 19.2,
            leading: FontLineHeight::Normal,
            letter_spacing: 0.0,
            text_align: TextAlign::Start,
            direction_rtl: false,
            unicode_bidi: UnicodeBidi::Normal,
            underline: false,
            explicit_decoration_inherit: false,
            line_through: false,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,
            text_wrap_balance: false,
            word_break: WordBreak::Normal,
            overflow_wrap: OverflowWrap::Normal,
            hyphens: Hyphens::Manual,
            line_break: LineBreak::Auto,
            writing_mode: WritingMode::HorizontalTb,
            text_orientation: TextOrientation::Mixed,

            container_type: crate::ContainerType::Normal,
            container_name: String::new(),
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            justify_content: JustifyContent::Normal,
            align_content: JustifyContent::Normal,
            align_items: AlignItems::Stretch,
            justify_items: AlignItems::Stretch,
            justify_self: None,
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LengthVal::Auto,
            order: 0,
            row_gap: 0.0,
            column_gap: 0.0,
            row_gap_normal: true,
            column_gap_normal: true,
            multicol: MultiColumn::default(),

            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_col_line_names: Vec::new(),
            grid_row_line_names: Vec::new(),
            grid_auto_fit_min: None,
            grid_auto_flow_column: false,
            grid_auto_flow_dense: false,
            grid_auto_columns: Vec::new(),
            grid_auto_rows: Vec::new(),
            grid_template_areas: Vec::new(),
            grid_column: GridPlacement::default(),
            grid_row: GridPlacement::default(),
            dark_color_scheme: false,
            color_scheme: ColorScheme::Normal,

            list_style_type: ListStyleType::Disc,
            border_collapse: false,
            border_spacing: 0.0,
            border_spacing_y: 0.0,
            table_fixed: false,
            caption_bottom: false,
            cell_align: CellAlign::Baseline,

            placeholder: None,
            before_content: None,
            after_content: None,
            before_out_of_flow: false,
            after_out_of_flow: false,
            after_positioned: None,
            before_block: None,
            after_block: None,
            progress_webkit: None,
            meter_webkit: None,
            first_letter: None,
            first_line: None,
            cursor_pointer: false,
            cursor: String::from("auto"),
            outline_none: false,
            outline_visible: false,
            outline_width: 3.,
            outline_offset: 0.,
            outline_color: None,
            pointer_events_none: false,
            pointer_events: None,
            background_clip_text: false,
            aspect_ratio: None,
            width_intrinsic: IntrinsicSize::None,
            min_width_intrinsic: IntrinsicSize::None,
            max_width_intrinsic: IntrinsicSize::None,
            height_intrinsic: IntrinsicSize::None,
            min_height_intrinsic: IntrinsicSize::None,
            max_height_intrinsic: IntrinsicSize::None,
            flex_basis_intrinsic: IntrinsicSize::None,
            sizing_fns: None,
            object_fit: ObjectFit::Fill,
            object_position: [LengthVal::Percent(50.),LengthVal::Percent(50.)],
            custom_props: Default::default(),
            parent_dependent: false,
            var_deps: None,
        }
    }
}

impl StyleData {
    /// Horizontal and vertical indicators. Hiding them never changes scroll ranges.
    pub fn scrollbar_axes(&self) -> (bool, bool) {
        let (hide_x, hide_y) = match self.scrollbar_width {
            ScrollbarWidth::None => return (false, false),
            ScrollbarWidth::Thin => (false, false),
            ScrollbarWidth::Auto => (
                self.webkit_scrollbar.hide_x,
                self.webkit_scrollbar.hide_y,
            ),
        };
        (
            !hide_x && matches!(self.overflow_x, Overflow::Auto | Overflow::Scroll),
            !hide_y && self.overflow_y_scrollable,
        )
    }

    /// Whether `scroll-snap-type` applies on physical axis `0 = x`, `1 = y`.
    pub fn scroll_snap_enabled_on_axis(&self, axis: usize) -> bool {
        let vertical = self.writing_mode.is_vertical();
        match self.scroll_snap_type.axis {
            ScrollSnapAxis::None => false,
            ScrollSnapAxis::X => axis == 0,
            ScrollSnapAxis::Y => axis == 1,
            ScrollSnapAxis::Both => true,
            ScrollSnapAxis::Block => axis == usize::from(!vertical),
            ScrollSnapAxis::Inline => axis == usize::from(vertical),
        }
    }

    /// `scroll-snap-align` for physical axis `0 = x`, `1 = y`.
    pub fn scroll_snap_align_on_axis(&self, axis: usize) -> ScrollSnapAlign {
        let vertical = self.writing_mode.is_vertical();
        if (axis == 0) ^ vertical {
            self.scroll_snap_align_inline
        } else {
            self.scroll_snap_align_block
        }
    }

    /// Physical overscroll behavior for axis `0 = x`, `1 = y`.
    pub fn overscroll_behavior_on_axis(&self, axis: usize) -> OverscrollBehavior {
        if axis == 0 {
            self.overscroll_behavior_x
        } else {
            self.overscroll_behavior_y
        }
    }

    /// Whether the legacy `::-webkit-scrollbar*` or `scrollbar-gutter`
    /// properties ask for a classic, space-reserving scrollbar.
    pub fn classic_scrollbar_active(&self) -> bool {
        self.scrollbar_width != ScrollbarWidth::None
            && (self.scrollbar_gutter != ScrollbarGutter::Auto
                || self.webkit_scrollbar.width.is_some_and(|w| w > 0.)
                || self.webkit_scrollbar.height.is_some_and(|h| h > 0.))
    }

    /// Classic scrollbar thickness in CSS pixels (Chrome 159 on Windows:
    /// 15 px for `auto`, 10 px for `thin`, overridden by an explicit
    /// `::-webkit-scrollbar { width/height }`).
    pub fn classic_scrollbar_thickness(&self, horizontal: bool) -> f32 {
        let explicit = if horizontal {
            self.webkit_scrollbar.height
        } else {
            self.webkit_scrollbar.width
        };
        explicit.unwrap_or(if self.scrollbar_width == ScrollbarWidth::Thin {
            10.
        } else {
            15.
        })
    }

    /// Layout reserves classic scrollbar gutters inside the border box on
    /// these edges: `(left, top, right, bottom)` in CSS pixels.
    pub fn scrollbar_gutter_insets(&self) -> (f32, f32, f32, f32) {
        if !self.classic_scrollbar_active() {
            return (0., 0., 0., 0.);
        }
        let gutter = self.scrollbar_gutter != ScrollbarGutter::Auto;
        let scroll_container = matches!(
            self.overflow_y,
            Overflow::Auto | Overflow::Scroll | Overflow::Hidden
        ) || matches!(
            self.overflow_x,
            Overflow::Auto | Overflow::Scroll | Overflow::Hidden
        );
        let v_reserve = if gutter {
            scroll_container
        } else {
            matches!(self.overflow_y, Overflow::Scroll)
        };
        let mut left = 0.;
        let mut right = 0.;
        let mut bottom = 0.;
        if v_reserve {
            let t = self.classic_scrollbar_thickness(false);
            if self.scrollbar_gutter == ScrollbarGutter::BothEdges {
                left = t;
                right = t;
            } else if self.direction_rtl {
                left = t;
            } else {
                right = t;
            }
        }
        if matches!(self.overflow_x, Overflow::Scroll) {
            bottom = self.classic_scrollbar_thickness(true);
        }
        (left, 0., right, bottom)
    }

    /// Resolved `(thumb, track)` scrollbar colors (RGBA). Standard
    /// `scrollbar-color` overrides `::-webkit-scrollbar*` colors; otherwise
    /// the defaults follow the element's effective `color-scheme`.
    pub fn scrollbar_colors(&self) -> ([u8; 4], [u8; 4]) {
        let (mut thumb, mut track) = if self.dark_color_scheme {
            ([159, 159, 159, 255], [44, 44, 44, 255])
        } else {
            ([139, 139, 139, 255], [252, 252, 252, 255])
        };
        if let Some((t, tr)) = self.scrollbar_color {
            thumb = t.to_rgba_array();
            track = tr.to_rgba_array();
        } else {
            if let Some(c) = self.webkit_scrollbar.thumb_color {
                thumb = c.to_rgba_array();
            }
            if let Some(c) = self.webkit_scrollbar.track_color {
                track = c.to_rgba_array();
            }
        }
        (thumb, track)
    }

    pub fn scrollbar_corner_color(&self) -> [u8; 4] {
        if let Some(c) = self.webkit_scrollbar.corner_color {
            c.to_rgba_array()
        } else {
            self.scrollbar_colors().1
        }
    }

    pub fn has_own_fixed_background(&self) -> bool {
        self.background_fixed || self.background_layers.iter().any(|layer| layer.fixed)
    }

    pub fn has_fixed_background(&self) -> bool {
        let mut has = self.has_own_fixed_background()
            || [&self.before_block, &self.after_block]
                .into_iter()
                .any(|p| p.as_deref().is_some_and(|p| p.has_own_fixed_background()));
        if let Some(p) = self.progress_webkit.as_deref() {
            has |= [p.bar.as_deref(), p.value.as_deref()]
                .into_iter()
                .flatten()
                .any(|p| p.has_own_fixed_background());
        }
        if let Some(m) = self.meter_webkit.as_deref() {
            has |= [
                m.bar.as_deref(),
                m.optimum_value.as_deref(),
                m.suboptimum_value.as_deref(),
                m.even_less_good_value.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|p| p.has_own_fixed_background());
        }
        has
    }

    /// Returns all background image URLs referenced by this element (single-layer or multi-layer).
    pub fn background_image_urls(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if !self.background_layers.is_empty() {
            for layer in &self.background_layers {
                if let BackgroundLayerImage::Url(ref u) = layer.image {
                    out.push(u.as_str());
                }
            }
        } else if let Some(ref u) = self.background_image_url {
            out.push(u.as_str());
        }
        out
    }

    pub fn set_border_radius_corner(&mut self, index: usize, value: LengthVal) {
        self.border_radius[index] = radius_px_fallback(&value);
        self.border_radius_len[index] = value;
    }

    pub fn get_sizing_fn(&self, prop: &str) -> Option<&LengthVal> {
        let fns = self.sizing_fns.as_deref()?;
        match prop {
            "width" => fns.width.as_ref(),
            "min-width" => fns.min_width.as_ref(),
            "max-width" => fns.max_width.as_ref(),
            "height" => fns.height.as_ref(),
            "min-height" => fns.min_height.as_ref(),
            "max-height" => fns.max_height.as_ref(),
            "flex-basis" => fns.flex_basis.as_ref(),
            _ => None,
        }
    }

    pub fn set_sizing_fn(&mut self, prop: &str, val: Option<LengthVal>) {
        if val.is_none() && self.sizing_fns.is_none() {
            return;
        }
        let fns = self.sizing_fns.get_or_insert_with(Default::default);
        match prop {
            "width" => fns.width = val,
            "min-width" => fns.min_width = val,
            "max-width" => fns.max_width = val,
            "height" => fns.height = val,
            "min-height" => fns.min_height = val,
            "max-height" => fns.max_height = val,
            "flex-basis" => fns.flex_basis = val,
            _ => {}
        }
        if fns.width.is_none()
            && fns.min_width.is_none()
            && fns.max_width.is_none()
            && fns.height.is_none()
            && fns.min_height.is_none()
            && fns.max_height.is_none()
            && fns.flex_basis.is_none()
        {
            self.sizing_fns = None;
        }
    }

    pub fn format_sizing_prop(&self, prop: &str, len: &LengthVal, intr: IntrinsicSize) -> String {
        match intr {
            IntrinsicSize::FitContentFn => {
                if let Some(arg) = self.get_sizing_fn(prop) {
                    format!("fit-content({})", arg.css_text())
                } else {
                    "fit-content".to_owned()
                }
            }
            IntrinsicSize::StretchFn => {
                if let Some(arg) = self.get_sizing_fn(prop) {
                    format!("stretch({})", arg.css_text())
                } else {
                    "stretch".to_owned()
                }
            }
            other => {
                if let Some(kw) = other.css() {
                    kw.to_owned()
                } else {
                    len.css_text()
                }
            }
        }
    }

    pub fn set_border_radius(&mut self, values: [LengthVal; 4]) {
        for (i, v) in values.into_iter().enumerate() {
            self.set_border_radius_corner(i, v);
        }
    }

    pub fn has_border_radius(&self) -> bool {
        self.border_radius_len.iter().any(|r| match r {
            LengthVal::Px(v) | LengthVal::Percent(v) | LengthVal::Ch { fallback:v, .. } => *v > 0.0,
            LengthVal::Calc { px, percent } => *px > 0.0 || *percent > 0.0,
            LengthVal::Math(_) => true,
            LengthVal::Auto | LengthVal::None => false,
        })
    }

    pub fn resolved_border_radius(&self, width: f32, height: f32) -> [f32; 4] {
        let basis = width.min(height).max(0.0);
        [
            self.border_radius_len[0].resolve_or(basis, 0.0).max(0.0),
            self.border_radius_len[1].resolve_or(basis, 0.0).max(0.0),
            self.border_radius_len[2].resolve_or(basis, 0.0).max(0.0),
            self.border_radius_len[3].resolve_or(basis, 0.0).max(0.0),
        ]
    }

    /// Compact bitmask of non-layout stacking-context / containing-block flags
    /// for paint-only diff checks (`is_paint_only_change` / `update_paint_styles`).
    pub fn stacking_context_flags(&self) -> u16 {
        let mut bits = 0u16;
        if self.isolate { bits |= 1 << 0; }
        if self.has_mask_image { bits |= 1 << 1; }
        if self.has_backdrop_filter { bits |= 1 << 2; }
        if self.has_clip_path { bits |= 1 << 3; }
        if self.mix_blend_mode_non_normal { bits |= 1 << 4; }
        if self.has_perspective { bits |= 1 << 5; }
        if self.preserve_3d { bits |= 1 << 6; }
        if self.contain_layout { bits |= 1 << 7; }
        if self.contain_paint { bits |= 1 << 8; }
        if self.will_change_stacking { bits |= 1 << 9; }
        if self.will_change_containing_block { bits |= 1 << 10; }
        bits
    }

    /// Returns `true` when CSS properties on this element establish a containing
    /// block for ALL positioned descendants (including `position: fixed` and
    /// `position: absolute`), per CSS Transforms 2, Filter Effects 2, Containment 2,
    /// and Will Change 1. (Per W3C CSS Containment 3 / Chrome 158, `container-type:
    /// inline-size | size` applies size+style containment only, not layout containment.)
    pub fn establishes_containing_block(&self) -> bool {
        self.transforms.active()
            || self.filters.is_some()
            || self.has_backdrop_filter
            || self.has_perspective
            || self.preserve_3d
            || self.contain_layout
            || self.contain_paint
            || self.will_change_containing_block
    }

    /// True when this style (or one of its pseudo-element blocks) declares a
    /// CSS animation or transition that can actually run. Inert universal
    /// reduced-motion overrides report `false` without building `Spec` lists.
    pub fn has_active_motion(&self) -> bool {
        let active = |motion: &Option<std::sync::Arc<crate::motion::Declarations>>| {
            motion
                .as_deref()
                .is_some_and(crate::motion::Declarations::has_active_motion)
        };
        active(&self.motion)
            || [&self.before_block, &self.after_block, &self.first_letter, &self.first_line]
                .into_iter()
                .any(|p| p.as_deref().is_some_and(|p| active(&p.motion)))
    }

    /// Returns `true` when this element establishes a CSS stacking context per
    /// CSS 2.2 Appendix E and CSS3 Color/Transforms/Filters/Compositing/Masking/
    /// Containment/Will-Change specifications.
    pub fn creates_stacking_context(&self, is_flex_or_grid_item: bool) -> bool {
        let positioned = self.position != Position::Static;
        let has_z = self.has_z_index && (positioned || is_flex_or_grid_item);
        has_z
            || matches!(self.position, Position::Sticky | Position::Fixed)
            || self.opacity < 1.0
            || self.transforms.active()
            || self.filters.is_some()
            || self.isolate
            || self.has_mask_image
            || self.has_backdrop_filter
            || self.has_clip_path
            || self.mix_blend_mode_non_normal
            || self.has_perspective
            || self.preserve_3d
            || self.contain_layout
            || self.contain_paint
            || self.will_change_stacking
    }
}

impl ComputedStyle {
    /// Promotes a lightweight `after_positioned` text pseudo-element into a full
    /// `after_block` when scripted WAAPI animations target `::after`, avoiding
    /// double-rendering while exposing full animatable style properties.
    pub fn promote_after_positioned(&mut self) -> Option<&mut ComputedStyle> {
        if self.after_block.is_some() {
            return self.after_block.as_deref_mut();
        }
        let ap = self.after_positioned.take()?;
        let mut ast = ComputedStyle::inherit_from(self);
        ast.display = Display::Block;
        ast.position = Position::Absolute;
        if let Some(t) = ap.top {
            ast.top = LengthVal::Px(t);
        }
        if let Some(l) = ap.left {
            ast.left = LengthVal::Px(l);
        }
        ast.background_color = ap.background_color;
        ast.color = ap.color;
        ast.font_family = ap.font_family;
        ast.font_size = ap.font_size;
        ast.line_height = ap.line_height;
        if self.after_content.is_none() {
            self.after_content = Some(ap.content);
        }
        self.after_out_of_flow = true;
        self.after_block = Some(Box::new(ast));
        self.after_block.as_deref_mut()
    }

    pub fn has_normal_line_height(&self) -> bool {
        matches!(self.leading, FontLineHeight::Normal)
    }

    /// Returns the unitless `line-height` factor when `line-height` is a number.
    pub fn line_height_ratio(&self) -> Option<f32> {
        match self.leading {
            FontLineHeight::Ratio(n) => Some(n),
            _ => None,
        }
    }

    /// Copies the computed `line-height` specification (`leading` + resolved `line_height`)
    /// from `src`, scaling `line_height` by `self.font_size` for unitless ratios.
    pub fn copy_line_height_from(&mut self, src: &ComputedStyle) {
        self.leading = src.leading;
        self.line_height = match src.leading {
            FontLineHeight::Ratio(n) => self.font_size * n,
            FontLineHeight::Normal | FontLineHeight::Px(_) => src.line_height,
        };
    }

    // Numbers inherit as factors. Lengths, including percentages and em,
    // inherit as computed lengths. Font metrics replace only the fallback
    // for normal once the set of active web fonts has been selected.
    fn finish_line_height(&mut self) {
        self.line_height = match self.leading {
            FontLineHeight::Normal => self.font_size * 1.2,
            FontLineHeight::Ratio(n) => self.font_size * n,
            FontLineHeight::Px(n) => n,
        };
    }

    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self(std::sync::Arc::new(StyleData {
            color: parent.color,
            fill: parent.fill,
            stroke: parent.stroke,
            vector: parent.vector.clone(),
            visibility_hidden: parent.visibility_hidden,
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_features: parent.font_features,
            italic: parent.italic,
            line_height: parent.line_height,
            leading: parent.leading,
            letter_spacing: parent.letter_spacing,
            text_align: parent.text_align,
            direction_rtl: parent.direction_rtl,
            underline: parent.underline,
            line_through: parent.line_through,
            text_transform: parent.text_transform,
            white_space: parent.white_space,
            text_wrap_balance: parent.text_wrap_balance,
            word_break: parent.word_break,
            overflow_wrap: parent.overflow_wrap,
            hyphens: parent.hyphens,
            line_break: parent.line_break,
            writing_mode: parent.writing_mode,
            text_orientation: parent.text_orientation,
            list_style_type: parent.list_style_type,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            border_spacing_y: parent.border_spacing_y,
            caption_bottom: parent.caption_bottom,
            cursor_pointer: parent.cursor_pointer,
            cursor: parent.cursor.clone(),
            pointer_events_none: parent.pointer_events_none,
            pointer_events: parent.pointer_events,
            accent_color: parent.accent_color,
            dark_color_scheme: parent.dark_color_scheme,
            color_scheme: parent.color_scheme,
            scrollbar_color: parent.scrollbar_color,
            custom_props: parent.custom_props.clone(),
            ..StyleData::default()
        }))
    }
}

fn ua_stylesheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(USER_AGENT_CSS))
}

mod filter;
mod layers;
mod wide;
mod reuse;
mod parallel;
use filter::Filter;
pub use reuse::StyleCache;

#[derive(Clone)]
struct IndexedRule {
    filter: Filter,
    sheet: u32,
    rule: u32,
    selector: u32,
    source_order: u32,
    layer: u32,
}

#[derive(Default)]
struct RuleIndex {
    ua: Buckets,
    document: TreeRules,
    shadows: HashMap<NodeId, TreeRules>,
    relational: Vec<filter::Relation>,
    /// Valid `@property` registrations from the parsed stylesheets.
    registered: HashMap<String, ferrum_html::RegisteredProperty>,
}
#[derive(Default)]
struct TreeRules {
    local: Buckets,
    host: Vec<IndexedRule>,
    slots: Buckets,
    parts: Buckets,
}
#[derive(Default)]
struct Buckets {
    by_id: HashMap<String, Vec<IndexedRule>>,
    by_class: HashMap<String, Vec<IndexedRule>>,
    by_attr: HashMap<String, Vec<IndexedRule>>,
    by_tag: HashMap<String, Vec<IndexedRule>>,
    universal: Vec<IndexedRule>,
}

impl RuleIndex {
    fn build(sheets: &[&Stylesheet], viewport: MediaViewport) -> Self {
        let mut idx = Self::default();
        let mut order = 0u32;
        let mut media = HashMap::new();
        let layer_ranks = layers::ranks(sheets, viewport);
        for sheet in sheets {
            for rule in &sheet.property_rules {
                if let Some(cond) = &rule.media
                    && !*media
                        .entry(cond)
                        .or_insert_with(|| matches_media_query(cond, viewport))
                {
                    continue;
                }
                idx.registered.insert(
                    rule.name.clone(),
                    ferrum_html::RegisteredProperty {
                        name: rule.name.clone(),
                        syntax: rule.syntax.clone(),
                        inherits: rule.inherits,
                        initial_value: rule.initial_value.clone(),
                    },
                );
            }
        }
        for (s, sheet) in sheets.iter().enumerate() {
            for selector in sheet.scope_selectors() {
                filter::Relation::collect(selector, &mut idx.relational);
            }
            let tree = if let Some(scope) = sheet.scope {
                idx.shadows.entry(scope).or_default()
            } else { &mut idx.document };
            for (r, rule) in sheet.rules.iter().enumerate() {
                if let Some(cond) = &rule.media_condition
                    && !*media.entry(cond).or_insert_with(|| matches_media_query(cond, viewport)) {
                    continue;
                }
                for (i, sel) in rule.selectors.iter().enumerate() {
                    order += 1;
                    if sel.pseudo_element.is_some_and(PseudoElement::is_view_transition) {
                        continue;
                    }
                    let Some(last) = sel.parts.last() else {continue};
                    let item=IndexedRule {
                        filter: Filter::selector(sel),
                        sheet: s as u32, rule: r as u32, selector: i as u32,
                        source_order: order,
                        layer: rule.layer.map_or(u32::MAX, |id| layer_ranks[s][id]),
                    };
                    filter::Relation::collect(sel, &mut idx.relational);
                    if s == 0 {
                        idx.ua.insert(item,last);
                    } else if last.projects_slot(){
                        tree.slots.insert(item,last);
                    } else if last.projects_part(){
                        tree.parts.insert(item,last);
                    } else if last.selects_host(){
                        tree.host.push(item);
                    } else {
                        tree.local.insert(item,last);
                    }
                }
            }
        }
        idx
    }
    fn for_tree(&self, scope: Option<NodeId>) -> Option<&TreeRules> {
        if let Some(root)=scope {self.shadows.get(&root)} else {Some(&self.document)}
    }
}
impl Buckets {
    fn insert(&mut self, item: IndexedRule, part: &crate::selector::CompoundSelector) {
        let (bucket, key) = if let Some(id) = &part.id {
            (&mut self.by_id,id)
        } else if let Some(class) = part.classes.first() {
            (&mut self.by_class,class)
        } else if let Some(attr) = part.attrs.first()
            && !attr.name.bytes().any(|b|b.is_ascii_uppercase()) {
            (&mut self.by_attr,&attr.name)
        } else if let Some(tag) = &part.tag {
            (&mut self.by_tag,tag)
        } else {
            self.universal.push(item);
            return;
        };
        if let Some(values) = bucket.get_mut(key) {
            values.push(item);
        } else {
            bucket.insert(key.clone(),vec![item]);
        }
    }

    fn collect_candidates<'b>(
        &'b self,
        el: &ferrum_html::ElementData,
        out: &mut Vec<&'b IndexedRule>,
    ) {
        if let Some(id) = &el.id
            && let Some(bucket) = self.by_id.get(id.as_str())
        {
            out.extend(bucket.iter());
        }
        for cls in &el.classes {
            if let Some(bucket) = self.by_class.get(cls.as_str()) {
                out.extend(bucket.iter());
            }
        }
        if let Some(bucket) = self.by_tag.get(el.tag_name.as_str()) {
            out.extend(bucket.iter());
        }
        if !self.by_attr.is_empty() {
            for (name, _) in &el.attributes {
                let lower;
                let key = if name.bytes().any(|b|b.is_ascii_uppercase()) {
                    lower = name.to_ascii_lowercase();
                    lower.as_str()
                } else {name.as_str()};
                if let Some(bucket) = self.by_attr.get(key) {
                    out.extend(bucket.iter());
                }
            }
        }
        out.extend(self.universal.iter());
    }
}

#[derive(Clone)]
struct MatchedDecl<'a> {
    /// `(origin_rank, important_flag, inline_flag, layer, specificity, source_order, decl_idx)`
    key: (u8, u8, u8, u32, Specificity, u32, u16),
    /// Position before reversing encapsulation and layer order for !important.
    normal_layer: (u8, u32),
    decl: &'a Declaration,
    pseudo_el: Option<PseudoElement>,
}

/// Computes `ComputedStyle` for every element in `doc` using a hash-indexed rule table.
pub fn compute_styles(
    doc: &Document,
    author_sheets: &[Stylesheet],
    viewport: MediaViewport,
    interaction: &InteractionState,
) -> HashMap<NodeId, ComputedStyle> {
    compute_styles_from_root(doc, doc.root(), author_sheets, viewport, interaction)
}

pub fn compute_styles_from_root<'a>(
    doc: &Document,
    doc_root: NodeId,
    author_sheets: impl IntoIterator<Item=&'a Stylesheet>,
    viewport: MediaViewport,
    interaction: &InteractionState,
) -> HashMap<NodeId, ComputedStyle> {
    let sheets: Vec<_> = std::iter::once(ua_stylesheet()).chain(author_sheets).collect();
    let index = RuleIndex::build(&sheets, viewport);
    parallel::Pass {
        doc, sheets: &sheets, index: &index, viewport, interaction, sizes: &HashMap::new(),
    }.run(doc_root, None, parallel::lanes())
}

/// Computes `ComputedStyle` on demand for a single connected element along its
/// flat-tree ancestor chain (including elements inside `display: none` subtrees).
pub fn compute_element_style_from_root<'a>(
    doc: &Document,
    doc_root: NodeId,
    target: NodeId,
    author_sheets: impl IntoIterator<Item = &'a Stylesheet>,
    viewport: MediaViewport,
    interaction: &InteractionState,
) -> Option<ComputedStyle> {
    let sheets: Vec<_> = std::iter::once(ua_stylesheet()).chain(author_sheets).collect();
    let index = RuleIndex::build(&sheets, viewport);
    compute_element_style_with_index(
        doc,
        doc_root,
        target,
        &sheets,
        &index,
        viewport,
        interaction,
        &HashMap::new(),
        &HashMap::new(),
    )
}

/// Reapplies CSS Display 3 §2.7 box adjustments (root/flex/grid/float/abspos
/// blockification, ruby inlinification, math normalization, `original_display_inline`)
/// to `style` using `node`'s ancestors' current styles in `styles`.
pub fn adjust_box_style(
    doc: &Document,
    doc_root: NodeId,
    node: NodeId,
    viewport: MediaViewport,
    styles: &HashMap<NodeId, ComputedStyle>,
    style: &mut ComputedStyle,
) {
    let html_id = doc
        .element_children(doc_root)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("html"))
        .or_else(|| doc.element_children(doc_root).into_iter().next());
    let is_root_html = html_id == Some(node);
    let mut chain = Vec::with_capacity(16);
    let mut cur = flat_parent(doc, node);
    let mut steps = 0usize;
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            chain.push(id);
        }
        if html_id == Some(id) {
            break;
        }
        steps += 1;
        if steps > 512 {
            break;
        }
        cur = flat_parent(doc, id);
    }
    chain.reverse();
    let mut item = false;
    let mut inlinify = false;
    for anc in chain {
        if let Some(st) = styles.get(&anc) {
            item = matches!(
                st.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            ) || (item && st.display == Display::Contents);
            inlinify = st.display.is_ruby_container()
                || (inlinify && matches!(st.display, Display::Contents | Display::Inline));
        }
    }
    adjust_box(doc, node, is_root_html, item, inlinify, viewport, style);
}

/// Reapplies CSS Display 3 §2.7 box adjustments in-place on `styles[&node]`.
pub fn adjust_box_for_node(
    doc: &Document,
    doc_root: NodeId,
    node: NodeId,
    viewport: MediaViewport,
    styles: &mut HashMap<NodeId, ComputedStyle>,
) {
    let Some(mut style) = styles.get(&node).cloned() else {
        return;
    };
    adjust_box_style(doc, doc_root, node, viewport, styles, &mut style);
    styles.insert(node, style);
}

/// Materializes computed styles for flat-tree descendants of `subtree_root` whose
/// styles were skipped during the main cascade because `subtree_root` cascaded to
/// `display: none` while an active exit transition still keeps its box visible.
pub fn compute_subtree_styles<'a>(
    doc: &Document,
    doc_root: NodeId,
    subtree_root: NodeId,
    author_sheets: impl IntoIterator<Item = &'a Stylesheet>,
    viewport: MediaViewport,
    interaction: &InteractionState,
    styles: &mut HashMap<NodeId, ComputedStyle>,
) {
    let Some(root_style) = styles.get(&subtree_root).cloned() else {
        return;
    };
    if root_style.display == Display::None {
        return;
    }
    let Some(html_id) = doc
        .element_children(doc_root)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("html"))
        .or_else(|| doc.element_children(doc_root).into_iter().next())
    else {
        return;
    };
    let mut chain = Vec::with_capacity(16);
    let mut cur = Some(subtree_root);
    let mut steps = 0usize;
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            chain.push(id);
        }
        if id == html_id {
            break;
        }
        steps += 1;
        if steps > 512 {
            return;
        }
        cur = flat_parent(doc, id);
    }
    if chain.last().copied() != Some(html_id) {
        return;
    }
    chain.reverse();

    let sheets: Vec<_> = std::iter::once(ua_stylesheet()).chain(author_sheets).collect();
    let rule_index = RuleIndex::build(&sheets, viewport);
    let compat_mode = doc.compat_mode(doc_root, doc.doc_content_type(doc_root));
    let filter_tree = doc_root == doc.root() && !doc.has_shadow_trees();
    let empty_sizes = HashMap::new();
    let mut containers = crate::container::Context::new(&empty_sizes, viewport);
    let mut cand_buf = Vec::with_capacity(64);
    let mut root_font_size = styles
        .get(&html_id)
        .map_or(16.0, |s| s.font_size.max(1.0));
    let mut anc_filter = Filter::default();
    let mut item = false;
    let mut inlinify = false;
    for &anc in &chain {
        if filter_tree && let Some(el) = doc.as_element(anc) {
            anc_filter = Filter::element(anc_filter, el);
        } else {
            anc_filter = Filter::unrestricted();
        }
        if let Some(st) = styles.get(&anc) {
            item = matches!(
                st.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            ) || (item && st.display == Display::Contents);
            inlinify = st.display.is_ruby_container()
                || (inlinify && matches!(st.display, Display::Contents | Display::Inline));
            containers.enter(anc, st);
        }
    }

    let base_depth = chain.len();
    let mut svg_paths = HashSet::new();
    let mut pending: Vec<(NodeId, NodeId, usize, bool, bool, Filter, bool)> = doc
        .flat_elements(subtree_root)
        .into_iter()
        .rev()
        .map(|child| (child, subtree_root, base_depth, item, inlinify, anc_filter, false))
        .collect();
    while let Some((node, parent, depth, is_item, is_inlinify, ancestor_filter, hidden)) =
        pending.pop()
    {
        let filter = if filter_tree && let Some(el) = doc.as_element(node) {
            Filter::element(ancestor_filter, el)
        } else {
            Filter::unrestricted()
        };
        containers.truncate(depth);
        let inherited = styles.get(&parent).cloned().unwrap_or_default();
        let mut style = compute_node(
            doc,
            node,
            &inherited,
            &mut root_font_size,
            node == html_id,
            &rule_index,
            viewport,
            interaction,
            filter,
            &mut cand_buf,
            &sheets,
            &containers,
            compat_mode,
        );
        adjust_box(doc, node, node == html_id, is_item, is_inlinify, viewport, &mut style);
        let next_items = matches!(
            style.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        ) || (is_item && style.display == Display::Contents);
        let next_inlinify = style.display.is_ruby_container()
            || (is_inlinify && matches!(style.display, Display::Contents | Display::Inline));
        let hides = style.display == Display::None;
        containers.enter(node, &style);
        styles.insert(node, style);
        if depth < 512 {
            let descend_hidden_svg = if hides && !hidden {
                mark_svg_paths(doc, node, &mut svg_paths)
            } else {
                hidden && !svg_paths.is_empty()
            };
            let inside = hidden || hides;
            if !inside {
                pending.extend(doc.flat_elements(node).into_iter().rev().map(|child| {
                    (child, node, depth + 1, next_items, next_inlinify, filter, false)
                }));
            } else if descend_hidden_svg {
                pending.extend(
                    doc.flat_elements(node)
                        .into_iter()
                        .rev()
                        .filter(|child| svg_paths.contains(child))
                        .map(|child| {
                            (child, node, depth + 1, next_items, next_inlinify, filter, true)
                        }),
                );
            }
        }
    }
}

fn flat_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_trees() {
        return doc.nodes.get(node.0).and_then(|n| n.parent);
    }
    if let Some(slot) = doc.assigned_slot(node) {
        return Some(slot);
    }
    let parent = doc.nodes.get(node.0).and_then(|n| n.parent)?;
    if doc.shadow_root(parent).is_some() {
        return None;
    }
    if doc.is_slot(parent) && !doc.assigned_nodes(parent).is_empty() {
        return None;
    }
    if let Some(shadow) = doc.shadow(parent) {
        return Some(shadow.host);
    }
    Some(parent)
}

#[allow(clippy::too_many_arguments)]
fn compute_element_style_with_index(
    doc: &Document,
    doc_root: NodeId,
    target: NodeId,
    sheets: &[&Stylesheet],
    rule_index: &RuleIndex,
    viewport: MediaViewport,
    interaction: &InteractionState,
    sizes: &crate::container::Sizes,
    known_styles: &HashMap<NodeId, ComputedStyle>,
) -> Option<ComputedStyle> {
    compute_element_style_with_lookup(
        doc,
        doc_root,
        target,
        sheets,
        rule_index,
        viewport,
        interaction,
        sizes,
        |id| known_styles.get(&id).cloned(),
    )
}

fn compute_element_style_with_lookup(
    doc: &Document,
    doc_root: NodeId,
    target: NodeId,
    sheets: &[&Stylesheet],
    rule_index: &RuleIndex,
    viewport: MediaViewport,
    interaction: &InteractionState,
    sizes: &crate::container::Sizes,
    lookup: impl Fn(NodeId) -> Option<ComputedStyle>,
) -> Option<ComputedStyle> {
    doc.as_element(target)?;
    let html_id = doc
        .element_children(doc_root)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("html"))
        .or_else(|| doc.element_children(doc_root).into_iter().next())?;

    let mut chain = Vec::with_capacity(16);
    let mut cur = Some(target);
    let mut depth = 0usize;
    while let Some(id) = cur {
        if doc.as_element(id).is_some() {
            chain.push(id);
        }
        if id == html_id {
            break;
        }
        depth += 1;
        if depth > 512 {
            return None;
        }
        cur = flat_parent(doc, id);
    }
    if chain.last().copied() != Some(html_id) {
        return None;
    }
    chain.reverse();

    let filter_tree = doc_root == doc.root() && !doc.has_shadow_trees();
    let compat_mode = doc.compat_mode(doc_root, doc.doc_content_type(doc_root));
    let mut containers = crate::container::Context::new(sizes, viewport);
    let mut cand_buf = Vec::with_capacity(64);
    let mut parent_style = ComputedStyle::default();
    let mut root_font_size = 16.0f32;
    let mut anc_filter = Filter::default();
    let mut item = false;
    let mut inlinify = false;

    for node in chain {
        let is_root_html = node == html_id;
        let filter = if filter_tree
            && let Some(el) = doc.as_element(node)
        {
            Filter::element(anc_filter, el)
        } else {
            Filter::unrestricted()
        };
        let style = if let Some(existing) = lookup(node) {
            if is_root_html {
                root_font_size = existing.font_size.max(1.0);
            }
            existing
        } else {
            let mut computed = compute_node(
                doc,
                node,
                &parent_style,
                &mut root_font_size,
                is_root_html,
                rule_index,
                viewport,
                interaction,
                filter,
                &mut cand_buf,
                sheets,
                &containers,
                compat_mode,
            );
            adjust_box(doc, node, is_root_html, item, inlinify, viewport, &mut computed);
            computed
        };
        item = matches!(
            style.display,
            Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
        ) || (item && style.display == Display::Contents);
        inlinify = style.display.is_ruby_container()
            || (inlinify && matches!(style.display, Display::Contents | Display::Inline));
        containers.enter(node, &style);
        anc_filter = filter;
        parent_style = style;
    }
    Some(parent_style)
}

fn is_mathml_element(doc: &Document, node: NodeId) -> bool {
    let mut cur = Some(node);
    let mut steps = 0;
    while let Some(id) = cur {
        if steps > 64 {
            break;
        }
        steps += 1;
        if let Some(el) = doc.as_element(id) {
            if el.namespace == ferrum_html::Namespace::Svg {
                return false;
            }
            if el.tag_name == "math" {
                return true;
            }
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

/// Box adjustments which depend on the element's context rather than on
/// matched declarations: MathML display normalization, root/float/abspos/item
/// blockification, ruby inlinification, and fullscreen overrides.
fn adjust_box(
    doc: &Document,
    node: NodeId,
    is_root_html: bool,
    item: bool,
    inlinify: bool,
    viewport: MediaViewport,
    style: &mut ComputedStyle,
) {
    // CSS Display 3: `math` / `block math` on non-MathML elements compute to `inline` / `block`.
    if matches!(style.display, Display::Math | Display::BlockMath) && !is_mathml_element(doc, node) {
        style.display = if style.display == Display::BlockMath {
            Display::Block
        } else {
            Display::Inline
        };
    }
    let fullscreen = doc.fullscreen.contains(&node);
    if !is_root_html && fullscreen {
        style.position = Position::Fixed;
        style.box_sizing = BoxSizing::BorderBox;
        style.transforms = Default::default();
        style.margin_left = LengthVal::zero();
        style.margin_right = LengthVal::zero();
        style.margin_top = LengthVal::zero();
        style.margin_bottom = LengthVal::zero();
        style.left = LengthVal::zero();
        style.right = LengthVal::zero();
        style.top = LengthVal::zero();
        style.bottom = LengthVal::zero();
        style.width = LengthVal::Px(viewport.width);
        style.height = LengthVal::Px(viewport.height);
        style.width_intrinsic = IntrinsicSize::None;
        style.min_width_intrinsic = IntrinsicSize::None;
        style.max_width_intrinsic = IntrinsicSize::None;
        style.height_intrinsic = IntrinsicSize::None;
        style.min_height_intrinsic = IntrinsicSize::None;
        style.max_height_intrinsic = IntrinsicSize::None;
        style.sizing_fns = None;
        style.min_width = LengthVal::zero();
        style.min_height = LengthVal::zero();
        style.max_width = LengthVal::None;
        style.max_height = LengthVal::None;
        if style.object_fit == ObjectFit::Fill { style.object_fit = ObjectFit::Contain; }
    }
    // Preserve pre-blockification inline status for abspos static position calculation.
    style.original_display_inline = style.display.is_inline_outside();

    if is_root_html {
        if style.display == Display::Contents {
            style.display = Display::Block;
        } else if style.display != Display::None {
            let display = style.display.blockify();
            if display != style.display {
                style.display = display;
            }
        }
    } else if item
        || fullscreen
        || style.float != FloatMode::None
        || matches!(style.position, Position::Absolute | Position::Fixed)
    {
        if !matches!(style.display, Display::None | Display::Contents) {
            let display = style.display.blockify();
            if display != style.display {
                style.display = display;
            }
        }
    } else if inlinify && !matches!(style.display, Display::None | Display::Contents) {
        let display = style.display.inlinify();
        if display != style.display {
            style.display = display;
        }
    }
}

/// Records every flat-tree descendant of the hidden `root` which is an SVG
/// element or an ancestor of one. Uses O(depth) memory and avoids allocating
/// child vectors for large flat lists such as `<datalist>` `<option>`s.
fn mark_svg_paths(doc: &Document, root: NodeId, out: &mut HashSet<NodeId>) -> bool {
    enum Frame {
        Sibling(Option<NodeId>),
        List(Vec<NodeId>),
    }
    let has_shadows = doc.has_shadow_trees();
    let child_frame = |parent: NodeId| -> Option<Frame> {
        if has_shadows && (doc.shadow_root(parent).is_some() || doc.is_slot(parent)) {
            let mut list = doc.flat_elements(parent);
            if list.is_empty() {
                None
            } else {
                list.reverse();
                Some(Frame::List(list))
            }
        } else {
            doc.nodes
                .get(parent.0)
                .and_then(|n| n.first_child)
                .map(|first| Frame::Sibling(Some(first)))
        }
    };
    let Some(first_frame) = child_frame(root) else {
        return false;
    };
    let mut found = false;
    let mut path: Vec<NodeId> = Vec::new();
    let mut frames = vec![first_frame];
    while let Some(frame) = frames.last_mut() {
        let next = match frame {
            Frame::Sibling(cur) => {
                let mut hit = None;
                while let Some(id) = *cur {
                    *cur = doc.nodes[id.0].next_sibling;
                    if doc.as_element(id).is_some() {
                        hit = Some(id);
                        break;
                    }
                }
                hit
            }
            Frame::List(list) => list.pop(),
        };
        let Some(node) = next else {
            frames.pop();
            path.pop();
            continue;
        };
        if doc
            .as_element(node)
            .is_some_and(|e| e.namespace == ferrum_html::Namespace::Svg)
        {
            found = true;
            out.insert(node);
            out.extend(path.iter().copied());
        }
        if frames.len() < 512
            && let Some(sub) = child_frame(node)
        {
            path.push(node);
            frames.push(sub);
        }
    }
    found
}

#[allow(clippy::too_many_arguments)]
/// True when the only inherited property that changed between `old` and `new`
/// is `color` (custom properties are tracked separately). Used by the
/// custom-property delta cascade to patch descendants that do not declare
/// their own `color`.
pub(crate) fn inherited_only_color_diff(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    old.color != new.color
        && old.fill == new.fill
        && old.stroke == new.stroke
        && old.vector == new.vector
        && old.visibility_hidden == new.visibility_hidden
        && old.font_family == new.font_family
        && old.font_size == new.font_size
        && old.font_weight == new.font_weight
        && old.font_features == new.font_features
        && old.italic == new.italic
        && (old.has_normal_line_height() && new.has_normal_line_height()
            || old.line_height == new.line_height)
        && old.leading == new.leading
        && old.letter_spacing == new.letter_spacing
        && old.text_align == new.text_align
        && old.direction_rtl == new.direction_rtl
        && old.underline == new.underline
        && old.explicit_decoration_inherit == new.explicit_decoration_inherit
        && old.line_through == new.line_through
        && old.text_transform == new.text_transform
        && old.white_space == new.white_space
        && old.text_wrap_balance == new.text_wrap_balance
        && old.word_break == new.word_break
        && old.overflow_wrap == new.overflow_wrap
        && old.hyphens == new.hyphens
        && old.line_break == new.line_break
        && old.writing_mode == new.writing_mode
        && old.text_orientation == new.text_orientation
        && old.list_style_type == new.list_style_type
        && old.border_collapse == new.border_collapse
        && old.border_spacing == new.border_spacing
        && old.border_spacing_y == new.border_spacing_y
        && old.caption_bottom == new.caption_bottom
        && old.cursor_pointer == new.cursor_pointer
        && old.cursor == new.cursor
        && old.pointer_events_none == new.pointer_events_none
        && old.pointer_events == new.pointer_events
        && old.accent_color == new.accent_color
        && old.dark_color_scheme == new.dark_color_scheme
        && old.color_scheme == new.color_scheme
        && old.scrollbar_color == new.scrollbar_color
        && old.progress_webkit == new.progress_webkit
        && old.meter_webkit == new.meter_webkit
}

/// True when a style has no fields whose computed value may embed the
/// inherited `color` (currentColor shadows/borders/gradients/pseudos), so a
/// fast inherited-color patch plus `finalize_box_paint` is exact.
pub(crate) fn can_patch_inherited_color(st: &ComputedStyle) -> bool {
    st.placeholder.is_none()
        && st.before_block.is_none()
        && st.after_block.is_none()
        && st.after_positioned.is_none()
        && st.progress_webkit.is_none()
        && st.meter_webkit.is_none()
        && st.first_letter.is_none()
        && st.first_line.is_none()
        && st.filters.is_none()
        && st.backdrop_filters.is_none()
        && st.text_shadow.is_none()
        && st.box_shadows.is_empty()
        && st.background_gradient.is_none()
        && st.mask_gradients.is_none()
        && st.background_layers.is_empty()
        && st.background_image_url.is_none()
        && st.mask_image_url.is_none()
        && st.vector.is_none()
        && st.background_color.a == 0
}

/// Collects cascaded declarations from `rules` into `matched`. A free
/// function keeps the sheet lifetime explicit: a closure capturing `sheets`
/// would infer a higher-ranked/escaping lifetime for pushed `MatchedDecl`s.
/// `matched` may also hold local (presentational/inline) declarations borrowed
/// for a shorter lifetime, hence the separate `'m` with `'s: 'm`.
#[allow(clippy::too_many_arguments)]
fn append_rule_candidates<'s, 'm>(
    doc: &Document,
    matched: &mut Vec<MatchedDecl<'m>>,
    rules: &[&IndexedRule],
    selector_node: NodeId,
    host: Option<NodeId>,
    projected: Option<NodeId>,
    normal: u8,
    important: u8,
    filter: Filter,
    sheets: &[&'s Stylesheet],
    root_font_size: &mut f32,
    interaction: &InteractionState,
    containers: &crate::container::Context<'_>,
) where
    's: 'm,
{
    for ir in rules {
        if !filter.permits(ir.filter) {continue;}
        let sheet: &'s Stylesheet = sheets[ir.sheet as usize];
        let rule = &sheet.rules[ir.rule as usize];
        let selector = &rule.selectors[ir.selector as usize];
        if selector.pseudo_element.is_some_and(PseudoElement::is_view_transition) {
            continue;
        }
        let matches = if let Some(limit) = rule.scope_limit {
            crate::selector::matches_limited_scope(
                doc, selector_node, selector, interaction, host, projected,
                sheet, limit,
            )
        } else {
            matches_scoped(doc, selector_node, selector, interaction, host, projected)
        };
        if !matches {
            continue;
        }
        if !rule.containers.iter().all(|q| containers.matches(q, *root_font_size)) {
            continue;
        }
        for (di, d) in rule.declarations.iter().enumerate() {
            let origin = if ir.sheet == 0 { 0 } else if d.important { important } else { normal };
            let layer = if d.important { u32::MAX - ir.layer } else { ir.layer };
            matched.push(MatchedDecl {
                key: (origin, u8::from(d.important), 0, layer, selector.specificity,
                      ir.source_order, di as u16),
                normal_layer: (if ir.sheet == 0 { 0 } else { normal }, ir.layer),
                decl: d,
                pseudo_el: selector.pseudo_element,
            });
        }
    }
}

/// Merges `@property` rules from the active stylesheets with the document's
/// `CSS.registerProperty` registry; the script registry wins on conflicts.
fn merged_registered<'a>(
    doc: &'a Document,
    index: &'a RuleIndex,
) -> Vec<&'a ferrum_html::RegisteredProperty> {
    if index.registered.is_empty() && doc.css_property_registry.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<&ferrum_html::RegisteredProperty> = Vec::new();
    for reg in index.registered.values() {
        if !doc.css_property_registry.contains_key(&reg.name) {
            out.push(reg);
        }
    }
    out.extend(doc.css_property_registry.values());
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn prepare_registered_vars(
    props: &mut crate::variables::CustomProperties,
    registered: &[&ferrum_html::RegisteredProperty],
    ctx: UnitContext,
) {
    if !registered.is_empty() {
        props.apply_registered_inheritance(registered, ctx);
    }
}

fn cascade_vars<'d>(
    props: &mut crate::variables::CustomProperties,
    declarations: impl Iterator<Item = (&'d str, &'d str)>,
    registered: &[&ferrum_html::RegisteredProperty],
    parent: &crate::variables::CustomProperties,
    ctx: UnitContext,
) {
    if registered.is_empty() {
        props.cascade(declarations);
    } else {
        props.cascade_registered(declarations, registered, parent, ctx);
    }
}

/// Computes the cascaded style for a single element from the rule index.
fn compute_node<'a, 'b>(
    doc: &Document,
    node: NodeId,
    parent_style: &ComputedStyle,
    root_font_size: &mut f32,
    is_root_html: bool,
    rule_index: &'b RuleIndex,
    viewport: MediaViewport,
    interaction: &InteractionState,
    filter: Filter,
    cand_buf: &mut Vec<&'b IndexedRule>,
    sheets: &[&'a Stylesheet],
    containers: &crate::container::Context<'_>,
    compat_mode: CompatMode,
) -> ComputedStyle {
    compute_node_ex(
        doc,
        node,
        parent_style,
        root_font_size,
        is_root_html,
        rule_index,
        viewport,
        interaction,
        filter,
        cand_buf,
        sheets,
        containers,
        compat_mode,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_node_ex<'a, 'b>(
    doc: &Document,
    node: NodeId,
    parent_style: &ComputedStyle,
    root_font_size: &mut f32,
    is_root_html: bool,
    rule_index: &'b RuleIndex,
    viewport: MediaViewport,
    interaction: &InteractionState,
    filter: Filter,
    cand_buf: &mut Vec<&'b IndexedRule>,
    sheets: &[&'a Stylesheet],
    containers: &crate::container::Context<'_>,
    compat_mode: CompatMode,
    custom_overrides: Option<&[(String, String)]>,
) -> ComputedStyle {
    let Some(el) = doc.as_element(node) else {
        return ComputedStyle::inherit_from(parent_style);
    };

    let dbg = perf_debug::enabled();
    let mut dbg_last = dbg.then(std::time::Instant::now);
    macro_rules! dbg_mark {
        ($index:expr) => {
            if dbg {
                perf_debug::mark(&mut dbg_last, $index);
            }
        };
    }
    crate::variables::begin_tracking();
    let mut style = ComputedStyle::inherit_from(parent_style);
    dbg_mark!(0);
    let mut matched: Vec<MatchedDecl<'_>> = Vec::with_capacity(32);

    // UA rules apply in all trees. Author rules stay in their tree, with
    // explicit, separately indexed paths for hosts, slots and named parts.
    // Encapsulation precedes specificity (and reverses for !important).
    let scope = doc.shadow_scope(node);
    let host = scope.and_then(|id|doc.shadow(id)).map(|s|s.host);
    cand_buf.clear();
    rule_index.ua.collect_candidates(el,cand_buf);
    if let Some(tree)=rule_index.for_tree(scope) {
        tree.local.collect_candidates(el,cand_buf);
    }
    append_rule_candidates(
        doc, &mut matched, cand_buf.as_slice(), node, host, None, 3, 7, filter, sheets,
        root_font_size, interaction, containers,
    );

    if doc.has_shadow_trees() {
        if let Some(id) = doc.shadow_root(node)
            && let Some(tree) = rule_index.shadows.get(&id) {
            cand_buf.clear();
            cand_buf.extend(&tree.host);
            append_rule_candidates(
                doc, &mut matched, cand_buf.as_slice(), node, Some(node), None, 2, 9, filter,
                sheets, root_font_size, interaction, containers,
            );
        }
        if let Some(parent)=doc.nodes[node.0].parent
            && let Some(root) = doc.shadow_root(parent)
            && let Some(tree) = rule_index.shadows.get(&root)
            && let Some(slot) = doc.assigned_slot(node)
            && let Some(slot_el) = doc.as_element(slot) {
            cand_buf.clear();
            tree.slots.collect_candidates(slot_el,cand_buf);
            append_rule_candidates(
                doc, &mut matched, cand_buf.as_slice(), slot, Some(parent), Some(node), 2, 9,
                filter, sheets, root_font_size, interaction, containers,
            );
        }
        if el.get_attr("part").is_some() && let Some(host)=host
            && let Some(host_el)=doc.as_element(host) {
            let outer=doc.shadow_scope(host);
            if let Some(tree)=rule_index.for_tree(outer){
                cand_buf.clear();
                tree.parts.collect_candidates(host_el,cand_buf);
                let outer_host=outer.and_then(|root|doc.shadow(root)).map(|s|s.host);
                append_rule_candidates(
                    doc, &mut matched, cand_buf.as_slice(), host, outer_host, Some(node), 5, 6,
                    filter, sheets, root_font_size, interaction, containers,
                );
            }
        }
    }

    // Quirks mode: Blink's quirks stylesheet has `table { text-align: start; }`
    // so `body { text-align: center }` is not inherited by table cells on
    // pages without a standards DOCTYPE. Presentational and author rules still
    // override this UA declaration through their higher origin rank.
    if el.namespace == ferrum_html::Namespace::Html
        && el.tag_name == "table"
        && compat_mode.is_quirks()
    {
        static QUIRKS_TABLE_TEXT_ALIGN: OnceLock<Declaration> = OnceLock::new();
        matched.push(MatchedDecl {
            key: (0, 0, 0, u32::MAX, Specificity(0, 0, 1), u32::MAX, 0),
            normal_layer: (0, u32::MAX),
            decl: QUIRKS_TABLE_TEXT_ALIGN.get_or_init(|| Declaration {
                property: "text-align".to_owned(),
                value: "start".to_owned(),
                important: false,
            }),
            pseudo_el: None,
        });
    }

    // 2. HTML presentational attributes
    let mut pres_decls = extract_presentational_attrs(el);
    // The table's `cellpadding` attribute maps to the padding of its cells.
    // It is a presentational hint (below author rules) and does not affect
    // nested tables without their own attribute.
    if el.namespace == ferrum_html::Namespace::Html
        && matches!(el.tag_name.as_str(), "td" | "th")
        && let Some(pad) = table_cellpadding(doc, node)
    {
        for property in ["padding-top", "padding-right", "padding-bottom", "padding-left"] {
            pres_decls.push(Declaration {
                property: property.to_owned(),
                value: format!("{pad}px"),
                important: false,
            });
        }
    }
    for (di, d) in pres_decls.iter().enumerate() {
        matched.push(MatchedDecl {
            key: (1, 0, 0, 0, Specificity(0, 0, 0), 0, di as u16),
            normal_layer: (1, 0),
            decl: d,
            pseudo_el: None,
        });
    }

    // 3. Inline `style="..."` attribute (or live CSSOM declaration list when partial pending
    // `var()` substitutions / longhand removals are active).
    let (inline_decls, inline_subsets) = if let Some(items) = el.cssom_style.as_ref() {
        crate::shorthand::inline_cascade_declarations(items)
    } else {
        (
            el.get_attr("style")
                .map(parse_declarations)
                .unwrap_or_default(),
            Vec::new(),
        )
    };
    for (di, d) in inline_decls.iter().enumerate() {
        matched.push(MatchedDecl {
            key: (
                if d.important { 8 } else { 4 },
                u8::from(d.important),
                1,
                0,
                Specificity(1000, 0, 0),
                0,
                di as u16,
            ),
            normal_layer: (4, 0),
            decl: d,
            pseudo_el: None,
        });
    }

    matched.sort_by_key(|m| m.key);
    dbg_mark!(1);

    // Resolve this element's custom properties before processing other
    // declarations. Descendants inherit the computed values.
    let parent_unit_ctx = UnitContext {
        font_size: parent_style.font_size,
        root_font_size: *root_font_size,
        viewport_w: viewport.width,
        viewport_h: viewport.height,
        container: Some(containers.units()),
    };
    let registered = merged_registered(doc, rule_index);
    prepare_registered_vars(&mut style.custom_props, &registered, parent_unit_ctx);
    cascade_vars(
        &mut style.custom_props,
        matched
            .iter()
            .filter(|m| m.pseudo_el.is_none() && m.decl.property.starts_with("--"))
            .map(|m| (m.decl.property.as_str(), m.decl.value.as_str())),
        &registered,
        &parent_style.custom_props,
        parent_unit_ctx,
    );
    if let Some(ov) = custom_overrides {
        style.custom_props.apply_overrides(ov);
    }

    // Pass B: Resolve `color-scheme` and `font-size` (including `font` shorthand) early so
    // `em`/`rem` units and `light-dark(...)` colors use this element's resolved context.
    let has_revert = matched.iter().any(|m| {
        m.pseudo_el.is_none()
            && (m.decl.value.eq_ignore_ascii_case("revert")
                || m.decl.value.eq_ignore_ascii_case("revert-layer")
                || contains_ascii_ci_var(&m.decl.value))
    });
    let mut rollback_levels = Vec::new();
    if has_revert {
        let mut inline_rollbacks = Vec::new();
        for m in &matched {
            if m.decl.important && m.pseudo_el.is_none()
                && !m.decl.property.starts_with("--")
                && style.custom_props.substitute(&m.decl.value).trim().eq_ignore_ascii_case("revert-layer")
            {
                if m.key.2 == 1 {
                    // Apply the same property rollback at the end of the
                    // normal inline level, before important sheet rules.
                    // Both passes then use their regular snapshots, including
                    // shorthand components, logical edges and CSSOM subsets.
                    let mut normal = m.clone();
                    normal.key.0 = m.normal_layer.0;
                    normal.key.1 = 0;
                    normal.key.3 = m.normal_layer.1;
                    inline_rollbacks.push(normal);
                } else {
                    rollback_levels.push(m.normal_layer);
                }
            }
        }
        if let Some(first) = inline_rollbacks.first() {
            let end = matched.partition_point(|m| m.key.0 <= first.key.0);
            matched.splice(end..end, inline_rollbacks);
        }
        rollback_levels.sort_unstable();
        rollback_levels.dedup();
    }
    let mut ua_b: Option<(f32, bool, bool, ColorScheme)> = None;
    let mut sheet_b = layers::Rollback::new(&rollback_levels);
    let mut font_size_vars: Vec<String> = Vec::new();
    for m in &matched {
        if m.pseudo_el.is_some() {
            continue;
        }
        if has_revert {
            if ua_b.is_none() && m.key.0 >= 1 {
                ua_b = Some((
                    style.font_size,
                    style.dark_color_scheme,
                    style.direction_rtl,
                    style.color_scheme,
                ));
            }
            sheet_b.enter(m, || {
                (
                    style.font_size,
                    style.dark_color_scheme,
                    style.direction_rtl,
                    style.color_scheme,
                )
            });
        }
        let revert_target = |v: &str| -> Option<(f32, bool, bool, ColorScheme)> {
            if v.eq_ignore_ascii_case("revert") {
                Some(ua_b.unwrap_or((
                    parent_style.font_size,
                    parent_style.dark_color_scheme,
                    parent_style.direction_rtl,
                    parent_style.color_scheme,
                )))
            } else if v.eq_ignore_ascii_case("revert-layer") {
                let snap = sheet_b.before(m).copied().or(ua_b);
                Some(snap.unwrap_or((
                    parent_style.font_size,
                    parent_style.dark_color_scheme,
                    parent_style.direction_rtl,
                    parent_style.color_scheme,
                )))
            } else {
                None
            }
        };
        if m.decl.property == "direction" {
            // Resolve the writing direction before mapping logical edges
            // even if direction comes last in the declaration list.
            let value = style.custom_props.substitute(&m.decl.value);
            let trimmed = value.trim();
            if let Some((_, _, rtl, _)) = revert_target(trimmed) {
                style.direction_rtl = rtl;
            } else {
                style.direction_rtl = match trimmed.to_ascii_lowercase().as_str() {
                    "rtl" => true,
                    "ltr" | "initial" => false,
                    "inherit" | "unset" => parent_style.direction_rtl,
                    _ => style.direction_rtl,
                };
            }
        } else if m.decl.property == "all" {
            let value = style.custom_props.substitute(&m.decl.value);
            let value = value.trim();
            if let Some((fs, dark, _, scheme)) = revert_target(value) {
                style.font_size = fs;
                style.dark_color_scheme = dark;
                style.writing_mode = parent_style.writing_mode;
                style.color_scheme = scheme;
            } else if value.eq_ignore_ascii_case("initial") {
                style.font_size = 16.0;
                style.dark_color_scheme = false;
                style.writing_mode = WritingMode::HorizontalTb;
                style.color_scheme = ColorScheme::Normal;
            } else if value.eq_ignore_ascii_case("inherit") || value.eq_ignore_ascii_case("unset") {
                style.font_size = parent_style.font_size;
                style.dark_color_scheme = parent_style.dark_color_scheme;
                style.writing_mode = parent_style.writing_mode;
                style.color_scheme = parent_style.color_scheme;
            }
        } else if m.decl.property == "writing-mode" {
            // Logical sizing and edges map against this element's own final
            // writing mode, even when `writing-mode` is declared last.
            let value = style.custom_props.substitute(&m.decl.value);
            let trimmed = value.trim();
            if trimmed.eq_ignore_ascii_case("initial") {
                style.writing_mode = WritingMode::HorizontalTb;
            } else if trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("unset") {
                style.writing_mode = parent_style.writing_mode;
            } else if let Some(wm) = WritingMode::parse(trimmed) {
                style.writing_mode = wm;
            }
        } else if m.decl.property == "color-scheme" {
            let val = style.custom_props.substitute(&m.decl.value);
            let trimmed = val.trim();
            if let Some((_, dark, _, scheme)) = revert_target(trimmed) {
                style.dark_color_scheme = dark;
                style.color_scheme = scheme;
            } else if trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("unset") {
                style.dark_color_scheme = parent_style.dark_color_scheme;
                style.color_scheme = parent_style.color_scheme;
            } else if trimmed.eq_ignore_ascii_case("initial") {
                style.dark_color_scheme = false;
                style.color_scheme = ColorScheme::Normal;
            } else if let Some(scheme) = ColorScheme::parse(trimmed) {
                style.color_scheme = scheme;
                style.dark_color_scheme = scheme.effective_dark(viewport.dark_mode);
            }
        } else if m.decl.property == "font-size" {
            let val = style.custom_props.substitute(&m.decl.value);
            let trimmed = val.trim();
            if let Some((fs, _, _, _)) = revert_target(trimmed) {
                style.font_size = fs;
                font_size_vars.clear();
            } else if let Some(fs) = resolve_font_size(trimmed, parent_unit_ctx) {
                style.font_size = fs.clamp(0.0, 400.0);
                font_size_vars.clear();
                if !registered.is_empty() && contains_ascii_ci_var(&m.decl.value) {
                    crate::variables::collect_var_refs(&m.decl.value, &mut font_size_vars);
                }
            }
        } else if m.decl.property == "font" {
            let val = style.custom_props.substitute(&m.decl.value);
            let trimmed = val.trim();
            if let Some((fs, _, _, _)) = revert_target(trimmed) {
                style.font_size = fs;
                font_size_vars.clear();
            } else if trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("unset") {
                style.font_size = parent_style.font_size;
                font_size_vars.clear();
            } else if trimmed.eq_ignore_ascii_case("initial") {
                style.font_size = 16.0;
                font_size_vars.clear();
            } else if let Some(parsed) = parse_font_shorthand(trimmed, parent_style.font_weight, parent_unit_ctx) {
                style.font_size = parsed.font_size.clamp(0.0, 400.0);
                font_size_vars.clear();
                if !registered.is_empty() && contains_ascii_ci_var(&m.decl.value) {
                    crate::variables::collect_var_refs(&m.decl.value, &mut font_size_vars);
                }
            }
        }
    }
    if is_root_html {
        *root_font_size = style.font_size.max(1.0);
    }

    let unit_ctx = UnitContext {
        font_size: style.font_size,
        root_font_size: *root_font_size,
        viewport_w: viewport.width,
        viewport_h: viewport.height,
        container: Some(containers.units()),
    };

    // Re-resolve font-dependent registered custom properties (e.g. `2em`, `2rem`)
    // against this element's own computed font context, preserving any custom
    // properties already referenced by `font-size`/`font` to avoid cycles.
    if !registered.is_empty()
        && ((style.font_size - parent_style.font_size).abs() > f32::EPSILON || is_root_html)
    {
        let pass_a_props = style.custom_props.clone();
        let mut recomputed = parent_style.custom_props.clone();
        prepare_registered_vars(&mut recomputed, &registered, unit_ctx);
        cascade_vars(
            &mut recomputed,
            matched
                .iter()
                .filter(|m| m.pseudo_el.is_none() && m.decl.property.starts_with("--"))
                .map(|m| (m.decl.property.as_str(), m.decl.value.as_str())),
            &registered,
            &parent_style.custom_props,
            unit_ctx,
        );
        if !font_size_vars.is_empty() {
            let keep: Vec<(String, String)> = font_size_vars
                .iter()
                .filter_map(|name| {
                    pass_a_props
                        .get(name)
                        .map(|val| (name.clone(), val.to_owned()))
                })
                .collect();
            if !keep.is_empty() {
                recomputed.apply_overrides(&keep);
            }
        }
        if let Some(ov) = custom_overrides {
            recomputed.apply_overrides(ov);
        }
        style.custom_props = recomputed;
    }

    // Resolve currentColor after custom properties and color-scheme, before
    // parsing dependent paint values in physical, logical or shorthand form.
    let paint = DeclarationContext {
        units: unit_ctx,
        color: cascaded_color(
            &style,
            parent_style,
            matched.iter().filter(|m| m.pseudo_el.is_none()).map(|m| (m.decl, Some(m))),
            &rollback_levels,
        ),
    };

    // Pass C: Apply all cascaded declarations
    let mut legacy_box = false;
    let mut legacy_direction = FlexDirection::Row;
    let mut legacy_clamp = false;
    let mut after_pos_decl: Option<PositionedPseudo> = None;
    let mut placeholder_decls = Vec::new();
    let mut scrollbar_decls: Vec<(PseudoElement, &Declaration)> = Vec::new();
    let mut before_decls: Vec<&Declaration> = Vec::new();
    let mut after_decls: Vec<&Declaration> = Vec::new();
    let mut first_letter_decls: Vec<&Declaration> = Vec::new();
    let mut first_line_decls: Vec<&Declaration> = Vec::new();
    let mut progress_bar_decls: Vec<&Declaration> = Vec::new();
    let mut progress_value_decls: Vec<&Declaration> = Vec::new();
    let mut meter_bar_decls: Vec<&Declaration> = Vec::new();
    let mut meter_optimum_decls: Vec<&Declaration> = Vec::new();
    let mut meter_suboptimum_decls: Vec<&Declaration> = Vec::new();
    let mut meter_even_less_good_decls: Vec<&Declaration> = Vec::new();
    let mut before_content_url: Option<String> = None;
    let mut after_content_url: Option<String> = None;
    let mut ua_snapshot: Option<ComputedStyle> = None;
    let mut sheet_snapshot = layers::Rollback::new(&rollback_levels);
    let mut cached_sibling_index: Option<i32> = None;
    // Whether the winning `color`/`all` declaration resolves independently of
    // the inherited color (used by the custom-property delta cascade).
    let mut own_color = false;
    let mut color_ambiguous = false;
    for m in &matched {
        if m.pseudo_el == Some(PseudoElement::Placeholder) {
            if el.is_text_control() {
                placeholder_decls.push(m.decl);
            }
            continue;
        }
        if let Some(pe) = m.pseudo_el {
            match pe {
                PseudoElement::Placeholder => continue,
                PseudoElement::WebkitScrollbar
                | PseudoElement::WebkitScrollbarThumb
                | PseudoElement::WebkitScrollbarTrack
                | PseudoElement::WebkitScrollbarCorner => {
                    scrollbar_decls.push((pe, m.decl));
                    continue;
                }
                PseudoElement::WebkitProgressBar => {
                    progress_bar_decls.push(m.decl);
                    continue;
                }
                PseudoElement::WebkitProgressValue => {
                    progress_value_decls.push(m.decl);
                    continue;
                }
                PseudoElement::WebkitMeterBar => {
                    meter_bar_decls.push(m.decl);
                    continue;
                }
                PseudoElement::WebkitMeterOptimumValue => {
                    meter_optimum_decls.push(m.decl);
                    continue;
                }
                PseudoElement::WebkitMeterSuboptimumValue => {
                    meter_suboptimum_decls.push(m.decl);
                    continue;
                }
                PseudoElement::WebkitMeterEvenLessGoodValue => {
                    meter_even_less_good_decls.push(m.decl);
                    continue;
                }
                PseudoElement::Before => before_decls.push(m.decl),
                PseudoElement::After => after_decls.push(m.decl),
                PseudoElement::FirstLetter => {
                    first_letter_decls.push(m.decl);
                    continue;
                }
                PseudoElement::FirstLine => {
                    first_line_decls.push(m.decl);
                    continue;
                }
                PseudoElement::ViewTransitionRoot
                | PseudoElement::ViewTransitionGroup
                | PseudoElement::ViewTransitionImagePair
                | PseudoElement::ViewTransitionOld
                | PseudoElement::ViewTransitionNew => continue,
            }
            if m.decl.property.starts_with("--") {
                continue;
            }
        } else if m.decl.property.starts_with("--") {
            continue;
        }
        if has_revert && m.pseudo_el.is_none() {
            if ua_snapshot.is_none() && m.key.0 >= 1 {
                ua_snapshot = Some(style.clone());
            }
            sheet_snapshot.enter(m, || style.clone());
        }
        let val = style.custom_props.substitute(&m.decl.value);
        let inline_owned = (m.key.2 == 1)
            .then(|| inline_subsets.get(m.key.6 as usize).and_then(Option::as_deref))
            .flatten();
        if m.pseudo_el.is_none() {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("revert") || trimmed.eq_ignore_ascii_case("revert-layer") {
                let fallback;
                let snap = if trimmed.eq_ignore_ascii_case("revert-layer") {
                    sheet_snapshot.before(m).or(ua_snapshot.as_ref())
                } else {
                    ua_snapshot.as_ref()
                };
                let target_style = match snap {
                    Some(s) => s,
                    None => {
                        fallback = ComputedStyle::inherit_from(parent_style);
                        &fallback
                    }
                };
                if let Some(owned) = inline_owned {
                    for &lh in owned {
                        let prop = map_logical_prop(lh, style.writing_mode, style.direction_rtl);
                        wide::copy(&mut style, target_style, prop);
                        if prop == "display" {
                            legacy_box = false;
                        }
                    }
                } else if m.decl.property == "all" {
                    wide::copy_all(&mut style, target_style);
                    legacy_box = false;
                } else {
                    let prop = map_logical_prop(&m.decl.property, style.writing_mode, style.direction_rtl);
                    wide::copy(&mut style, target_style, prop);
                    if prop == "display" {
                        legacy_box = false;
                    }
                }
                if m.decl.property == "color" || m.decl.property == "all" {
                    own_color = false;
                    color_ambiguous = true;
                }
                continue;
            }
            match m.decl.property.as_str() {
                "display" => legacy_box = trimmed.eq_ignore_ascii_case("-webkit-box")
                    || trimmed.eq_ignore_ascii_case("-webkit-inline-box"),
                // The prefixed box model predates flexbox. Its orientation
                // affects only legacy boxes, even when a shared selector
                // also matches a modern inline-flex component.
                "-webkit-box-orient" | "box-orient" => {
                    match trimmed.to_ascii_lowercase().as_str() {
                        "vertical" | "block-axis" => legacy_direction = FlexDirection::Column,
                        "horizontal" | "inline-axis" | "unset" | "initial" => {
                            legacy_direction = FlexDirection::Row;
                        }
                        _ => {}
                    }
                }
                "-webkit-line-clamp" => legacy_clamp = true,
                "line-clamp" => legacy_clamp = false,
                _ => {}
            }
        }
        if let Some(pe) = m.pseudo_el {
            if m.decl.property == "content" {
                let url_opt = if val.trim().eq_ignore_ascii_case("none")
                    || val.trim().eq_ignore_ascii_case("normal")
                {
                    None
                } else {
                    extract_css_url(&val)
                };
                let parsed = if url_opt.is_some() {
                    Some(String::new())
                } else {
                    parse_pseudo_content(&val, el)
                };
                match pe {
                    PseudoElement::Placeholder
                    | PseudoElement::WebkitScrollbar
                    | PseudoElement::WebkitScrollbarThumb
                    | PseudoElement::WebkitScrollbarTrack
                    | PseudoElement::WebkitScrollbarCorner
                    | PseudoElement::WebkitProgressBar
                    | PseudoElement::WebkitProgressValue
                    | PseudoElement::WebkitMeterBar
                    | PseudoElement::WebkitMeterOptimumValue
                    | PseudoElement::WebkitMeterSuboptimumValue
                    | PseudoElement::WebkitMeterEvenLessGoodValue
                    | PseudoElement::FirstLetter
                    | PseudoElement::FirstLine
                    | PseudoElement::ViewTransitionRoot
                    | PseudoElement::ViewTransitionGroup
                    | PseudoElement::ViewTransitionImagePair
                    | PseudoElement::ViewTransitionOld
                    | PseudoElement::ViewTransitionNew => continue,
                    PseudoElement::Before => {
                        before_content_url = url_opt;
                        style.before_content = parsed;
                    }
                    PseudoElement::After => {
                        after_content_url = url_opt;
                        if let Some(ref txt) = parsed {
                            let ap = after_pos_decl.get_or_insert_with(|| PositionedPseudo {
                                content: String::new(),
                                top: None,
                                left: None,
                                background_color: CssColor::TRANSPARENT,
                                color: style.color,
                                font_family: style.font_family.clone(),
                                font_size: style.font_size,
                                line_height: style.line_height,
                            });
                            ap.content = txt.clone();
                        }
                        style.after_content = parsed;
                    }
                }
            } else if pe == PseudoElement::After {
                let ap = after_pos_decl.get_or_insert_with(|| PositionedPseudo {
                    content: String::new(),
                    top: None,
                    left: None,
                    background_color: CssColor::TRANSPARENT,
                    color: style.color,
                    font_family: style.font_family.clone(),
                    font_size: style.font_size,
                    line_height: style.line_height,
                });
                let v = val.trim();
                match m.decl.property.as_str() {
                    "position" => {
                        let low = v.to_ascii_lowercase();
                        if low == "absolute" || low == "fixed" {
                            style.after_out_of_flow = true;
                        }
                    }
                    "top" => ap.top = parse_px(v, unit_ctx),
                    "left" => ap.left = parse_px(v, unit_ctx),
                    "font" => {
                        if let Some(p) = parse_font_shorthand(v, style.font_weight, unit_ctx) {
                            ap.font_size = p.font_size.clamp(0.0, 400.0);
                            ap.line_height = match p.line_height {
                                FontLineHeight::Ratio(r) => ap.font_size * r,
                                FontLineHeight::Px(px) => px,
                                FontLineHeight::Normal => ap.font_size * 1.2,
                            };
                            if let Some(fam) = p.font_family {
                                ap.font_family = fam;
                            }
                        }
                    }
                    "font-family" => {
                        if let Some(first) = v.split(',').next() {
                            let clean = first.trim().trim_matches(|c| c == '"' || c == '\'');
                            if !clean.is_empty() {
                                ap.font_family = clean.to_owned();
                            }
                        }
                    }
                    "font-size" => {
                        if let Some(fs) = resolve_font_size(v, unit_ctx) {
                            ap.font_size = fs.clamp(0.0, 400.0);
                        }
                    }
                    _ => {}
                }
            } else if m.decl.property == "position" {
                let low = val.trim().to_ascii_lowercase();
                if low == "absolute" || low == "fixed" {
                    style.before_out_of_flow = true;
                }
            }
            continue;
        }
        let trimmed_val = val.trim();
        if let Some(owned) = inline_owned {
            let expanded = crate::shorthand::expand_declaration(&Declaration {
                property: m.decl.property.clone(),
                value: trimmed_val.to_owned(),
                important: m.decl.important,
            });
            if expanded.len() > 1
                || expanded
                    .first()
                    .is_some_and(|e| e.property != m.decl.property)
            {
                for item in expanded {
                    if !owned.contains(&item.property.as_str()) {
                        continue;
                    }
                    if item.property == "color" || item.property == "all" {
                        own_color = false;
                        color_ambiguous = true;
                    }
                    let iv = item.value.trim();
                    if matches!(
                        item.property.as_str(),
                        "grid-row-start"
                            | "grid-row-end"
                            | "grid-column-start"
                            | "grid-column-end"
                    ) && contains_sibling_fn(iv)
                    {
                        let sib_idx = *cached_sibling_index.get_or_insert_with(|| {
                            doc.nodes[node.0]
                                .parent
                                .and_then(|p| {
                                    doc.element_children(p).into_iter().position(|cid| cid == node)
                                })
                                .map_or(1, |idx| idx as i32 + 1)
                        });
                        grid::apply(&mut style, &item.property, iv, unit_ctx, sib_idx);
                    } else {
                        apply_declaration(
                            &mut style,
                            parent_style,
                            &item.property,
                            iv,
                            paint,
                            parent_unit_ctx,
                        );
                    }
                }
            }
            continue;
        }
        if matches!(
            m.decl.property.as_str(),
            "grid-area"
                | "grid-column"
                | "grid-row"
                | "grid-row-start"
                | "grid-row-end"
                | "grid-column-start"
                | "grid-column-end"
        ) && contains_sibling_fn(trimmed_val)
        {
            let sib_idx = *cached_sibling_index.get_or_insert_with(|| {
                doc.nodes[node.0]
                    .parent
                    .and_then(|p| doc.element_children(p).into_iter().position(|cid| cid == node))
                    .map_or(1, |idx| idx as i32 + 1)
            });
            grid::apply(&mut style, &m.decl.property, trimmed_val, unit_ctx, sib_idx);
            continue;
        }
        if m.pseudo_el.is_none() {
            let low = trimmed_val.to_ascii_lowercase();
            if m.decl.property == "color" {
                if matches!(low.as_str(), "revert" | "revert-layer") {
                    own_color = false;
                    color_ambiguous = true;
                } else if matches!(
                    low.as_str(),
                    "inherit" | "unset" | "currentcolor"
                ) || low.contains("currentcolor")
                {
                    own_color = false;
                    color_ambiguous = false;
                } else if low == "initial"
                    || parse_color_themed(trimmed_val, parent_style.color, style.dark_color_scheme)
                        .is_some()
                {
                    own_color = true;
                    color_ambiguous = false;
                }
            } else if m.decl.property == "all" {
                if low == "initial" {
                    own_color = true;
                    color_ambiguous = false;
                } else if matches!(low.as_str(), "revert" | "revert-layer") {
                    own_color = false;
                    color_ambiguous = true;
                } else if matches!(low.as_str(), "inherit" | "unset") {
                    own_color = false;
                    color_ambiguous = false;
                }
            }
        }
        apply_declaration(
            &mut style,
            parent_style,
            &m.decl.property,
            trimmed_val,
            paint,
            parent_unit_ctx,
        );
    }
    dbg_mark!(2);
    // Blink normalizes the legacy `-webkit-*` alignment aliases to `start`
    // on the `table` element itself; the alias still centers the table as a
    // block child of its parent.
    if el.namespace == ferrum_html::Namespace::Html
        && el.tag_name == "table"
        && style.text_align.is_webkit()
    {
        style.text_align = TextAlign::Start;
    }
    style.own_color = own_color;
    style.color_ambiguous = color_ambiguous;
    style.finish_line_height();
    finish_text_decoration(&mut style, parent_style);
    finalize_box_paint(&mut style);
    // The pseudo-element has its own cascade, even when the host uses all:inherit.
    if !scrollbar_decls.is_empty() {
        let mut webkit = WebkitScrollbarStyle::default();
        for pe in [
            PseudoElement::WebkitScrollbar,
            PseudoElement::WebkitScrollbarThumb,
            PseudoElement::WebkitScrollbarTrack,
            PseudoElement::WebkitScrollbarCorner,
        ] {
            let decls: Vec<&Declaration> = scrollbar_decls
                .iter()
                .filter(|(part, _)| *part == pe)
                .map(|(_, decl)| *decl)
                .collect();
            if decls.is_empty() {
                continue;
            }
            let mut pseudo = ComputedStyle::inherit_from(&style);
            prepare_registered_vars(&mut pseudo.custom_props, &registered, unit_ctx);
            cascade_vars(
                &mut pseudo.custom_props,
                decls
                    .iter()
                    .filter(|d| d.property.starts_with("--"))
                    .map(|d| (d.property.as_str(), d.value.as_str())),
                &registered,
                &style.custom_props,
                unit_ctx,
            );
            let pseudo_ctx = resolve_pseudo_unit_ctx(
                &mut pseudo,
                &style,
                &decls,
                unit_ctx,
                viewport.dark_mode,
            );
            for decl in decls {
                let prop = decl.property.as_str();
                if prop.starts_with("--") {
                    continue;
                }
                if !matches!(
                    prop,
                    "all"
                        | "display"
                        | "width"
                        | "height"
                        | "inline-size"
                        | "block-size"
                        | "background"
                        | "background-color"
                        | "border-radius"
                        | "border-top-left-radius"
                        | "border-top-right-radius"
                        | "border-bottom-right-radius"
                        | "border-bottom-left-radius"
                ) {
                    continue;
                }
                let value = pseudo.custom_props.substitute(&decl.value);
                apply_declaration(&mut pseudo, &style, prop, value.trim(), pseudo_ctx, unit_ctx);
            }
            style.parent_dependent |= pseudo.parent_dependent;
            match pe {
                PseudoElement::WebkitScrollbar => {
                    let hidden = pseudo.display == Display::None;
                    // The horizontal bar's thickness is its height,
                    // the vertical one's its width.
                    webkit.hide_x = hidden || pseudo.height == LengthVal::zero();
                    webkit.hide_y = hidden || pseudo.width == LengthVal::zero();
                    if let LengthVal::Px(w) = pseudo.width
                        && w > 0.
                    {
                        webkit.width = Some(w);
                    }
                    if let LengthVal::Px(h) = pseudo.height
                        && h > 0.
                    {
                        webkit.height = Some(h);
                    }
                }
                PseudoElement::WebkitScrollbarThumb => {
                    if pseudo.background_color.a > 0 {
                        webkit.thumb_color = Some(pseudo.background_color);
                    }
                }
                PseudoElement::WebkitScrollbarTrack => {
                    if pseudo.background_color.a > 0 {
                        webkit.track_color = Some(pseudo.background_color);
                    }
                }
                PseudoElement::WebkitScrollbarCorner => {
                    if pseudo.background_color.a > 0 {
                        webkit.corner_color = Some(pseudo.background_color);
                    }
                }
                _ => {}
            }
        }
        style.webkit_scrollbar = webkit;
    }
    if style.after_out_of_flow
        && let Some(ap) = after_pos_decl
        && !ap.content.is_empty()
    {
        style.after_positioned = Some(Box::new(ap));
    }
    if !placeholder_decls.is_empty() {
        // A hint inherits from its control. Keep its declarations off the
        // input itself, including custom properties and !important values.
        let mut hint = ComputedStyle::inherit_from(&style);
        prepare_registered_vars(&mut hint.custom_props, &registered, unit_ctx);
        cascade_vars(
            &mut hint.custom_props,
            placeholder_decls
                .iter()
                .filter(|d| d.property.starts_with("--"))
                .map(|d| (d.property.as_str(), d.value.as_str())),
            &registered,
            &style.custom_props,
            unit_ctx,
        );
        let hint_ctx = resolve_pseudo_unit_ctx(
            &mut hint,
            &style,
            &placeholder_decls,
            unit_ctx,
            viewport.dark_mode,
        );
        for decl in placeholder_decls {
            if decl.property.starts_with("--") {
                continue;
            }
            let value = hint.custom_props.substitute(&decl.value);
            if decl.property == "color" && value.trim().eq_ignore_ascii_case("currentcolor") {
                hint.color = style.color;
            } else {
                apply_declaration(&mut hint, &style, &decl.property, value.trim(), hint_ctx, unit_ctx);
            }
        }
        // Explicit `inherit`/`all: inherit` on a pseudo-element makes the
        // originating element depend on its parent's non-inherited style too.
        style.parent_dependent |= hint.parent_dependent;
        hint.finish_line_height();
        style.placeholder = Some(Box::new(hint));
    }
    if !before_decls.is_empty()
        && (style.before_content.is_some()
            || before_decls.iter().any(|d| d.property == "content"))
    {
        let mut bst = ComputedStyle::inherit_from(&style);
        prepare_registered_vars(&mut bst.custom_props, &registered, unit_ctx);
        cascade_vars(
            &mut bst.custom_props,
            before_decls
                .iter()
                .filter(|d| d.property.starts_with("--"))
                .map(|d| (d.property.as_str(), d.value.as_str())),
            &registered,
            &style.custom_props,
            unit_ctx,
        );
        let b_ctx = resolve_pseudo_unit_ctx(
            &mut bst,
            &style,
            &before_decls,
            unit_ctx,
            viewport.dark_mode,
        );
        for decl in &before_decls {
            if decl.property.starts_with("--") {
                continue;
            }
            let val = bst.custom_props.substitute(&decl.value);
            if decl.property == "content" {
                if val.trim().eq_ignore_ascii_case("none")
                    || val.trim().eq_ignore_ascii_case("normal")
                {
                    before_content_url = None;
                    style.before_content = None;
                } else if let Some(u) = extract_css_url(&val) {
                    before_content_url = Some(u);
                    style.before_content = Some(String::new());
                } else {
                    before_content_url = None;
                    style.before_content = parse_pseudo_content(&val, el);
                }
            }
            apply_declaration(&mut bst, &style, &decl.property, val.trim(), b_ctx, unit_ctx);
        }
        style.parent_dependent |= bst.parent_dependent;
        if style.before_content.is_some() {
            // CSS Display 3: `math`/`block math` on pseudo-elements computes to `inline`/`block`.
            if matches!(bst.display, Display::Math | Display::BlockMath) {
                bst.display = if bst.display == Display::BlockMath {
                    Display::Block
                } else {
                    Display::Inline
                };
            }
            bst.original_display_inline = bst.display.is_inline_outside();
            if (bst.float != FloatMode::None
                || matches!(bst.position, Position::Absolute | Position::Fixed))
                && !matches!(bst.display, Display::None | Display::Contents)
            {
                bst.display = bst.display.blockify();
            }
            bst.content_url = before_content_url;
            bst.finish_line_height();
            finish_text_decoration(&mut bst, &style);
            finalize_box_paint(&mut bst);
            style.before_out_of_flow = matches!(bst.position,Position::Absolute|Position::Fixed);
            if bst.display != Display::None {
                bst.motion = crate::motion::intern_motion(bst.motion.take());
                style.before_block = Some(Box::new(bst));
            }
        }
    }
    if !after_decls.is_empty()
        && (style.after_content.is_some()
            || after_decls.iter().any(|d| d.property == "content"))
    {
        let mut ast = ComputedStyle::inherit_from(&style);
        prepare_registered_vars(&mut ast.custom_props, &registered, unit_ctx);
        cascade_vars(
            &mut ast.custom_props,
            after_decls
                .iter()
                .filter(|d| d.property.starts_with("--"))
                .map(|d| (d.property.as_str(), d.value.as_str())),
            &registered,
            &style.custom_props,
            unit_ctx,
        );
        let a_ctx = resolve_pseudo_unit_ctx(
            &mut ast,
            &style,
            &after_decls,
            unit_ctx,
            viewport.dark_mode,
        );
        for decl in &after_decls {
            if decl.property.starts_with("--") {
                continue;
            }
            let val = ast.custom_props.substitute(&decl.value);
            if decl.property == "content" {
                if val.trim().eq_ignore_ascii_case("none")
                    || val.trim().eq_ignore_ascii_case("normal")
                {
                    after_content_url = None;
                    style.after_content = None;
                } else if let Some(u) = extract_css_url(&val) {
                    after_content_url = Some(u);
                    style.after_content = Some(String::new());
                } else {
                    after_content_url = None;
                    style.after_content = parse_pseudo_content(&val, el);
                }
            }
            apply_declaration(&mut ast, &style, &decl.property, val.trim(), a_ctx, unit_ctx);
        }
        style.parent_dependent |= ast.parent_dependent;
        if style.after_content.is_some() {
            if matches!(ast.display, Display::Math | Display::BlockMath) {
                ast.display = if ast.display == Display::BlockMath {
                    Display::Block
                } else {
                    Display::Inline
                };
            }
            ast.original_display_inline = ast.display.is_inline_outside();
            if (ast.float != FloatMode::None
                || matches!(ast.position, Position::Absolute | Position::Fixed))
                && !matches!(ast.display, Display::None | Display::Contents)
            {
                ast.display = ast.display.blockify();
            }
            ast.content_url = after_content_url;
            ast.finish_line_height();
            finish_text_decoration(&mut ast, &style);
            finalize_box_paint(&mut ast);
            // The lightweight positioned representation shares the
            // pseudo-element's actual cascade, including custom properties.
            if let Some(ap) = &mut style.after_positioned {
                ap.color = ast.color;
                ap.background_color = ast.background_color;
            }
            style.after_out_of_flow = matches!(ast.position,Position::Absolute|Position::Fixed);
            let has_rich_box = ast.background_image_url.is_some()
                || !ast.background_layers.is_empty()
                || ast.mask_image_url.is_some()
                || ast.content_url.is_some()
                || ast.background_gradient.is_some()
                || ast.has_z_index
                || ast.opacity < 1.0
                || ast.transforms.active()
                || ast.motion.as_deref().is_some_and(|m| {
                    m.has_active_motion() || style.motion.as_deref() != Some(m)
                })
                || ast.filters.is_some()
                || !ast.box_shadows.is_empty()
                || ast.border_top_width > 0.0
                || ast.border_right_width > 0.0
                || ast.border_bottom_width > 0.0
                || ast.border_left_width > 0.0
                || ast.has_border_radius()
                || !ast.width.is_auto()
                || !ast.height.is_auto()
                || !ast.right.is_auto()
                || !ast.bottom.is_auto()
                || ast.creates_stacking_context(false);
            if ast.display != Display::None && (style.after_positioned.is_none() || has_rich_box) {
                if has_rich_box && style.after_out_of_flow {
                    style.after_positioned = None;
                }
                ast.motion = crate::motion::intern_motion(ast.motion.take());
                style.after_block = Some(Box::new(ast));
            }
        }
    }
    if !first_letter_decls.is_empty() {
        let mut fl = ComputedStyle::inherit_from(&style);
        fl.display = Display::Inline;
        prepare_registered_vars(&mut fl.custom_props, &registered, unit_ctx);
        cascade_vars(
            &mut fl.custom_props,
            first_letter_decls
                .iter()
                .filter(|d| d.property.starts_with("--"))
                .map(|d| (d.property.as_str(), d.value.as_str())),
            &registered,
            &style.custom_props,
            unit_ctx,
        );
        let fl_ctx = resolve_pseudo_unit_ctx(
            &mut fl,
            &style,
            &first_letter_decls,
            unit_ctx,
            viewport.dark_mode,
        );
        for decl in &first_letter_decls {
            if decl.property.starts_with("--") || decl.property == "display" {
                continue;
            }
            let val = fl.custom_props.substitute(&decl.value);
            apply_declaration(&mut fl, &style, &decl.property, val.trim(), fl_ctx, unit_ctx);
        }
        style.parent_dependent |= fl.parent_dependent;
        // CSS Display 3 §2.7: ::first-letter is always `inline`, blockified to `block` when floated.
        fl.display = if fl.float != FloatMode::None {
            Display::Block
        } else {
            Display::Inline
        };
        fl.finish_line_height();
        finalize_box_paint(&mut fl);
        style.first_letter = Some(Box::new(fl));
    }
    if !first_line_decls.is_empty() {
        let mut fl = ComputedStyle::inherit_from(&style);
        fl.display = Display::Inline;
        prepare_registered_vars(&mut fl.custom_props, &registered, unit_ctx);
        cascade_vars(
            &mut fl.custom_props,
            first_line_decls
                .iter()
                .filter(|d| d.property.starts_with("--"))
                .map(|d| (d.property.as_str(), d.value.as_str())),
            &registered,
            &style.custom_props,
            unit_ctx,
        );
        let fl_ctx = resolve_pseudo_unit_ctx(
            &mut fl,
            &style,
            &first_line_decls,
            unit_ctx,
            viewport.dark_mode,
        );
        for decl in &first_line_decls {
            if decl.property.starts_with("--")
                || decl.property == "display"
                || decl.property == "float"
            {
                continue;
            }
            let val = fl.custom_props.substitute(&decl.value);
            apply_declaration(&mut fl, &style, &decl.property, val.trim(), fl_ctx, unit_ctx);
        }
        style.parent_dependent |= fl.parent_dependent;
        // CSS Display 3 / CSS Pseudo 4: ::first-line is always `inline` and never floated.
        fl.display = Display::Inline;
        fl.float = FloatMode::None;
        fl.finish_line_height();
        finalize_box_paint(&mut fl);
        style.first_line = Some(Box::new(fl));
    }

    // WebKit form-control pseudo-elements (`::-webkit-progress-*`, `::-webkit-meter-*`)
    // have their own cascade; value pseudo-elements inherit from the computed
    // bar pseudo-element (falling back to the host when the bar has no authored rules).
    // They affect only the native/pseudo painter, not the host box geometry.
    let progress_bar = if el.tag_name == "progress" {
        build_webkit_pseudo_style(&style, &progress_bar_decls, unit_ctx, viewport.dark_mode)
    } else {
        None
    };
    let progress_value_base = progress_bar.as_ref().unwrap_or(&style);
    let progress_value_ctx = UnitContext {
        font_size: progress_value_base.font_size,
        ..unit_ctx
    };
    let progress_value = if el.tag_name == "progress" {
        build_webkit_pseudo_style(
            progress_value_base,
            &progress_value_decls,
            progress_value_ctx,
            viewport.dark_mode,
        )
    } else {
        None
    };
    let meter_bar = if el.tag_name == "meter" {
        build_webkit_pseudo_style(&style, &meter_bar_decls, unit_ctx, viewport.dark_mode)
    } else {
        None
    };
    let meter_value_base = meter_bar.as_ref().unwrap_or(&style);
    let meter_value_ctx = UnitContext {
        font_size: meter_value_base.font_size,
        ..unit_ctx
    };
    let meter_optimum = if el.tag_name == "meter" {
        build_webkit_pseudo_style(
            meter_value_base,
            &meter_optimum_decls,
            meter_value_ctx,
            viewport.dark_mode,
        )
    } else {
        None
    };
    let meter_suboptimum = if el.tag_name == "meter" {
        build_webkit_pseudo_style(
            meter_value_base,
            &meter_suboptimum_decls,
            meter_value_ctx,
            viewport.dark_mode,
        )
    } else {
        None
    };
    let meter_even_less_good = if el.tag_name == "meter" {
        build_webkit_pseudo_style(
            meter_value_base,
            &meter_even_less_good_decls,
            meter_value_ctx,
            viewport.dark_mode,
        )
    } else {
        None
    };
    for pseudo in [
        &progress_bar,
        &progress_value,
        &meter_bar,
        &meter_optimum,
        &meter_suboptimum,
        &meter_even_less_good,
    ] {
        if let Some(st) = pseudo {
            style.parent_dependent |= st.parent_dependent;
        }
    }
    if progress_bar.is_some() || progress_value.is_some() {
        style.progress_webkit = Some(Box::new(ProgressWebkitStyles {
            bar: progress_bar.map(Box::new),
            value: progress_value.map(Box::new),
        }));
    }
    if meter_bar.is_some()
        || meter_optimum.is_some()
        || meter_suboptimum.is_some()
        || meter_even_less_good.is_some()
    {
        style.meter_webkit = Some(Box::new(MeterWebkitStyles {
            bar: meter_bar.map(Box::new),
            optimum_value: meter_optimum.map(Box::new),
            suboptimum_value: meter_suboptimum.map(Box::new),
            even_less_good_value: meter_even_less_good.map(Box::new),
        }));
    }

    if legacy_box {
        style.flex_direction = legacy_direction;
    }
    // A legacy vertical box with a line limit establishes a block
    // formatting context. Adjacent runs such as <b>key</b>board stay inline.
    if legacy_clamp && (!legacy_box || style.flex_direction != FlexDirection::Column) {
        style.line_clamp = None;
    }
    if legacy_box && style.line_clamp.is_some() && style.flex_direction == FlexDirection::Column {
        style.display = if style.display == Display::InlineFlex {
            Display::InlineBlock
        } else {
            Display::Block
        };
    }
    (style.overflow_x,style.overflow_y)=(style.overflow_x.computed(style.overflow_y),style.overflow_y.computed(style.overflow_x));
    style.motion = crate::motion::intern_motion(style.motion.take());
    style.var_deps = crate::variables::end_tracking();
    dbg_mark!(3);
    if dbg {
        perf_debug::CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    style
}

fn extract_presentational_attrs(el: &ferrum_html::ElementData) -> Vec<Declaration> {
    if el.namespace == ferrum_html::Namespace::Html
        && !el.attributes.iter().any(|(name, _)| {
            matches!(
                name.as_str(),
                "dir" | "width" | "height" | "bgcolor" | "color" | "valign" | "align" | "cellspacing"
            )
        })
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    let tag = el.tag_name.as_str();
    if let Some(dir) = el.get_attr("dir")
        && (dir.eq_ignore_ascii_case("ltr") || dir.eq_ignore_ascii_case("rtl"))
    {
        out.push(Declaration {
            property: "direction".into(),
            value: dir.to_owned(),
            important: false,
        });
    }

    if el.namespace == ferrum_html::Namespace::Svg {
        for name in [
            "display", "fill", "stroke", "color", "opacity", "fill-opacity", "stroke-opacity",
            "stroke-width", "stroke-linecap", "stroke-dashoffset", "stroke-dasharray", "fill-rule",
            "text-anchor", "dominant-baseline", "pointer-events", "overflow",
        ] {
            if let Some(v)=el.get_attr(name){
                out.push(Declaration { property:name.to_owned(), value:v.to_owned(), important:false });
            }
        }
    }
    if !matches!(tag, "canvas" | "svg") {
        if let Some(w) = el.get_attr("width") {
            let v = if w.ends_with('%') || w.ends_with("px") {
                w.to_owned()
            } else {
                format!("{}px", w.trim())
            };
            out.push(Declaration {
                property: String::from("width"),
                value: v,
                important: false,
            });
        }
        if let Some(h) = el.get_attr("height") {
            let v = if h.ends_with('%') || h.ends_with("px") {
                h.to_owned()
            } else {
                format!("{}px", h.trim())
            };
            out.push(Declaration {
                property: String::from("height"),
                value: v,
                important: false,
            });
        }
    }
    if let Some(bg) = el.get_attr("bgcolor") {
        out.push(Declaration {
            property: String::from("background-color"),
            value: if bg.starts_with('#') || bg.chars().any(|c| !c.is_ascii_hexdigit()) {
                bg.to_owned()
            } else {
                format!("#{bg}")
            },
            important: false,
        });
    }
    if tag == "font" {
        if let Some(col) = el.get_attr("color") {
            out.push(Declaration {
                property: String::from("color"),
                value: col.to_owned(),
                important: false,
            });
        }
    }
    if matches!(tag, "tr" | "td" | "th" | "thead" | "tbody" | "tfoot")
        && let Some(value) = el.get_attr("valign")
    {
        out.push(Declaration {
            property: "vertical-align".to_owned(),
            value: value.to_owned(),
            important: false,
        });
    }
    if tag == "table" {
        if let Some(cs) = el.get_attr("cellspacing") {
            let v = if cs.trim().ends_with("px") {
                cs.trim().to_owned()
            } else {
                format!("{}px", cs.trim())
            };
            out.push(Declaration {
                property: String::from("border-spacing"),
                value: v,
                important: false,
            });
        }
    }
    if let Some(al) = el.get_attr("align") {
        let low = al.trim().to_ascii_lowercase();
        let mapped = match low.as_str() {
            "left" => Some("-webkit-left"),
            "center" | "middle" => Some("-webkit-center"),
            "right" => Some("-webkit-right"),
            "justify" => Some("justify"),
            _ => None,
        };
        if let Some(value) = mapped {
            out.push(Declaration {
                property: String::from("text-align"),
                value: value.to_owned(),
                important: false,
            });
        }
        if tag == "table" && matches!(low.as_str(), "center" | "middle") {
            for property in ["margin-left", "margin-right"] {
                out.push(Declaration {
                    property: property.to_owned(),
                    value: String::from("auto"),
                    important: false,
                });
            }
        }
    }
    out
}

/// Parsed `cellpadding` of the nearest ancestor `<table>`, if any. Invalid
/// values clamp to zero like Blink; an empty attribute keeps the UA default.
fn table_cellpadding(doc: &Document, node: NodeId) -> Option<f32> {
    let mut parent = doc.nodes[node.0].parent;
    while let Some(id) = parent {
        if let Some(el) = doc.as_element(id) {
            if el.namespace == ferrum_html::Namespace::Html && el.tag_name == "table" {
                let raw = el.get_attr("cellpadding")?.trim();
                if raw.is_empty() {
                    return None;
                }
                let bytes = raw.as_bytes();
                let mut end = 0;
                if matches!(bytes.first(), Some(b'+') | Some(b'-')) {
                    end = 1;
                }
                let digits = end;
                while end < bytes.len()
                    && (bytes[end].is_ascii_digit() || bytes[end] == b'.')
                {
                    end += 1;
                }
                let value = if end > digits {
                    raw[..end].parse::<f32>().unwrap_or(0.0)
                } else {
                    0.0
                };
                return Some(value.max(0.0));
            }
        }
        parent = doc.nodes[id.0].parent;
    }
    None
}

#[derive(Clone, Copy)]
struct DeclarationContext {
    units: UnitContext,
    color: CssColor,
}

// The text color is independent of other paint declarations. Its own
// currentColor (even inside a nested color-mix) means the inherited color.
// Use the same layer boundaries as the main pass without cloning styles.
fn cascaded_color<'a>(
    style: &ComputedStyle,
    parent: &ComputedStyle,
    declarations: impl Iterator<Item = (&'a Declaration, Option<&'a MatchedDecl<'a>>)>,
    rollback_levels: &[(u8, u32)],
) -> CssColor {
    let mut color = parent.color;
    let mut ua = None;
    let mut layers = layers::Rollback::new(rollback_levels);
    for (decl, matched) in declarations {
        if !matches!(decl.property.as_str(), "color" | "all") {
            continue;
        }
        if let Some(m) = matched {
            if m.key.0 >= 1 {
                ua.get_or_insert(color);
            }
            layers.enter(m, || color);
        }
        let value = style.custom_props.substitute(&decl.value);
        let value = value.trim();
        if value.eq_ignore_ascii_case("revert-layer") {
            color = matched.and_then(|m| layers.before(m)).copied().or(ua).unwrap_or(parent.color);
        } else if value.eq_ignore_ascii_case("revert") {
            color = ua.unwrap_or(parent.color);
        } else if value.eq_ignore_ascii_case("initial") {
            color = wide::initial_color();
        } else if value.eq_ignore_ascii_case("inherit") || value.eq_ignore_ascii_case("unset") {
            color = parent.color;
        } else if decl.property == "color"
            && let Some(c) = parse_color_themed(value, parent.color, style.dark_color_scheme)
        {
            color = c;
        }
    }
    color
}

fn resolve_pseudo_unit_ctx(
    pseudo: &mut ComputedStyle,
    parent: &ComputedStyle,
    decls: &[&Declaration],
    parent_unit_ctx: UnitContext,
    viewport_dark_mode: bool,
) -> DeclarationContext {
    for decl in decls {
        if decl.property.starts_with("--") {
            continue;
        }
        match decl.property.as_str() {
            "direction" => {
                let value = pseudo.custom_props.substitute(&decl.value);
                pseudo.direction_rtl = match value.trim().to_ascii_lowercase().as_str() {
                    "rtl" => true,
                    "ltr" | "initial" => false,
                    "inherit" | "unset" | "revert" | "revert-layer" => parent.direction_rtl,
                    _ => pseudo.direction_rtl,
                };
            }
            "all" => {
                let value = pseudo.custom_props.substitute(&decl.value);
                let trimmed = value.trim();
                if trimmed.eq_ignore_ascii_case("initial") {
                    pseudo.font_size = 16.0;
                    pseudo.dark_color_scheme = false;
                    pseudo.color_scheme = ColorScheme::Normal;
                } else if trimmed.eq_ignore_ascii_case("inherit")
                    || trimmed.eq_ignore_ascii_case("unset")
                    || trimmed.eq_ignore_ascii_case("revert")
                    || trimmed.eq_ignore_ascii_case("revert-layer")
                {
                    pseudo.font_size = parent.font_size;
                    pseudo.dark_color_scheme = parent.dark_color_scheme;
                    pseudo.color_scheme = parent.color_scheme;
                }
            }
            "color-scheme" => {
                let val = pseudo.custom_props.substitute(&decl.value);
                let trimmed = val.trim();
                if trimmed.eq_ignore_ascii_case("inherit")
                    || trimmed.eq_ignore_ascii_case("unset")
                    || trimmed.eq_ignore_ascii_case("revert")
                    || trimmed.eq_ignore_ascii_case("revert-layer")
                {
                    pseudo.dark_color_scheme = parent.dark_color_scheme;
                    pseudo.color_scheme = parent.color_scheme;
                } else if trimmed.eq_ignore_ascii_case("initial") {
                    pseudo.dark_color_scheme = false;
                    pseudo.color_scheme = ColorScheme::Normal;
                } else if let Some(scheme) = ColorScheme::parse(trimmed) {
                    pseudo.color_scheme = scheme;
                    pseudo.dark_color_scheme = scheme.effective_dark(viewport_dark_mode);
                }
            }
            "font-size" => {
                let val = pseudo.custom_props.substitute(&decl.value);
                let trimmed = val.trim();
                if trimmed.eq_ignore_ascii_case("revert")
                    || trimmed.eq_ignore_ascii_case("revert-layer")
                {
                    pseudo.font_size = parent.font_size;
                } else if let Some(fs) = resolve_font_size(trimmed, parent_unit_ctx) {
                    pseudo.font_size = fs.clamp(0.0, 400.0);
                }
            }
            "font" => {
                let val = pseudo.custom_props.substitute(&decl.value);
                let trimmed = val.trim();
                if trimmed.eq_ignore_ascii_case("inherit")
                    || trimmed.eq_ignore_ascii_case("unset")
                    || trimmed.eq_ignore_ascii_case("revert")
                    || trimmed.eq_ignore_ascii_case("revert-layer")
                {
                    pseudo.font_size = parent.font_size;
                } else if trimmed.eq_ignore_ascii_case("initial") {
                    pseudo.font_size = 16.0;
                } else if let Some(parsed) =
                    parse_font_shorthand(trimmed, parent.font_weight, parent_unit_ctx)
                {
                    pseudo.font_size = parsed.font_size.clamp(0.0, 400.0);
                }
            }
            _ => {}
        }
    }
    DeclarationContext {
        units: UnitContext { font_size: pseudo.font_size, ..parent_unit_ctx },
        color: cascaded_color(pseudo, parent, decls.iter().map(|&d| (d, None)), &[]),
    }
}

fn resolve_font_size(val: &str, parent_ctx: UnitContext) -> Option<f32> {
    let lower = val.trim().to_ascii_lowercase();
    match lower.as_str() {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" | "initial" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some(parent_ctx.font_size / 1.2),
        "larger" => Some(parent_ctx.font_size * 1.2),
        "inherit" | "unset" => Some(parent_ctx.font_size),
        _ => parse_px(val, parent_ctx),
    }
}

fn parse_pseudo_content(val: &str, el: &ferrum_html::ElementData) -> Option<String> {
    let mut rest = val.trim();
    let mut result = String::new();
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix("attr(") {
            let (name, after) = body.split_once(')')?;
            result.push_str(el.get_attr(name.trim()).unwrap_or(""));
            rest = after.trim_start();
        } else if rest.starts_with('/') {
            // Alternative text is for accessibility and is not painted.
            break;
        } else {
            let (value, after) = crate::values::css_string(rest)?;
            result.push_str(&value);
            rest = after.trim_start();
        }
        if result.len() > 1024 * 1024 {return None;}
    }
    Some(result)
}

pub(crate) fn expand_box_4<T: Clone>(vals: &[T]) -> Option<[T; 4]> {
    let indices = match vals.len() {
        1 => [0, 0, 0, 0],
        2 => [0, 1, 0, 1],
        3 => [0, 1, 2, 1],
        4 => [0, 1, 2, 3],
        _ => return None,
    };
    Some(indices.map(|i| vals[i].clone()))
}

// A shorthand is invalid as a whole if any component is invalid. Dropping
// just one token can turn a single horizontal margin into four margins.
pub(crate) fn box_lengths(val: &str, ctx: UnitContext, max: usize, padding: bool) -> Option<Vec<LengthVal>> {
    let parts = split_top_level_spaces(val);
    if parts.is_empty() || parts.len() > max {
        return None;
    }
    parts.into_iter().map(|part| {
        let length = parse_length(part, ctx)?;
        match length {
            LengthVal::None => None,
            LengthVal::Auto if padding => None,
            LengthVal::Px(v) | LengthVal::Percent(v) if padding && v < 0. && !part.contains('(') => None,
            other if padding => Some(other.clamp_non_negative()),
            other => Some(other),
        }
    }).collect()
}

/// Physical side (`top`/`right`/`bottom`/`left`) of a logical block/inline
/// start/end edge for the element's writing mode and direction.
fn physical_side(block: bool, start: bool, wm: WritingMode, rtl: bool) -> &'static str {
    let vertical = wm.is_vertical();
    match (block, vertical) {
        // Inline axis is horizontal.
        (false, false) => match (rtl, start) {
            (false, true) => "left",
            (false, false) => "right",
            (true, true) => "right",
            (true, false) => "left",
        },
        // Inline axis is vertical; `direction: rtl` reverses it.
        (false, true) => match (rtl, start) {
            (false, true) => "top",
            (false, false) => "bottom",
            (true, true) => "bottom",
            (true, false) => "top",
        },
        // Block axis is vertical.
        (true, false) => {
            if start { "top" } else { "bottom" }
        }
        // Block axis is horizontal; `vertical-rl` flows right-to-left.
        (true, true) => {
            if wm.block_rtl() {
                if start { "right" } else { "left" }
            } else if start {
                "left"
            } else {
                "right"
            }
        }
    }
}

fn margin_side_prop(side: &str) -> &'static str {
    match side {
        "top" => "margin-top",
        "right" => "margin-right",
        "bottom" => "margin-bottom",
        _ => "margin-left",
    }
}

fn padding_side_prop(side: &str) -> &'static str {
    match side {
        "top" => "padding-top",
        "right" => "padding-right",
        "bottom" => "padding-bottom",
        _ => "padding-left",
    }
}

fn scroll_padding_side_prop(side: &str) -> &'static str {
    match side {
        "top" => "scroll-padding-top",
        "right" => "scroll-padding-right",
        "bottom" => "scroll-padding-bottom",
        _ => "scroll-padding-left",
    }
}

fn scroll_margin_side_prop(side: &str) -> &'static str {
    match side {
        "top" => "scroll-margin-top",
        "right" => "scroll-margin-right",
        "bottom" => "scroll-margin-bottom",
        _ => "scroll-margin-left",
    }
}

fn border_side_prop(side: &str, suffix: &str) -> &'static str {
    match (side, suffix) {
        ("top", "") => "border-top",
        ("right", "") => "border-right",
        ("bottom", "") => "border-bottom",
        ("left", "") => "border-left",
        ("top", "width") => "border-top-width",
        ("right", "width") => "border-right-width",
        ("bottom", "width") => "border-bottom-width",
        ("left", "width") => "border-left-width",
        ("top", "style") => "border-top-style",
        ("right", "style") => "border-right-style",
        ("bottom", "style") => "border-bottom-style",
        ("left", "style") => "border-left-style",
        ("top", "color") => "border-top-color",
        ("right", "color") => "border-right-color",
        ("bottom", "color") => "border-bottom-color",
        _ => "border-left-color",
    }
}

fn map_logical_prop(prop: &str, wm: WritingMode, rtl: bool) -> &str {
    let vertical = wm.is_vertical();
    match prop {
        "inline-size" => if vertical { "height" } else { "width" },
        "min-inline-size" => if vertical { "min-height" } else { "min-width" },
        "max-inline-size" => if vertical { "max-height" } else { "max-width" },
        "block-size" => if vertical { "width" } else { "height" },
        "min-block-size" => if vertical { "min-width" } else { "min-height" },
        "max-block-size" => if vertical { "max-width" } else { "max-height" },
        "margin-inline-start" => margin_side_prop(physical_side(false, true, wm, rtl)),
        "margin-inline-end" => margin_side_prop(physical_side(false, false, wm, rtl)),
        "margin-block-start" => margin_side_prop(physical_side(true, true, wm, rtl)),
        "margin-block-end" => margin_side_prop(physical_side(true, false, wm, rtl)),
        "padding-inline-start" => padding_side_prop(physical_side(false, true, wm, rtl)),
        "padding-inline-end" => padding_side_prop(physical_side(false, false, wm, rtl)),
        "padding-block-start" => padding_side_prop(physical_side(true, true, wm, rtl)),
        "padding-block-end" => padding_side_prop(physical_side(true, false, wm, rtl)),
        "inset-inline-start" => physical_side(false, true, wm, rtl),
        "inset-inline-end" => physical_side(false, false, wm, rtl),
        "inset-block-start" => physical_side(true, true, wm, rtl),
        "inset-block-end" => physical_side(true, false, wm, rtl),
        "scroll-padding-inline-start" => scroll_padding_side_prop(physical_side(false, true, wm, rtl)),
        "scroll-padding-inline-end" => scroll_padding_side_prop(physical_side(false, false, wm, rtl)),
        "scroll-padding-block-start" => scroll_padding_side_prop(physical_side(true, true, wm, rtl)),
        "scroll-padding-block-end" => scroll_padding_side_prop(physical_side(true, false, wm, rtl)),
        "scroll-margin-inline-start" => scroll_margin_side_prop(physical_side(false, true, wm, rtl)),
        "scroll-margin-inline-end" => scroll_margin_side_prop(physical_side(false, false, wm, rtl)),
        "scroll-margin-block-start" => scroll_margin_side_prop(physical_side(true, true, wm, rtl)),
        "scroll-margin-block-end" => scroll_margin_side_prop(physical_side(true, false, wm, rtl)),
        "border-inline-start" => border_side_prop(physical_side(false, true, wm, rtl), ""),
        "border-inline-end" => border_side_prop(physical_side(false, false, wm, rtl), ""),
        "border-block-start" => border_side_prop(physical_side(true, true, wm, rtl), ""),
        "border-block-end" => border_side_prop(physical_side(true, false, wm, rtl), ""),
        "border-inline-start-width" => border_side_prop(physical_side(false, true, wm, rtl), "width"),
        "border-inline-end-width" => border_side_prop(physical_side(false, false, wm, rtl), "width"),
        "border-block-start-width" => border_side_prop(physical_side(true, true, wm, rtl), "width"),
        "border-block-end-width" => border_side_prop(physical_side(true, false, wm, rtl), "width"),
        "border-inline-start-style" => border_side_prop(physical_side(false, true, wm, rtl), "style"),
        "border-inline-end-style" => border_side_prop(physical_side(false, false, wm, rtl), "style"),
        "border-block-start-style" => border_side_prop(physical_side(true, true, wm, rtl), "style"),
        "border-block-end-style" => border_side_prop(physical_side(true, false, wm, rtl), "style"),
        "border-inline-start-color" => border_side_prop(physical_side(false, true, wm, rtl), "color"),
        "border-inline-end-color" => border_side_prop(physical_side(false, false, wm, rtl), "color"),
        "border-block-start-color" => border_side_prop(physical_side(true, true, wm, rtl), "color"),
        "border-block-end-color" => border_side_prop(physical_side(true, false, wm, rtl), "color"),
        "overscroll-behavior-block" => if vertical { "overscroll-behavior-x" } else { "overscroll-behavior-y" },
        "overscroll-behavior-inline" => if vertical { "overscroll-behavior-y" } else { "overscroll-behavior-x" },
        _ => prop,
    }
}

/// Two-value logical shorthands expanded to their physical longhands.
/// The first item is the start side, the second the end side.
fn logical_shorthand_props(
    prop: &str,
    wm: WritingMode,
    rtl: bool,
) -> Option<(&'static str, &'static str)> {
    let vertical = wm.is_vertical();
    match prop {
        "margin-inline" => Some(if vertical {
            if rtl { ("margin-bottom", "margin-top") } else { ("margin-top", "margin-bottom") }
        } else if rtl {
            ("margin-right", "margin-left")
        } else {
            ("margin-left", "margin-right")
        }),
        "margin-block" => Some(if vertical {
            if wm.block_rtl() { ("margin-right", "margin-left") } else { ("margin-left", "margin-right") }
        } else {
            ("margin-top", "margin-bottom")
        }),
        "padding-inline" => Some(if vertical {
            if rtl { ("padding-bottom", "padding-top") } else { ("padding-top", "padding-bottom") }
        } else if rtl {
            ("padding-right", "padding-left")
        } else {
            ("padding-left", "padding-right")
        }),
        "padding-block" => Some(if vertical {
            if wm.block_rtl() { ("padding-right", "padding-left") } else { ("padding-left", "padding-right") }
        } else {
            ("padding-top", "padding-bottom")
        }),
        "inset-inline" => Some(if vertical {
            if rtl { ("bottom", "top") } else { ("top", "bottom") }
        } else if rtl {
            ("right", "left")
        } else {
            ("left", "right")
        }),
        "inset-block" => Some(if vertical {
            if wm.block_rtl() { ("right", "left") } else { ("left", "right") }
        } else {
            ("top", "bottom")
        }),
        "scroll-padding-inline" => Some(if vertical {
            if rtl {
                ("scroll-padding-bottom", "scroll-padding-top")
            } else {
                ("scroll-padding-top", "scroll-padding-bottom")
            }
        } else if rtl {
            ("scroll-padding-right", "scroll-padding-left")
        } else {
            ("scroll-padding-left", "scroll-padding-right")
        }),
        "scroll-padding-block" => Some(if vertical {
            if wm.block_rtl() {
                ("scroll-padding-right", "scroll-padding-left")
            } else {
                ("scroll-padding-left", "scroll-padding-right")
            }
        } else {
            ("scroll-padding-top", "scroll-padding-bottom")
        }),
        "scroll-margin-inline" => Some(if vertical {
            if rtl {
                ("scroll-margin-bottom", "scroll-margin-top")
            } else {
                ("scroll-margin-top", "scroll-margin-bottom")
            }
        } else if rtl {
            ("scroll-margin-right", "scroll-margin-left")
        } else {
            ("scroll-margin-left", "scroll-margin-right")
        }),
        "scroll-margin-block" => Some(if vertical {
            if wm.block_rtl() {
                ("scroll-margin-right", "scroll-margin-left")
            } else {
                ("scroll-margin-left", "scroll-margin-right")
            }
        } else {
            ("scroll-margin-top", "scroll-margin-bottom")
        }),
        _ => None,
    }
}

fn parse_scroll_padding_len(val: &str, ctx: UnitContext) -> Option<LengthVal> {
    if val.trim().eq_ignore_ascii_case("auto") {
        return Some(LengthVal::Auto);
    }
    let len = parse_length(val, ctx)?;
    match len {
        LengthVal::None => None,
        LengthVal::Auto => Some(LengthVal::Auto),
        LengthVal::Px(v) if v < 0.0 => None,
        LengthVal::Percent(v) if v < 0.0 => None,
        LengthVal::Calc { px, percent } if px < 0.0 || percent < 0.0 => None,
        other => Some(other),
    }
}

fn parse_scroll_margin_len(val: &str, ctx: UnitContext) -> Option<f32> {
    match parse_length(val, ctx)? {
        LengthVal::Px(v) => Some(v),
        LengthVal::Calc { px, percent } if percent == 0.0 => Some(px),
        LengthVal::Math(m) => m.resolve(0.0),
        LengthVal::Ch { fallback, .. } => Some(fallback),
        _ => None,
    }
}

fn build_webkit_pseudo_style(
    base: &ComputedStyle,
    decls: &[&Declaration],
    unit_ctx: UnitContext,
    viewport_dark_mode: bool,
) -> Option<ComputedStyle> {
    if decls.is_empty() {
        return None;
    }
    let mut st = ComputedStyle::inherit_from(base);
    st.custom_props
        .cascade(decls.iter().filter(|d| d.property.starts_with("--"))
            .map(|d| (d.property.as_str(), d.value.as_str())));
    let ctx = resolve_pseudo_unit_ctx(&mut st, base, decls, unit_ctx, viewport_dark_mode);
    for decl in decls {
        if decl.property.starts_with("--") {
            continue;
        }
        let val = st.custom_props.substitute(&decl.value);
        apply_declaration(&mut st, base, &decl.property, val.trim(), ctx, unit_ctx);
    }
    st.finish_line_height();
    finalize_box_paint(&mut st);
    Some(st)
}

fn apply_declaration(
    st: &mut ComputedStyle,
    parent: &ComputedStyle,
    prop: &str,
    val: &str,
    context: DeclarationContext,
    parent_ctx: UnitContext,
) {
    let mapped_prop = map_logical_prop(prop, st.writing_mode, st.direction_rtl);
    if let Some((first, second)) =
        logical_shorthand_props(mapped_prop, st.writing_mode, st.direction_rtl)
    {
        let parts = split_top_level_spaces(val);
        let (a, b) = match parts.as_slice() {
            [only] => (*only, *only),
            [first_val, second_val] => (*first_val, *second_val),
            _ => return,
        };
        apply_declaration(st, parent, first, a, context, parent_ctx);
        apply_declaration(st, parent, second, b, context, parent_ctx);
        return;
    }
    let prop = crate::shorthand::canonical_property_alias(mapped_prop);
    if val.eq_ignore_ascii_case("inherit")
        || val.eq_ignore_ascii_case("initial")
        || val.eq_ignore_ascii_case("unset")
        || val.eq_ignore_ascii_case("revert")
        || val.eq_ignore_ascii_case("revert-layer")
    {
        wide::apply(st, parent, prop, val);
        return;
    }

    let motion_prop = prop.strip_prefix("-webkit-").unwrap_or(prop);
    if motion_prop == "animation" || motion_prop == "transition"
        || motion_prop.starts_with("animation-") || motion_prop.starts_with("transition-")
    {
        let declarations = st
            .motion
            .get_or_insert_with(|| std::sync::Arc::new(crate::motion::Declarations::default()));
        std::sync::Arc::make_mut(declarations).set(motion_prop, val);
        return;
    }
    let DeclarationContext { units: ctx, color: cc } = context;
    let dark = st.dark_color_scheme;

    match prop {
        "view-transition-name" => {
            let s = val.trim();
            st.view_transition_name = if s.eq_ignore_ascii_case("none") {
                None
            } else if s.eq_ignore_ascii_case("auto") {
                Some("auto".into())
            } else if crate::timeline::is_css_ident(s) {
                Some(s.to_owned())
            } else {
                st.view_transition_name.clone()
            };
        }
        "view-transition-class" => {
            let s = val.trim();
            st.view_transition_class = if s.eq_ignore_ascii_case("none") {
                Vec::new()
            } else {
                split_top_level_spaces(s)
                    .into_iter()
                    .filter(|t| crate::timeline::is_css_ident(*t))
                    .map(str::to_owned)
                    .collect()
            };
        }
        "scroll-timeline-name" | "view-timeline-name" => {
            let s = val.trim();
            let parsed = if s.eq_ignore_ascii_case("none") {
                None
            } else {
                s.split(',').next().map(|n| n.trim().to_owned())
            };
            if prop == "scroll-timeline-name" {
                st.scroll_timeline_name = parsed;
            } else {
                st.view_timeline_name = parsed;
            }
        }
        "scroll-timeline-axis" | "view-timeline-axis" => {
            let axis = val
                .split(',')
                .next()
                .and_then(crate::timeline::TimelineAxis::parse)
                .unwrap_or(crate::timeline::TimelineAxis::Block);
            if prop == "scroll-timeline-axis" {
                st.scroll_timeline_axis = axis;
            } else {
                st.view_timeline_axis = axis;
            }
        }
        "view-timeline-inset" => {
            if let Some(inset) = crate::timeline::parse_inset_value(val, ctx) {
                st.view_timeline_inset = inset;
            }
        }
        "scroll-timeline" => {
            if let Some((name, axis)) = crate::timeline::parse_scroll_timeline_shorthand(val) {
                st.scroll_timeline_name = name;
                st.scroll_timeline_axis = axis;
            }
        }
        "view-timeline" => {
            if let Some((name, axis, inset)) =
                crate::timeline::parse_view_timeline_shorthand(val, ctx)
            {
                st.view_timeline_name = name;
                st.view_timeline_axis = axis;
                st.view_timeline_inset = inset;
            }
        }
        "container" | "container-type" | "container-name" => crate::container::apply(st, prop, val),
        "content" => {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("normal") || trimmed.eq_ignore_ascii_case("none") {
                st.content_url = None;
            } else if let Some(url) = extract_css_url(trimmed) {
                st.content_url = Some(url);
            }
        }
        "display" => {
            if let Some(d) = Display::parse(val) {
                st.display = d;
            }
        }
        "unicode-bidi" => {
            st.unicode_bidi = match ascii_lower(val.trim()).as_ref() {
                "normal" => UnicodeBidi::Normal,
                "embed" => UnicodeBidi::Embed,
                "isolate" => UnicodeBidi::Isolate,
                "bidi-override" => UnicodeBidi::BidiOverride,
                "isolate-override" => UnicodeBidi::IsolateOverride,
                "plaintext" => UnicodeBidi::Plaintext,
                _ => st.unicode_bidi,
            };
        }
        "reading-flow" => {
            st.reading_flow = match ascii_lower(val).as_ref() {
                "normal" => ReadingFlow::Normal,
                "flex-visual" => ReadingFlow::FlexVisual,
                "flex-flow" => ReadingFlow::FlexFlow,
                "grid-rows" => ReadingFlow::GridRows,
                "grid-columns" => ReadingFlow::GridColumns,
                "grid-order" => ReadingFlow::GridOrder,
                "source-order" => ReadingFlow::SourceOrder,
                _ => st.reading_flow,
            };
        }
        "reading-order" => {
            if let Ok(n) = val.parse::<i32>() {
                st.reading_order = n;
            } else if let Some(n) = crate::values::math::number(val, ctx) && n.is_finite() {
                st.reading_order = n.round() as i32;
            }
        }
        "box-sizing" => {
            if val.eq_ignore_ascii_case("border-box") {
                st.box_sizing = BoxSizing::BorderBox;
            } else if val.eq_ignore_ascii_case("content-box")
                || val.eq_ignore_ascii_case("initial")
                || val.eq_ignore_ascii_case("unset")
            {
                st.box_sizing = BoxSizing::ContentBox;
            }
        }
        "position" => {
            st.position = match ascii_lower(val).as_ref() {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => st.position,
            };
        }
        "top" | "inset-block-start" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.top = LengthVal::Auto;
            } else if let Some(l) = parse_length(val, ctx) {
                st.top = l;
            }
        }
        "right" | "inset-inline-end" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.right = LengthVal::Auto;
            } else if let Some(l) = parse_length(val, ctx) {
                st.right = l;
            }
        }
        "bottom" | "inset-block-end" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.bottom = LengthVal::Auto;
            } else if let Some(l) = parse_length(val, ctx) {
                st.bottom = l;
            }
        }
        "left" | "inset-inline-start" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.left = LengthVal::Auto;
            } else if let Some(l) = parse_length(val, ctx) {
                st.left = l;
            }
        }
        "isolation" => st.isolate = val.eq_ignore_ascii_case("isolate"),
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            let low = ascii_lower(val.trim());
            if low == "none" {
                st.has_backdrop_filter = false;
                st.backdrop_filters = None;
            } else if let Some(filters) = crate::effects::parse(val, cc, ctx) {
                st.has_backdrop_filter = true;
                st.backdrop_filters = Some(filters);
            } else if extract_css_url(val).is_some() {
                // `url()` references are not resolved yet; keep the stacking
                // context flag without painting a filter chain.
                st.has_backdrop_filter = true;
                st.backdrop_filters = None;
            }
        }
        "clip" => {
            let low = ascii_lower(val.trim());
            if low == "auto" {
                st.clip_rect = None;
            } else if let Some(inner) = low.strip_prefix("rect(").and_then(|s| s.strip_suffix(')')) {
                let parts: Vec<&str> = if inner.contains(',') {
                    inner.split(',').map(str::trim).collect()
                } else {
                    split_top_level_spaces(inner)
                };
                if parts.len() == 4 {
                    let parsed: Option<Vec<LengthVal>> =
                        parts.iter().map(|p| parse_length(p, ctx)).collect();
                    if let Some(vals) = parsed
                        && let Ok(arr) = <[LengthVal; 4]>::try_from(vals)
                    {
                        st.clip_rect = Some(Box::new(arr));
                    }
                }
            }
        }
        "clip-path" | "-webkit-clip-path" => {
            let low = ascii_lower(val.trim());
            if low == "none" {
                st.has_clip_path = false;
                st.clip_inset = None;
                st.clip_path = None;
            } else if let Some(cp) = parse_clip_path(&low, ctx) {
                st.has_clip_path = true;
                st.clip_inset = cp.as_inset().map(Box::new);
                st.clip_path = Some(Box::new(cp));
            } else if extract_css_url(val).is_some()
                || split_top_level_spaces(&low).iter().any(|t| {
                    matches!(
                        *t,
                        "margin-box"
                            | "border-box"
                            | "padding-box"
                            | "content-box"
                            | "fill-box"
                            | "stroke-box"
                            | "view-box"
                    ) || t.starts_with("inset(")
                        || t.starts_with("circle(")
                        || t.starts_with("ellipse(")
                        || t.starts_with("polygon(")
                        || t.starts_with("path(")
                        || t.starts_with("rect(")
                        || t.starts_with("xywh(")
                        || t.starts_with("shape(")
                })
            {
                st.has_clip_path = true;
                st.clip_inset = None;
                st.clip_path = None;
            }
        }
        "mix-blend-mode" => {
            let low = ascii_lower(val.trim());
            if low == "normal" {
                st.mix_blend_mode_non_normal = false;
            } else if matches!(
                low.as_ref(),
                "multiply"
                    | "screen"
                    | "overlay"
                    | "darken"
                    | "lighten"
                    | "color-dodge"
                    | "color-burn"
                    | "hard-light"
                    | "soft-light"
                    | "difference"
                    | "exclusion"
                    | "hue"
                    | "saturation"
                    | "color"
                    | "luminosity"
                    | "plus-darker"
                    | "plus-lighter"
            ) {
                st.mix_blend_mode_non_normal = true;
            }
        }
        "perspective" | "-webkit-perspective" => {
            let low = ascii_lower(val.trim());
            if low == "none" {
                st.has_perspective = false;
            } else if let Some(px) = parse_px(val, ctx)
                && px.is_finite()
                && px >= 0.0
            {
                st.has_perspective = true;
            }
        }
        "transform-style" | "-webkit-transform-style" => {
            let low = ascii_lower(val.trim());
            if low == "preserve-3d" {
                st.preserve_3d = true;
            } else if low == "flat" {
                st.preserve_3d = false;
            }
        }
        "contain" => {
            let low = ascii_lower(val.trim());
            if low == "none" {
                st.contain_layout = false;
                st.contain_paint = false;
            } else if low == "strict" || low == "content" {
                st.contain_layout = true;
                st.contain_paint = true;
            } else {
                let toks: Vec<&str> = low.split_ascii_whitespace().collect();
                if !toks.is_empty()
                    && toks.iter().all(|&t| {
                        matches!(t, "size" | "inline-size" | "layout" | "style" | "paint")
                    })
                {
                    st.contain_layout = toks.contains(&"layout");
                    st.contain_paint = toks.contains(&"paint");
                }
            }
        }
        "will-change" => {
            let low = ascii_lower(val.trim());
            if low == "auto" {
                st.will_change_stacking = false;
                st.will_change_containing_block = false;
            } else {
                let mut stacking = false;
                let mut cb = false;
                let mut valid = false;
                for part in low.split(',') {
                    let tok = part.trim();
                    if tok.is_empty() {
                        continue;
                    }
                    valid = true;
                    match tok {
                        "transform"
                        | "-webkit-transform"
                        | "translate"
                        | "rotate"
                        | "scale"
                        | "filter"
                        | "-webkit-filter"
                        | "backdrop-filter"
                        | "-webkit-backdrop-filter"
                        | "perspective"
                        | "-webkit-perspective"
                        | "transform-style"
                        | "-webkit-transform-style"
                        | "contain" => {
                            stacking = true;
                            cb = true;
                        }
                        "opacity"
                        | "z-index"
                        | "isolation"
                        | "mix-blend-mode"
                        | "clip-path"
                        | "-webkit-clip-path"
                        | "mask"
                        | "mask-image"
                        | "-webkit-mask"
                        | "-webkit-mask-image"
                        | "position"
                        | "offset-path"
                        | "offset" => {
                            stacking = true;
                        }
                        _ => {}
                    }
                }
                if valid {
                    st.will_change_stacking = stacking;
                    st.will_change_containing_block = cb;
                }
            }
        }
        name @ ("transform" | "-webkit-transform" | "translate" | "rotate" | "scale") => {
            if let Some(list) = crate::transform::List::parse(name, val, ctx) {
                st.transforms.set(name, list);
            }
        }
        "transform-origin" | "-webkit-transform-origin" => st.transforms.set_origin(val, ctx),
        "inset" => {
            let Some(parts) = box_lengths(val, ctx, 4, false) else { return };
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.top = t;
                st.right = r;
                st.bottom = b;
                st.left = l;
            }
        }
        "inset-inline" => {
            let Some(parts) = box_lengths(val, ctx, 2, false) else { return };
            if let Some(first) = parts.first() {
                let end = parts.get(1).unwrap_or(first);
                st.left = if st.direction_rtl { end } else { first }.clone();
                st.right = if st.direction_rtl { first } else { end }.clone();
            }
        }
        "inset-block" => {
            let Some(parts) = box_lengths(val, ctx, 2, false) else { return };
            if let Some(first) = parts.first() {
                st.top = first.clone();
                st.bottom = parts.get(1).unwrap_or(first).clone();
            }
        }
        "z-index" => {
            let low = ascii_lower(val.trim());
            if low == "auto" {
                st.z_index = 0;
                st.has_z_index = false;
            } else if let Ok(z) = low.parse::<i32>() {
                st.z_index = z;
                st.has_z_index = true;
            } else if low.contains('(')
                && let Some(n) = crate::values::parse_number(val, ctx)
                && n.is_finite()
            {
                st.z_index = n.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
                st.has_z_index = true;
            }
        }
        "float" => {
            st.float = match ascii_lower(val).as_ref() {
                "left" => FloatMode::Left,
                "right" => FloatMode::Right,
                "inline-start" => {
                    if st.direction_rtl {
                        FloatMode::Right
                    } else {
                        FloatMode::Left
                    }
                }
                "inline-end" => {
                    if st.direction_rtl {
                        FloatMode::Left
                    } else {
                        FloatMode::Right
                    }
                }
                "none" => FloatMode::None,
                "inherit" => parent.float,
                _ => st.float,
            };
        }
        "clear" => {
            st.clear = match ascii_lower(val).as_ref() {
                "left" => ClearMode::Left,
                "right" => ClearMode::Right,
                "inline-start" => {
                    if st.direction_rtl {
                        ClearMode::Right
                    } else {
                        ClearMode::Left
                    }
                }
                "inline-end" => {
                    if st.direction_rtl {
                        ClearMode::Left
                    } else {
                        ClearMode::Right
                    }
                }
                "both" => ClearMode::Both,
                "none" => ClearMode::None,
                _ => st.clear,
            };
        }
        "width" | "inline-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, false, false) {
                st.width = len;
                st.width_intrinsic = intr;
                st.set_sizing_fn("width", fn_arg);
            }
        }
        "min-width" | "min-inline-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, false, false) {
                st.min_width = len;
                st.min_width_intrinsic = intr;
                st.set_sizing_fn("min-width", fn_arg);
            }
        }
        "max-width" | "max-inline-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, true, false) {
                st.max_width = len;
                st.max_width_intrinsic = intr;
                st.set_sizing_fn("max-width", fn_arg);
            }
        }
        "height" | "block-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, false, false) {
                st.height = len;
                st.height_intrinsic = intr;
                st.set_sizing_fn("height", fn_arg);
            }
        }
        "min-height" | "min-block-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, false, false) {
                st.min_height = len;
                st.min_height_intrinsic = intr;
                st.set_sizing_fn("min-height", fn_arg);
            }
        }
        "max-height" | "max-block-size" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, true, false) {
                st.max_height = len;
                st.max_height_intrinsic = intr;
                st.set_sizing_fn("max-height", fn_arg);
            }
        }
        "max-size" => {
            let toks = split_top_level_spaces(val);
            if let [first, rest @ ..] = toks.as_slice()
                && rest.len() <= 1
                && let Some((w_len, w_intr, w_fn)) = parse_sizing_prop(first, ctx, true, false)
                && let Some((h_len, h_intr, h_fn)) = rest
                    .first()
                    .map_or_else(|| Some((w_len.clone(), w_intr, w_fn.clone())), |s| {
                        parse_sizing_prop(s, ctx, true, false)
                    })
            {
                st.max_width = w_len;
                st.max_width_intrinsic = w_intr;
                st.set_sizing_fn("max-width", w_fn);
                st.max_height = h_len;
                st.max_height_intrinsic = h_intr;
                st.set_sizing_fn("max-height", h_fn);
            }
        }
        "margin" => {
            let Some(parts) = box_lengths(val, ctx, 4, false) else { return };
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.margin_top = t;
                st.margin_right = r;
                st.margin_bottom = b;
                st.margin_left = l;
            }
        }
        "margin-top" | "margin-block-start" => {
            if let Some(l) = parse_length(val, ctx) {
                st.margin_top = l;
            }
        }
        "margin-right" | "margin-inline-end" => {
            if let Some(l) = parse_length(val, ctx) {
                st.margin_right = l;
            }
        }
        "margin-bottom" | "margin-block-end" => {
            if let Some(l) = parse_length(val, ctx) {
                st.margin_bottom = l;
            }
        }
        "margin-left" | "margin-inline-start" => {
            if let Some(l) = parse_length(val, ctx) {
                st.margin_left = l;
            }
        }
        "margin-inline" => {
            let Some(parts) = box_lengths(val, ctx, 2, false) else { return };
            if let Some(first) = parts.first() {
                let end = parts.get(1).unwrap_or(first);
                st.margin_left = if st.direction_rtl { end } else { first }.clone();
                st.margin_right = if st.direction_rtl { first } else { end }.clone();
            }
        }
        "margin-block" => {
            let Some(parts) = box_lengths(val, ctx, 2, false) else { return };
            if let Some(first) = parts.first() {
                st.margin_top = first.clone();
                st.margin_bottom = parts.get(1).unwrap_or(first).clone();
            }
        }
        "padding" => {
            let Some(parts) = box_lengths(val, ctx, 4, true) else { return };
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.padding_top = t;
                st.padding_right = r;
                st.padding_bottom = b;
                st.padding_left = l;
            }
        }
        "padding-top" | "padding-block-start" => {
            if let Some(l) = parse_nonneg_padding(val, ctx) {
                st.padding_top = l;
            }
        }
        "padding-right" | "padding-inline-end" => {
            if let Some(l) = parse_nonneg_padding(val, ctx) {
                st.padding_right = l;
            }
        }
        "padding-bottom" | "padding-block-end" => {
            if let Some(l) = parse_nonneg_padding(val, ctx) {
                st.padding_bottom = l;
            }
        }
        "padding-left" | "padding-inline-start" => {
            if let Some(l) = parse_nonneg_padding(val, ctx) {
                st.padding_left = l;
            }
        }
        "padding-inline" => {
            let Some(parts) = box_lengths(val, ctx, 2, true) else { return };
            if let Some(first) = parts.first() {
                let end = parts.get(1).unwrap_or(first);
                st.padding_left = if st.direction_rtl { end } else { first }.clone();
                st.padding_right = if st.direction_rtl { first } else { end }.clone();
            }
        }
        "padding-block" => {
            let Some(parts) = box_lengths(val, ctx, 2, true) else { return };
            if let Some(first) = parts.first() {
                st.padding_top = first.clone();
                st.padding_bottom = parts.get(1).unwrap_or(first).clone();
            }
        }
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => {
            let low = ascii_lower(val.trim());
            let url = if low == "none" {
                None
            } else {
                extract_css_url(val)
            };
            st.has_mask_image = low != "none"
                && (url.is_some() || low.contains("url(") || low.contains("gradient("));
            st.mask_gradients = if !low.contains("url(") && low.contains("gradient(") {
                parse_layers(val, cc, dark, ctx)
            } else {
                None
            };
            st.mask_image_url = url;
        }
        "border" => {
            let (raw_w, style, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width = [raw_w; 4];
            st.border_styles = [style; 4];
            st.border_current_color = [col.is_none(); 4];
            let c = col.unwrap_or(cc);
            st.border_top_color = c;
            st.border_right_color = c;
            st.border_bottom_color = c;
            st.border_left_color = c;
        }
        "border-top" | "border-block-start" => {
            let (raw_w, style, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[0] = raw_w;
            st.border_styles[0] = style;
            st.border_current_color[0] = col.is_none();
            st.border_top_color = col.unwrap_or(cc);
        }
        "border-right" | "border-inline-end" => {
            let (raw_w, style, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[1] = raw_w;
            st.border_styles[1] = style;
            st.border_current_color[1] = col.is_none();
            st.border_right_color = col.unwrap_or(cc);
        }
        "border-bottom" | "border-block-end" => {
            let (raw_w, style, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[2] = raw_w;
            st.border_styles[2] = style;
            st.border_current_color[2] = col.is_none();
            st.border_bottom_color = col.unwrap_or(cc);
        }
        "border-left" | "border-inline-start" => {
            let (raw_w, style, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[3] = raw_w;
            st.border_styles[3] = style;
            st.border_current_color[3] = col.is_none();
            st.border_left_color = col.unwrap_or(cc);
        }
        "border-width" => {
            let parts: Vec<f32> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_border_width_token(p, ctx))
                .collect();
            if let Some(ws) = expand_box_4(&parts) {
                st.raw_border_width = ws;
            }
        }
        "border-top-width" => {
            if let Some(w) = parse_border_width_token(val, ctx) {
                st.raw_border_width[0] = w;
            }
        }
        "border-right-width" => {
            if let Some(w) = parse_border_width_token(val, ctx) {
                st.raw_border_width[1] = w;
            }
        }
        "border-bottom-width" => {
            if let Some(w) = parse_border_width_token(val, ctx) {
                st.raw_border_width[2] = w;
            }
        }
        "border-left-width" => {
            if let Some(w) = parse_border_width_token(val, ctx) {
                st.raw_border_width[3] = w;
            }
        }
        "border-color" => {
            let parts: Option<Vec<_>> = split_top_level_spaces(val)
                .into_iter()
                .map(|p| parse_color_themed(p, cc, dark).map(|c| (c, p.eq_ignore_ascii_case("currentcolor"))))
                .collect();
            if let Some(values) = parts.and_then(|p| expand_box_4(&p)) {
                st.border_current_color = values.map(|(_, current)| current);
                let [t, r, b, l] = values.map(|(color, _)| color);
                st.border_top_color = t;
                st.border_right_color = r;
                st.border_bottom_color = b;
                st.border_left_color = l;
            }
        }
        "border-top-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_top_color = parent.border_top_color;
                st.border_current_color[0] = parent.border_current_color[0];
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_top_color = c;
                st.border_current_color[0] = val.eq_ignore_ascii_case("currentcolor");
            }
        }
        "border-right-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_right_color = parent.border_right_color;
                st.border_current_color[1] = parent.border_current_color[1];
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_right_color = c;
                st.border_current_color[1] = val.eq_ignore_ascii_case("currentcolor");
            }
        }
        "border-bottom-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_bottom_color = parent.border_bottom_color;
                st.border_current_color[2] = parent.border_current_color[2];
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_bottom_color = c;
                st.border_current_color[2] = val.eq_ignore_ascii_case("currentcolor");
            }
        }
        "border-left-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_left_color = parent.border_left_color;
                st.border_current_color[3] = parent.border_current_color[3];
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_left_color = c;
                st.border_current_color[3] = val.eq_ignore_ascii_case("currentcolor");
            }
        }
        "border-style" => {
            let parts: Vec<BorderStyle> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(parse_border_style_token)
                .collect();
            if let Some(styles) = expand_box_4(&parts) {
                st.border_styles = styles;
            }
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            if let Some(style) = parse_border_style_token(val) {
                let index = match prop {
                    "border-top-style" => 0,
                    "border-right-style" => 1,
                    "border-bottom-style" => 2,
                    _ => 3,
                };
                st.border_styles[index] = style;
            }
        }
        "border-radius" => {
            if let Some(r) = parse_border_radius_lengths(val, ctx) {
                st.set_border_radius(r);
            }
        }
        "border-top-left-radius" => {
            if let Some(r) = parse_single_border_radius_length(val, ctx) {
                st.set_border_radius_corner(0, r);
            }
        }
        "border-top-right-radius" => {
            if let Some(r) = parse_single_border_radius_length(val, ctx) {
                st.set_border_radius_corner(1, r);
            }
        }
        "border-bottom-right-radius" => {
            if let Some(r) = parse_single_border_radius_length(val, ctx) {
                st.set_border_radius_corner(2, r);
            }
        }
        "border-bottom-left-radius" => {
            if let Some(r) = parse_single_border_radius_length(val, ctx) {
                st.set_border_radius_corner(3, r);
            }
        }
        "fill-opacity" | "stroke-opacity" | "stroke-width" | "stroke-linecap"
        | "stroke-dashoffset" | "stroke-dasharray" | "fill-rule" | "text-anchor"
        | "dominant-baseline" => {
            vector::apply(st, prop, val, ctx)
        }
        "fill" | "stroke" => {
            let trimmed = val.trim();
            if trimmed
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("url("))
                && let Some((_, end)) = parse_url_fn_at(trimmed)
            {
                let rest = trimmed[end..].trim();
                let rest_valid = rest.is_empty()
                    || rest.eq_ignore_ascii_case("none")
                    || rest.eq_ignore_ascii_case("currentcolor")
                    || parse_color_themed(rest, cc, dark).is_some();
                if rest_valid {
                    if prop == "fill" {
                        st.fill = SvgPaint::Unspecified;
                        st.set_fill_url(Some(trimmed.to_owned()));
                    } else {
                        st.stroke = SvgPaint::Unspecified;
                        st.set_stroke_url(Some(trimmed.to_owned()));
                    }
                }
            } else {
                let value = if trimmed.eq_ignore_ascii_case("none") {
                    Some(SvgPaint::Color(CssColor::TRANSPARENT))
                } else if trimmed.eq_ignore_ascii_case("currentcolor") {
                    Some(SvgPaint::CurrentColor)
                } else if trimmed.eq_ignore_ascii_case("initial") {
                    Some(SvgPaint::Color(if prop == "fill" {
                        CssColor::BLACK
                    } else {
                        CssColor::TRANSPARENT
                    }))
                } else {
                    parse_color_themed(trimmed, cc, dark).map(SvgPaint::Color)
                };
                if let Some(paint) = value {
                    if prop == "fill" {
                        st.fill = paint;
                        st.set_fill_url(None);
                    } else {
                        st.stroke = paint;
                        st.set_stroke_url(None);
                    }
                }
            }
        }
        "color" => {
            if val.eq_ignore_ascii_case("currentcolor") {
                st.color = parent.color;
                st.own_text_props &= !text_prop_bits::COLOR;
            } else if let Some(c) = parse_color_themed(val, parent.color, dark) {
                st.color = c;
                st.own_text_props |= text_prop_bits::COLOR;
            }
        }
        "background-color" => {
            if val.eq_ignore_ascii_case("initial") || val.eq_ignore_ascii_case("unset") {
                st.background_color = CssColor::TRANSPARENT;
                st.background_authored = true;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.background_color = c;
                st.background_authored = true;
            }
        }
        "background-image" => {
            if val.eq_ignore_ascii_case("none") {
                st.background_gradient = None;
                st.background_image_url = None;
                st.background_layers.clear();
            } else {
                let parts = crate::values::split_top_level_commas(val);
                let prev_layers = std::mem::take(&mut st.background_layers);
                let mut parsed_images = Vec::with_capacity(parts.len());
                let mut first_url: Option<String> = None;
                for part in &parts {
                    let img = parse_bg_layer_image(part, cc, dark, ctx);
                    if first_url.is_none()
                        && let BackgroundLayerImage::Url(ref u) = img
                    {
                        first_url = Some(u.clone());
                    }
                    parsed_images.push(img);
                }
                let grads = parse_layers(val, cc, dark, ctx);
                if parts.len() > 1 {
                    let mut layers = Vec::with_capacity(parsed_images.len());
                    for (i, image) in parsed_images.into_iter().enumerate() {
                        let base = if !prev_layers.is_empty() {
                            let p = &prev_layers[i % prev_layers.len()];
                            BackgroundLayer {
                                image,
                                pos_x: p.pos_x,
                                pos_y: p.pos_y,
                                size: p.size,
                                pattern: p.pattern,
                                fixed: p.fixed,
                            }
                        } else {
                            BackgroundLayer {
                                image,
                                pos_x: st.background_pos_x,
                                pos_y: st.background_pos_y,
                                size: st.background_size,
                                pattern: st.background_pattern,
                                fixed: st.background_fixed,
                            }
                        };
                        layers.push(base);
                    }
                    st.background_layers = layers;
                    st.background_gradient = grads;
                    st.background_image_url = first_url;
                } else if let Some(grad) = grads {
                    st.background_gradient = Some(grad);
                    st.background_image_url = first_url;
                } else if let Some(url) = first_url {
                    st.background_gradient = None;
                    st.background_image_url = Some(url);
                }
            }
        }
        "background-repeat" => {
            let Some(modes) = crate::values::split_top_level_commas(val).into_iter()
                .map(background::repeat).collect::<Option<Vec<_>>>() else { return };
            let Some(&first) = modes.first() else { return };
            st.background_pattern.repeat = first;
            if !st.background_layers.is_empty() || modes.len() > 1 {
                ensure_bg_layer_slots(st, modes.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    layer.pattern.repeat = modes[i % modes.len()];
                }
            }
        }
        "background-origin" | "background-clip" | "-webkit-background-clip" => {
            let origin = prop == "background-origin";
            if !origin && val.eq_ignore_ascii_case("text") {
                st.background_clip_text = true;
                return;
            }
            let Some(boxes) = crate::values::split_top_level_commas(val).into_iter()
                .map(background::visual_box).collect::<Option<Vec<_>>>() else { return };
            let Some(&first) = boxes.first() else { return };
            if origin {
                st.background_pattern.origin = first;
            } else {
                st.background_clip_text = false;
                st.background_pattern.clip = first;
            }
            if !st.background_layers.is_empty() || boxes.len() > 1 {
                ensure_bg_layer_slots(st, boxes.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    let area = boxes[i % boxes.len()];
                    if origin { layer.pattern.origin = area; } else { layer.pattern.clip = area; }
                }
            }
        }
        "background-size" => {
            let parts = crate::values::split_top_level_commas(val);
            let sizes: Vec<BgSize> = parts
                .iter()
                .filter_map(|p| parse_background_size_tokens(p, ctx))
                .collect();
            if let Some(&first) = sizes.first() {
                st.background_size = first;
            }
            if !sizes.is_empty() && (!st.background_layers.is_empty() || sizes.len() > 1) {
                ensure_bg_layer_slots(st, sizes.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    layer.size = sizes[i % sizes.len()];
                }
            }
        }
        "background-attachment" => {
            let parts = crate::values::split_top_level_commas(val);
            let flags: Vec<bool> = parts
                .iter()
                .map(|p| p.trim().eq_ignore_ascii_case("fixed"))
                .collect();
            if let Some(&first) = flags.first() {
                st.background_fixed = first;
            }
            if !flags.is_empty() && (!st.background_layers.is_empty() || flags.len() > 1) {
                ensure_bg_layer_slots(st, flags.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    layer.fixed = flags[i % flags.len()];
                }
            }
        }
        "background" => {
            if val.eq_ignore_ascii_case("none")
                || val.eq_ignore_ascii_case("transparent")
                || val.eq_ignore_ascii_case("initial")
                || val.eq_ignore_ascii_case("unset")
            {
                st.background_color = CssColor::TRANSPARENT;
                st.background_authored = true;
                st.background_gradient = None;
                st.background_image_url = None;
                st.background_layers.clear();
                st.background_pattern = BgPattern::default();
                st.background_clip_text = false;
                st.background_fixed = false;
                st.background_size = BgSize::Auto;
                st.background_pos_x = BgPos::Ratio(0.0);
                st.background_pos_y = BgPos::Ratio(0.0);
            } else {
                // CSS2.1 §14.2.1: reject `background:` shorthand containing >1 color (e.g. `background: red pink`)
                let (full_left, full_right) = split_top_level_slash(val);
                let mut toks = split_top_level_spaces(full_left);
                if let Some(r) = full_right {
                    toks.extend(split_top_level_spaces(r));
                }
                let mut found_color: Option<CssColor> = None;
                let mut color_count = 0usize;
                for tok in &toks {
                    let clean = tok.trim_end_matches(',');
                    if !clean.is_empty()
                        && let Some(c) = parse_color_themed(clean, cc, dark)
                    {
                        found_color = Some(c);
                        color_count += 1;
                    }
                }
                if color_count > 1 {
                    return;
                }
                let raw_layers = crate::values::split_top_level_commas(val);
                let Some(patterns) = raw_layers.iter().map(|layer| background::shorthand(layer))
                    .collect::<Option<Vec<_>>>() else { return };
                // Shorthand resets unspecified sub-properties to initial values
                st.background_color = CssColor::TRANSPARENT;
                st.background_authored = true;
                st.background_gradient = None;
                st.background_image_url = None;
                st.background_layers.clear();
                st.background_pattern = patterns.first().copied().unwrap_or_default();
                st.background_clip_text = false;
                st.background_fixed = false;
                st.background_size = BgSize::Auto;
                st.background_pos_x = BgPos::Ratio(0.0);
                st.background_pos_y = BgPos::Ratio(0.0);

                let first_layer = raw_layers.first().copied().unwrap_or(val);
                if split_top_level_spaces(first_layer)
                    .iter()
                    .any(|t| t.trim_end_matches(',').eq_ignore_ascii_case("fixed"))
                {
                    st.background_fixed = true;
                }
                let (pos_part, size_part) = split_top_level_slash(first_layer);
                parse_background_pos_tokens(pos_part, ctx, st);
                if let Some(after_slash) = size_part
                    && let Some(sz) = parse_background_size_shorthand_prefix(after_slash, ctx)
                {
                    st.background_size = sz;
                }
                if raw_layers.len() > 1 {
                    let mut layers = Vec::with_capacity(raw_layers.len());
                    let mut first_url: Option<String> = None;
                    for (raw_layer, pattern) in raw_layers.iter().zip(patterns) {
                        let image = parse_bg_layer_image(raw_layer, cc, dark, ctx);
                        if first_url.is_none()
                            && let BackgroundLayerImage::Url(ref u) = image
                        {
                            first_url = Some(u.clone());
                        }
                        let (lp, ls) = split_top_level_slash(raw_layer);
                        let (mut px, mut py) = (BgPos::Ratio(0.0), BgPos::Ratio(0.0));
                        parse_background_pos_pair(lp, ctx, &mut px, &mut py);
                        let size = ls
                            .and_then(|s| parse_background_size_shorthand_prefix(s, ctx))
                            .unwrap_or(BgSize::Auto);
                        let fixed = split_top_level_spaces(raw_layer)
                            .iter()
                            .any(|t| t.trim_end_matches(',').eq_ignore_ascii_case("fixed"));
                        layers.push(BackgroundLayer {
                            image,
                            pos_x: px,
                            pos_y: py,
                            size,
                            pattern,
                            fixed,
                        });
                    }
                    st.background_layers = layers;
                    st.background_image_url = first_url;
                } else if let Some(u) = extract_css_url(val) {
                    st.background_image_url = Some(u);
                }
                if let Some(grad) = parse_layers(val, cc, dark, ctx) {
                    st.background_gradient = Some(grad);
                    if let Some(c) = found_color {
                        st.background_color = c;
                    }
                } else if let Some(c) = parse_color_themed(val, cc, dark) {
                    st.background_color = c;
                } else if let Some(c) = found_color {
                    st.background_color = c;
                }
            }
        }
        "background-position" => {
            let parts = crate::values::split_top_level_commas(val);
            if let Some(&first) = parts.first() {
                parse_background_pos_tokens(first, ctx, st);
            }
            if !parts.is_empty() && (!st.background_layers.is_empty() || parts.len() > 1) {
                let mut pairs = Vec::with_capacity(parts.len());
                for part in &parts {
                    let (mut px, mut py) = (BgPos::Ratio(0.0), BgPos::Ratio(0.0));
                    parse_background_pos_pair(part, ctx, &mut px, &mut py);
                    pairs.push((px, py));
                }
                ensure_bg_layer_slots(st, pairs.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    let (px, py) = pairs[i % pairs.len()];
                    layer.pos_x = px;
                    layer.pos_y = py;
                }
            }
        }
        "background-position-x" => {
            let parts = crate::values::split_top_level_commas(val);
            let vals: Vec<BgPos> = parts
                .iter()
                .filter_map(|p| parse_background_pos_single(p, ctx, true))
                .collect();
            if let Some(&first) = vals.first() {
                st.background_pos_x = first;
            }
            if !vals.is_empty() && (!st.background_layers.is_empty() || vals.len() > 1) {
                ensure_bg_layer_slots(st, vals.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    layer.pos_x = vals[i % vals.len()];
                }
            }
        }
        "background-position-y" => {
            let parts = crate::values::split_top_level_commas(val);
            let vals: Vec<BgPos> = parts
                .iter()
                .filter_map(|p| parse_background_pos_single(p, ctx, false))
                .collect();
            if let Some(&first) = vals.first() {
                st.background_pos_y = first;
            }
            if !vals.is_empty() && (!st.background_layers.is_empty() || vals.len() > 1) {
                ensure_bg_layer_slots(st, vals.len());
                for (i, layer) in st.background_layers.iter_mut().enumerate() {
                    layer.pos_y = vals[i % vals.len()];
                }
            }
        }
        "appearance" | "-webkit-appearance" | "-moz-appearance" => {
            st.appearance_none = val.trim().eq_ignore_ascii_case("none");
        }
        "accent-color" => {
            let low = ascii_lower(val.trim());
            if low == "auto" {
                st.accent_color = None;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.accent_color = Some(c);
            }
        }
        "text-shadow" => {
            st.text_shadow = parse_text_shadow(val, ctx, cc, dark);
        }
        "vertical-align" => {
            use VerticalAlign as V;
            let alignment = match ascii_lower(val.trim()).as_ref() {
                "baseline" => V::Baseline,
                "top" => V::Top,
                "middle" | "center" => V::Middle,
                "bottom" => V::Bottom,
                "text-top" => V::TextTop,
                "text-bottom" => V::TextBottom,
                "super" => V::Super,
                "sub" => V::Sub,
                _ => match parse_length(val, ctx) {
                    Some(LengthVal::Auto | LengthVal::None) | None => return,
                    Some(length) => V::Offset(length),
                },
            };
            st.cell_align = match alignment {
                V::Middle => CellAlign::Middle,
                V::Top | V::TextTop => CellAlign::Top,
                V::Bottom | V::TextBottom => CellAlign::Bottom,
                _ => CellAlign::Baseline,
            };
            st.vertical_align = alignment;
        }
        "box-shadow" => {
            st.box_shadows = parse_box_shadows(val, ctx, cc);
        }
        "filter" | "-webkit-filter" => {
            if val.eq_ignore_ascii_case("none") {
                st.filters = None;
            } else if let Some(filters) = crate::effects::parse(val, cc, ctx) {
                st.filters = Some(filters);
            }
        }
        "opacity" => {
            if let Some(op) = vector::alpha(val, ctx) {
                st.opacity = op;
            }
        }
        "visibility" => {
            if val.eq_ignore_ascii_case("hidden") || val.eq_ignore_ascii_case("collapse") {
                st.visibility_hidden = true;
                st.own_text_props |= text_prop_bits::VISIBILITY;
            } else if val.eq_ignore_ascii_case("visible") {
                st.visibility_hidden = false;
                st.own_text_props |= text_prop_bits::VISIBILITY;
            }
        }
        "pointer-events" => {
            let low = ascii_lower(val.trim());
            let parsed = match low.as_ref() {
                "none" => Some(PointerEvents::None),
                "auto" => Some(PointerEvents::Auto),
                "visiblepainted" => Some(PointerEvents::VisiblePainted),
                "visiblefill" => Some(PointerEvents::VisibleFill),
                "visiblestroke" => Some(PointerEvents::VisibleStroke),
                "visible" => Some(PointerEvents::Visible),
                "painted" => Some(PointerEvents::Painted),
                "fill" => Some(PointerEvents::Fill),
                "stroke" => Some(PointerEvents::Stroke),
                "all" => Some(PointerEvents::All),
                _ => None,
            };
            if let Some(pe) = parsed {
                st.pointer_events = Some(pe);
                st.pointer_events_none = pe == PointerEvents::None;
            }
        }
        "outline" => {
            let (width, style, color) = parse_border_shorthand_full(val, ctx, cc, dark);
            let none = style.is_none();
            let auto = val.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("auto"));
            st.outline_visible = !none;
            st.outline_none = none && !auto;
            st.outline_width = width;
            st.outline_color = color;
        }
        "outline-style" => {
            let low = ascii_lower(val.trim());
            if matches!(low.as_ref(), "none" | "auto" | "solid" | "dashed" | "dotted"
                | "double" | "groove" | "ridge" | "inset" | "outset")
            {
                st.outline_none = low == "none";
                st.outline_visible = !matches!(low.as_ref(), "none" | "auto");
            }
        }
        "outline-width" => {
            if let Some(width) = parse_border_width_token(val, ctx) {
                st.outline_width = width;
            }
        }
        "outline-offset" => {
            if let Some(LengthVal::Px(offset)) = parse_length(val, ctx) {
                st.outline_offset = offset;
            }
        }
        "outline-color" => {
            if val.eq_ignore_ascii_case("currentcolor") {
                st.outline_color = None;
            } else if let Some(color) = parse_color_themed(val, cc, dark) {
                st.outline_color = Some(color);
            }
        }
        "aspect-ratio" => {
            let low = ascii_lower(val.trim());
            if low == "auto" {
                st.aspect_ratio = None;
            } else if let Some((a, b)) = low.split_once('/') {
                if let (Ok(num), Ok(den)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>())
                    && num > 0.0
                    && den > 0.0 && (num / den).is_finite()
                {
                    st.aspect_ratio = Some(num / den);
                }
            } else if let Ok(r) = low.parse::<f32>()
                && r > 0.0 && r.is_finite()
            {
                st.aspect_ratio = Some(r);
            }
        }
        "object-position" | "-o-object-position" => {
            if let Some(offset) = crate::gradient::object_position(val, ctx) {
                st.object_position = offset;
            }
        }
        "object-fit" | "-o-object-fit" => {
            st.object_fit = match ascii_lower(val.trim()).as_ref() {
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                "fill" => ObjectFit::Fill,
                _ => st.object_fit,
            };
        }
        "order" => {
            if let Ok(o) = val.trim().parse::<i32>() {
                st.order = o;
            }
        }
        "-webkit-line-clamp" | "line-clamp" => {
            if val.eq_ignore_ascii_case("none") {
                st.line_clamp = None;
            } else if let Some(n) = val.split_ascii_whitespace().next()
                .and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0)
            {
                st.line_clamp = Some(n);
            }
        }
        "text-overflow" => st.text_overflow_ellipsis = val.eq_ignore_ascii_case("ellipsis"),
        "scrollbar-width" => {
            st.scrollbar_width = match ascii_lower(val).as_ref() {
                "none" => ScrollbarWidth::None,
                "thin" => ScrollbarWidth::Thin,
                _ => ScrollbarWidth::Auto,
            };
        }
        "scrollbar-color" => {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("auto") {
                st.scrollbar_color = None;
            } else {
                let parts = split_top_level_spaces(trimmed);
                if parts.len() == 2
                    && let (Some(thumb), Some(track)) = (
                        parse_color_themed(parts[0], cc, dark),
                        parse_color_themed(parts[1], cc, dark),
                    )
                {
                    st.scrollbar_color = Some((thumb, track));
                }
            }
        }
        "scrollbar-gutter" => {
            let low = ascii_lower(val.trim());
            let mut stable = false;
            let mut both = false;
            let mut valid = true;
            for tok in low.split_ascii_whitespace() {
                match tok {
                    "auto" => {
                        stable = false;
                        both = false;
                    }
                    "stable" => stable = true,
                    "both-edges" => both = true,
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                st.scrollbar_gutter = if stable && both {
                    ScrollbarGutter::BothEdges
                } else if stable {
                    ScrollbarGutter::Stable
                } else {
                    ScrollbarGutter::Auto
                };
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let lower=ascii_lower(val);
            let mut tokens=lower.split_ascii_whitespace();
            let Some(first)=tokens.next().and_then(Overflow::parse) else {return};
            let second=match tokens.next() {
                None=>first,
                Some(v) if prop=="overflow" && tokens.next().is_none()=>{
                    let Some(y)=Overflow::parse(v) else{return};
                    y
                }
                _=>return,
            };
            if prop!="overflow-y"{st.overflow_x=first;}
            if prop!="overflow-x"{st.overflow_y=second;}
            st.overflow_hidden=st.overflow_x!=Overflow::Visible || st.overflow_y!=Overflow::Visible;
            st.overflow_y_scrollable=matches!(st.overflow_y.computed(st.overflow_x),Overflow::Auto|Overflow::Scroll);
        }
        "font" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.font_size = parent.font_size;
                st.font_weight = parent.font_weight;
                st.font_features = parent.font_features;
                st.italic = parent.italic;
                st.font_family = parent.font_family.clone();
                st.own_text_props &= !(text_prop_bits::FONT_WEIGHT
                    | text_prop_bits::FONT_STYLE
                    | text_prop_bits::FONT_SIZE
                    | text_prop_bits::LINE_HEIGHT
                    | text_prop_bits::FONT_FAMILY);
            } else if let Some(p) = parse_font_shorthand(val, parent.font_weight, parent_ctx) {
                st.italic = p.italic;
                st.font_weight = p.font_weight;
                st.font_features = Default::default();
                st.font_size = p.font_size.clamp(0.0, 400.0);
                st.leading = p.line_height;
                if let Some(fam) = p.font_family {
                    st.font_family = fam;
                }
                st.own_text_props |= text_prop_bits::FONT_WEIGHT
                    | text_prop_bits::FONT_STYLE
                    | text_prop_bits::FONT_SIZE
                    | text_prop_bits::LINE_HEIGHT
                    | text_prop_bits::FONT_FAMILY;
            }
        }
        "font-size" => {
            if let Some(fs) = resolve_font_size(val, parent_ctx) {
                st.font_size = fs.clamp(0.0, 400.0);
                if val.eq_ignore_ascii_case("inherit") || val.eq_ignore_ascii_case("unset") {
                    st.own_text_props &= !text_prop_bits::FONT_SIZE;
                } else {
                    st.own_text_props |= text_prop_bits::FONT_SIZE;
                }
            }
        }
        "font-family" => {
            let cleaned: Vec<&str> = val
                .split(',')
                .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
                .filter(|s| !s.is_empty())
                .collect();
            if !cleaned.is_empty() {
                st.font_family = cleaned.join(", ");
                st.own_text_props |= text_prop_bits::FONT_FAMILY;
            }
        }
        name @ ("font-kerning" | "font-variant-ligatures" | "font-feature-settings" | "font-variation-settings" | "font-stretch" | "font-width") => {
            st.font_features.parse(name, val);
        }
        "font-weight" => {
            let parsed = match ascii_lower(val).as_ref() {
                "normal" => Some(400),
                "bold" => Some(700),
                "bolder" => Some((parent.font_weight + 300).min(900)),
                "lighter" => Some(parent.font_weight.saturating_sub(300).max(100)),
                num => num.parse::<u16>().ok().map(|w| w.clamp(100, 900)),
            };
            if let Some(w) = parsed {
                st.font_weight = w;
                st.own_text_props |= text_prop_bits::FONT_WEIGHT;
            }
        }
        "font-style" => {
            let low = ascii_lower(val);
            if matches!(low.as_ref(), "normal" | "italic" | "oblique") {
                st.italic = low != "normal";
                st.own_text_props |= text_prop_bits::FONT_STYLE;
            }
        }
        "line-height" => {
            if let Some(leading) = parse_line_height(val, ctx) {
                st.leading = leading;
                st.own_text_props |= text_prop_bits::LINE_HEIGHT;
            }
        }
        "letter-spacing" => {
            if val.eq_ignore_ascii_case("normal") {
                st.letter_spacing = 0.0;
                st.own_text_props |= text_prop_bits::LETTER_SPACING;
            } else if let Some(px) = parse_px(val, ctx) {
                st.letter_spacing = px;
                st.own_text_props |= text_prop_bits::LETTER_SPACING;
            }
        }
        "text-align" => {
            st.text_align = match ascii_lower(val.trim()).as_ref() {
                "left" => TextAlign::Left,
                "start" => TextAlign::Start,
                "center" => TextAlign::Center,
                "right" => TextAlign::Right,
                "end" => TextAlign::End,
                "justify" => TextAlign::Justify,
                "-webkit-left" => TextAlign::WebkitLeft,
                "-webkit-center" => TextAlign::WebkitCenter,
                "-webkit-right" => TextAlign::WebkitRight,
                _ => st.text_align,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            let low = ascii_lower(val);
            let has = |token| low.split_ascii_whitespace().any(|t| t == token);
            if has("none") || has("underline") || has("line-through") || has("overline") {
                st.explicit_decoration_inherit = false;
                st.underline = has("underline");
                st.line_through = has("line-through");
                st.own_text_props |= text_prop_bits::TEXT_DECORATION;
            }
        }
        "text-transform" => {
            let parsed = match ascii_lower(val).as_ref() {
                "uppercase" => Some(TextTransform::Uppercase),
                "lowercase" => Some(TextTransform::Lowercase),
                "capitalize" => Some(TextTransform::Capitalize),
                "none" => Some(TextTransform::None),
                _ => None,
            };
            if let Some(tt) = parsed {
                st.text_transform = tt;
                st.own_text_props |= text_prop_bits::TEXT_TRANSFORM;
            }
        }
        "text-wrap" | "text-wrap-mode" | "text-wrap-style" => {
            if let Some((wrap, balance)) = crate::validate::text_wrap(prop, val) {
                if prop != "text-wrap-style" {
                    st.white_space = st.white_space.with_wrap(wrap);
                }
                if prop != "text-wrap-mode" {
                    st.text_wrap_balance = balance;
                }
            }
        }
        "white-space" => {
            st.white_space = match ascii_lower(val).as_ref() {
                "normal" => WhiteSpace::Normal,
                "nowrap" => WhiteSpace::Nowrap,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" | "pre-line" | "break-spaces" => WhiteSpace::PreWrap,
                _ => st.white_space,
            };
        }
        "word-break" => {
            if let Some(v) = WordBreak::parse(val) {
                st.word_break = v;
            }
        }
        "overflow-wrap" => {
            if let Some(v) = OverflowWrap::parse(val) {
                st.overflow_wrap = v;
            }
        }
        "hyphens" => {
            if let Some(v) = Hyphens::parse(val) {
                st.hyphens = v;
            }
        }
        "line-break" => {
            if let Some(v) = LineBreak::parse(val) {
                st.line_break = v;
            }
        }
        "writing-mode" => {
            if let Some(v) = WritingMode::parse(val) {
                st.writing_mode = v;
            }
        }
        "text-orientation" => {
            if let Some(v) = TextOrientation::parse(val) {
                st.text_orientation = v;
            }
        }
        "scroll-snap-type" => {
            if let Some(v) = ScrollSnapType::parse(val) {
                st.scroll_snap_type = v;
            }
        }
        "scroll-snap-align" => {
            let parts = split_top_level_spaces(val);
            match parts.as_slice() {
                [only] => {
                    if let Some(align) = ScrollSnapAlign::parse(*only) {
                        st.scroll_snap_align_block = align;
                        st.scroll_snap_align_inline = align;
                    }
                }
                [block, inline] => {
                    if let (Some(block), Some(inline)) = (
                        ScrollSnapAlign::parse(*block),
                        ScrollSnapAlign::parse(*inline),
                    ) {
                        st.scroll_snap_align_block = block;
                        st.scroll_snap_align_inline = inline;
                    }
                }
                _ => {}
            }
        }
        "scroll-snap-stop" => match ascii_lower(val.trim()).as_ref() {
            "normal" => st.scroll_snap_stop_always = false,
            "always" => st.scroll_snap_stop_always = true,
            _ => {}
        },
        "scroll-padding" => {
            let parts: Option<Vec<LengthVal>> = split_top_level_spaces(val)
                .into_iter()
                .map(|part| parse_scroll_padding_len(part, ctx))
                .collect();
            let Some(parts) = parts else { return };
            let Some([top, right, bottom, left]) = expand_box_4(&parts) else { return };
            st.scroll_padding_top = top;
            st.scroll_padding_right = right;
            st.scroll_padding_bottom = bottom;
            st.scroll_padding_left = left;
        }
        "scroll-padding-top" => {
            if let Some(v) = parse_scroll_padding_len(val, ctx) {
                st.scroll_padding_top = v;
            }
        }
        "scroll-padding-right" => {
            if let Some(v) = parse_scroll_padding_len(val, ctx) {
                st.scroll_padding_right = v;
            }
        }
        "scroll-padding-bottom" => {
            if let Some(v) = parse_scroll_padding_len(val, ctx) {
                st.scroll_padding_bottom = v;
            }
        }
        "scroll-padding-left" => {
            if let Some(v) = parse_scroll_padding_len(val, ctx) {
                st.scroll_padding_left = v;
            }
        }
        "scroll-margin" => {
            let parts: Option<Vec<f32>> = split_top_level_spaces(val)
                .into_iter()
                .map(|part| parse_scroll_margin_len(part, ctx))
                .collect();
            let Some(parts) = parts else { return };
            let Some([top, right, bottom, left]) = expand_box_4(&parts) else { return };
            st.scroll_margin_top = top;
            st.scroll_margin_right = right;
            st.scroll_margin_bottom = bottom;
            st.scroll_margin_left = left;
        }
        "scroll-margin-top" => {
            if let Some(v) = parse_scroll_margin_len(val, ctx) {
                st.scroll_margin_top = v;
            }
        }
        "scroll-margin-right" => {
            if let Some(v) = parse_scroll_margin_len(val, ctx) {
                st.scroll_margin_right = v;
            }
        }
        "scroll-margin-bottom" => {
            if let Some(v) = parse_scroll_margin_len(val, ctx) {
                st.scroll_margin_bottom = v;
            }
        }
        "scroll-margin-left" => {
            if let Some(v) = parse_scroll_margin_len(val, ctx) {
                st.scroll_margin_left = v;
            }
        }
        "overscroll-behavior" => {
            let parts = split_top_level_spaces(val);
            match parts.as_slice() {
                [only] => {
                    if let Some(v) = OverscrollBehavior::parse(only) {
                        st.overscroll_behavior_x = v;
                        st.overscroll_behavior_y = v;
                    }
                }
                [x, y] => {
                    if let (Some(x), Some(y)) = (
                        OverscrollBehavior::parse(x),
                        OverscrollBehavior::parse(y),
                    ) {
                        st.overscroll_behavior_x = x;
                        st.overscroll_behavior_y = y;
                    }
                }
                _ => {}
            }
        }
        "overscroll-behavior-x" => {
            if let Some(v) = OverscrollBehavior::parse(val) {
                st.overscroll_behavior_x = v;
            }
        }
        "overscroll-behavior-y" => {
            if let Some(v) = OverscrollBehavior::parse(val) {
                st.overscroll_behavior_y = v;
            }
        }
        "flex-direction" => {
            if let Some(direction) = flex_direction(&ascii_lower(val)) {
                st.flex_direction = direction;
            }
        }
        "flex-wrap" => {
            if let Some(wrap) = flex_wrap(&ascii_lower(val)) {
                st.flex_wrap = wrap;
            }
        }
        "flex-flow" => {
            let mut direction = None;
            let mut wrap = None;
            for word in ascii_lower(val).split_ascii_whitespace() {
                if let Some(d) = flex_direction(word) {
                    if direction.replace(d).is_some() { return; }
                } else if let Some(w) = flex_wrap(word) {
                    if wrap.replace(w).is_some() { return; }
                } else {
                    return;
                }
            }
            if direction.is_some() || wrap.is_some() {
                st.flex_direction = direction.unwrap_or(FlexDirection::Row);
                st.flex_wrap = wrap.unwrap_or(FlexWrap::Nowrap);
            }
        }
        "justify-content" | "align-content" | "place-content" => {
            let lower = ascii_lower(val);
            let mut words = lower.split_ascii_whitespace().peekable();
            let mut next = || {
                let mut value = words.next()?;
                if matches!(value, "safe" | "unsafe") {
                    value = words.next()?;
                }
                content_alignment(value)
            };
            let Some(first) = next() else { return; };
            if prop == "place-content" {
                let Some(second) = (if words.peek().is_none() {
                    Some(first)
                } else {
                    let mut value = words.next().unwrap();
                    if matches!(value, "safe" | "unsafe") { value = words.next().unwrap_or(""); }
                    content_alignment(value)
                }) else { return; };
                if words.next().is_none() {
                    st.align_content = first;
                    st.justify_content = second;
                }
            } else if words.next().is_none() {
                if prop == "align-content" { st.align_content = first; }
                else { st.justify_content = first; }
            }
        }
        "justify-items" => {
            if let Some(a) = parse_align_items(val) { st.justify_items = a; }
        }
        "justify-self" => {
            st.justify_self = parse_align_items(val);
        }
        "place-items" | "place-self" => {
            let mut words = val.split_ascii_whitespace();
            let vertical = words.next().unwrap_or_default();
            let horizontal = words.next().unwrap_or(vertical);
            if prop == "place-items" {
                if let Some(a) = parse_align_items(vertical) { st.align_items = a; }
                if let Some(a) = parse_align_items(horizontal) { st.justify_items = a; }
            } else {
                st.align_self = parse_align_items(vertical);
                st.justify_self = parse_align_items(horizontal);
            }
        }
        "align-items" => {
            if let Some(a) = parse_align_items(val) {
                st.align_items = a;
            }
        }
        "align-self" => {
            if val.eq_ignore_ascii_case("auto") {
                st.align_self = None;
            } else {
                st.align_self = parse_align_items(val);
            }
        }
        "flex-grow" | "-webkit-flex-grow" => {
            if !val.trim().starts_with('-')
                && let Some(g) = crate::values::parse_number(val, ctx)
            {
                st.flex_grow = g.max(0.0);
            }
        }
        "flex-shrink" | "-webkit-flex-shrink" => {
            if !val.trim().starts_with('-')
                && let Some(s) = crate::values::parse_number(val, ctx)
            {
                st.flex_shrink = s.max(0.0);
            }
        }
        "flex-basis" | "-webkit-flex-basis" => {
            if let Some((len, intr, fn_arg)) = parse_sizing_prop(val, ctx, false, true) {
                st.flex_basis = len;
                st.flex_basis_intrinsic = intr;
                st.set_sizing_fn("flex-basis", fn_arg);
            }
        }
        "flex" | "-webkit-flex" => {
            if let Some((g_s, s_s, b_s)) = crate::validate::parse_flex_shorthand_parts(val)
                && let Some(g) = crate::values::parse_number(&g_s, ctx)
                && let Some(s) = crate::values::parse_number(&s_s, ctx)
                && let Some((b_len, b_intr, b_fn)) = parse_sizing_prop(&b_s, ctx, false, true)
            {
                st.flex_grow = g.max(0.0);
                st.flex_shrink = s.max(0.0);
                st.flex_basis = b_len;
                st.flex_basis_intrinsic = b_intr;
                st.set_sizing_fn("flex-basis", b_fn);
            }
        }
        "columns" | "column-count" | "column-width" | "column-fill" => {
            st.multicol.set(prop, val, ctx);
        }
        "gap" | "grid-gap" => {
            let parse_gap_tok = |t: &str| -> Option<(f32, bool)> {
                if t.eq_ignore_ascii_case("normal") {
                    Some((0.0, true))
                } else {
                    parse_px(t, ctx).map(|g| (g.max(0.0), false))
                }
            };
            let toks = split_top_level_spaces(val);
            match toks.as_slice() {
                [a] => {
                    if let Some((rg, is_norm)) = parse_gap_tok(a) {
                        st.row_gap = rg;
                        st.column_gap = rg;
                        st.row_gap_normal = is_norm;
                        st.column_gap_normal = is_norm;
                        st.multicol.explicit_gap = !is_norm;
                    }
                }
                [a, b] => {
                    if let (Some((rg, row_norm)), Some((cg, col_norm))) =
                        (parse_gap_tok(a), parse_gap_tok(b))
                    {
                        st.row_gap = rg;
                        st.column_gap = cg;
                        st.row_gap_normal = row_norm;
                        st.column_gap_normal = col_norm;
                        st.multicol.explicit_gap = !col_norm;
                    }
                }
                _ => {}
            }
        }
        "row-gap" | "grid-row-gap" => {
            if val.eq_ignore_ascii_case("normal") {
                st.row_gap = 0.0;
                st.row_gap_normal = true;
            } else if let Some(g) = parse_px(val, ctx) {
                st.row_gap = g.max(0.0);
                st.row_gap_normal = false;
            }
        }
        "column-gap" | "grid-column-gap" => {
            if val.eq_ignore_ascii_case("normal") {
                st.column_gap = 0.;
                st.column_gap_normal = true;
                st.multicol.explicit_gap = false;
            } else if let Some(g) = parse_px(val, ctx) {
                st.column_gap = g.max(0.0);
                st.column_gap_normal = false;
                st.multicol.explicit_gap = true;
            }
        }
        prop @ ("grid-template" | "grid") => {
            let trimmed = val.trim();
            if trimmed.eq_ignore_ascii_case("none") {
                st.grid_template_areas.clear();
                st.grid_template_rows.clear();
                st.grid_row_line_names.clear();
                st.grid_template_columns.clear();
                st.grid_col_line_names.clear();
                st.grid_auto_fit_min = None;
                if prop == "grid" {
                    st.grid_auto_rows.clear();
                    st.grid_auto_columns.clear();
                    st.grid_auto_flow_column = false;
                    st.grid_auto_flow_dense = false;
                }
            } else if let (before_slash, Some(after_slash)) = split_top_level_slash(trimmed) {
                let left = before_slash.trim();
                let right = after_slash.trim();
                let left_low = left.to_ascii_lowercase();
                let right_low = right.to_ascii_lowercase();
                if prop == "grid" {
                    st.grid_auto_rows.clear();
                    st.grid_auto_columns.clear();
                    st.grid_auto_flow_column = false;
                    st.grid_auto_flow_dense = false;
                    st.grid_template_areas.clear();
                }
                if prop == "grid" && left_low.starts_with("auto-flow") {
                    st.grid_auto_flow_column = false;
                    let mut rest = left["auto-flow".len()..].trim();
                    if let Some(after_dense) = rest
                        .strip_prefix("dense")
                        .or_else(|| rest.strip_prefix("DENSE"))
                        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
                    {
                        st.grid_auto_flow_dense = true;
                        rest = after_dense.trim();
                    }
                    st.grid_template_rows.clear();
                    st.grid_row_line_names.clear();
                    if !rest.is_empty() {
                        st.grid_auto_rows = parse_grid_tracks_with_names(rest, ctx).0;
                    }
                    let (c_tracks, c_names, auto_min) = parse_grid_tracks_with_names(right, ctx);
                    st.grid_template_columns = c_tracks;
                    st.grid_col_line_names = c_names;
                    st.grid_auto_fit_min = auto_min;
                } else if prop == "grid" && right_low.starts_with("auto-flow") {
                    st.grid_auto_flow_column = true;
                    let mut rest = right["auto-flow".len()..].trim();
                    if let Some(after_dense) = rest
                        .strip_prefix("dense")
                        .or_else(|| rest.strip_prefix("DENSE"))
                        .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
                    {
                        st.grid_auto_flow_dense = true;
                        rest = after_dense.trim();
                    }
                    let (r_tracks, r_names, _) = parse_grid_tracks_with_names(left, ctx);
                    st.grid_template_rows = r_tracks;
                    st.grid_row_line_names = r_names;
                    st.grid_template_columns.clear();
                    st.grid_col_line_names.clear();
                    st.grid_auto_fit_min = None;
                    if !rest.is_empty() {
                        st.grid_auto_columns = parse_grid_tracks_with_names(rest, ctx).0;
                    }
                } else {
                    let areas = parse_grid_template_areas(left);
                    if !areas.is_empty() {
                        st.grid_template_areas = areas;
                    } else if left_low == "none" {
                        st.grid_template_areas.clear();
                        st.grid_template_rows.clear();
                        st.grid_row_line_names.clear();
                    } else {
                        let (r_tracks, r_names, _) = parse_grid_tracks_with_names(left, ctx);
                        if !r_tracks.is_empty() {
                            st.grid_template_areas.clear();
                            st.grid_template_rows = r_tracks;
                            st.grid_row_line_names = r_names;
                        }
                    }
                    if right_low == "none" {
                        st.grid_template_columns.clear();
                        st.grid_col_line_names.clear();
                        st.grid_auto_fit_min = None;
                    } else {
                        let (tracks, names, auto_min) = parse_grid_tracks_with_names(right, ctx);
                        if !tracks.is_empty() || auto_min.is_some() {
                            st.grid_template_columns = tracks;
                            st.grid_col_line_names = names;
                            st.grid_auto_fit_min = auto_min;
                        }
                    }
                }
            }
        }
        "grid-template-columns" => {
            let (tracks, names, auto_min) = parse_grid_tracks_with_names(val, ctx);
            st.grid_template_columns = tracks;
            st.grid_col_line_names = names;
            st.grid_auto_fit_min = auto_min;
        }
        "grid-template-rows" => {
            let (tracks, names, _) = parse_grid_tracks_with_names(val, ctx);
            st.grid_template_rows = tracks;
            st.grid_row_line_names = names;
        }
        "grid-auto-flow" => {
            let value = ascii_lower(val);
            st.grid_auto_flow_column = value.split_ascii_whitespace().any(|s| s == "column");
            st.grid_auto_flow_dense = value.split_ascii_whitespace().any(|s| s == "dense");
        }
        "grid-auto-rows" => st.grid_auto_rows = parse_grid_tracks_with_names(val, ctx).0,
        "grid-auto-columns" => st.grid_auto_columns = parse_grid_tracks_with_names(val, ctx).0,
        "grid-template-areas" => {
            if val.eq_ignore_ascii_case("none") {
                st.grid_template_areas.clear();
            } else {
                st.grid_template_areas = parse_grid_template_areas(val);
            }
        }
        "grid-area" | "grid-column" | "grid-row" | "grid-row-start" | "grid-row-end"
        | "grid-column-start" | "grid-column-end" => {
            grid::apply(st, prop, val, ctx, 1);
        }
        "list-style" | "list-style-type" => {
            let low = ascii_lower(val);
            if low.contains("none") {
                st.list_style_type = ListStyleType::None;
            } else if low.contains("decimal") {
                st.list_style_type = ListStyleType::Decimal;
            } else if low.contains("circle") {
                st.list_style_type = ListStyleType::Circle;
            } else if low.contains("square") {
                st.list_style_type = ListStyleType::Square;
            } else if low.contains("disc") {
                st.list_style_type = ListStyleType::Disc;
            }
        }
        "table-layout" => st.table_fixed = val.eq_ignore_ascii_case("fixed"),
        "caption-side" => st.caption_bottom = val.eq_ignore_ascii_case("bottom"),
        "border-collapse" => st.border_collapse = val.eq_ignore_ascii_case("collapse"),
        "border-spacing" => {
            let parts = split_top_level_spaces(val);
            if let [first, ..] = parts.as_slice()
                && let Some(x) = parse_px(first, ctx)
                && let Some(y) = parts.get(1).map_or(Some(x), |s| parse_px(s, ctx))
                && x >= 0.0 && y >= 0.0 && parts.len() <= 2
            {
                st.border_spacing = x;
                st.border_spacing_y = y;
            }
        }
        "cursor" => {
            let low = ascii_lower(val.trim());
            let valid = matches!(
                low.as_ref(),
                "auto"
                    | "default"
                    | "none"
                    | "context-menu"
                    | "help"
                    | "pointer"
                    | "progress"
                    | "wait"
                    | "cell"
                    | "crosshair"
                    | "text"
                    | "vertical-text"
                    | "alias"
                    | "copy"
                    | "move"
                    | "no-drop"
                    | "not-allowed"
                    | "grab"
                    | "grabbing"
                    | "e-resize"
                    | "n-resize"
                    | "ne-resize"
                    | "nw-resize"
                    | "s-resize"
                    | "se-resize"
                    | "sw-resize"
                    | "w-resize"
                    | "ew-resize"
                    | "ns-resize"
                    | "nesw-resize"
                    | "nwse-resize"
                    | "col-resize"
                    | "row-resize"
                    | "all-scroll"
                    | "zoom-in"
                    | "zoom-out"
            );
            if valid {
                st.cursor_pointer = low == "pointer";
                st.cursor = low.into_owned();
            }
        }
        _ => {}
    }
}

fn flex_wrap(word: &str) -> Option<FlexWrap> {
    match word {
        "nowrap" => Some(FlexWrap::Nowrap),
        "wrap" => Some(FlexWrap::Wrap),
        "wrap-reverse" => Some(FlexWrap::WrapReverse),
        _ => None,
    }
}

fn flex_direction(word: &str) -> Option<FlexDirection> {
    match word {
        "row" => Some(FlexDirection::Row),
        "row-reverse" => Some(FlexDirection::RowReverse),
        "column" => Some(FlexDirection::Column),
        "column-reverse" => Some(FlexDirection::ColumnReverse),
        _ => None,
    }
}

fn content_alignment(word: &str) -> Option<JustifyContent> {
    Some(match word {
        "normal" => JustifyContent::Normal,
        "stretch" => JustifyContent::Stretch,
        "start" | "left" => JustifyContent::Start,
        "end" | "right" => JustifyContent::End,
        "flex-start" => JustifyContent::FlexStart,
        "flex-end" => JustifyContent::FlexEnd,
        "center" => JustifyContent::Center,
        "space-between" => JustifyContent::SpaceBetween,
        "space-around" => JustifyContent::SpaceAround,
        "space-evenly" => JustifyContent::SpaceEvenly,
        _ => return None,
    })
}

fn parse_align_items(val: &str) -> Option<AlignItems> {
    let val = val.strip_prefix("safe ").or_else(|| val.strip_prefix("unsafe ")).unwrap_or(val);
    match val.to_ascii_lowercase().as_str() {
        "normal" | "stretch" => Some(AlignItems::Stretch),
        "left" | "flex-start" | "start" | "self-start" => Some(AlignItems::FlexStart),
        "right" | "flex-end" | "end" | "self-end" => Some(AlignItems::FlexEnd),
        "center" => Some(AlignItems::Center),
        "baseline" => Some(AlignItems::Baseline),
        _ => None,
    }
}

fn parse_border_width_token(s: &str, ctx: UnitContext) -> Option<f32> {
    match s.to_ascii_lowercase().as_str() {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => parse_px(s, ctx).map(|v| v.max(0.0)),
    }
}

fn parse_nonneg_padding(val: &str, ctx: UnitContext) -> Option<LengthVal> {
    let trimmed = val.trim();
    let len = parse_length(trimmed, ctx)?;
    match len {
        LengthVal::Auto | LengthVal::None => None,
        LengthVal::Px(v) | LengthVal::Percent(v) if v < 0.0 && !trimmed.contains('(') => None,
        other => Some(other.clamp_non_negative()),
    }
}

fn parse_sizing_prop(
    val: &str,
    ctx: UnitContext,
    is_max: bool,
    allow_content: bool,
) -> Option<(LengthVal, IntrinsicSize, Option<LengthVal>)> {
    let trimmed = val.trim();
    let low = trimmed.to_ascii_lowercase();
    let base_len = if is_max {
        LengthVal::None
    } else {
        LengthVal::Auto
    };
    if !is_max && (low == "auto" || low == "initial" || low == "unset") {
        return Some((LengthVal::Auto, IntrinsicSize::None, None));
    }
    if is_max && (low == "none" || low == "initial" || low == "unset") {
        return Some((LengthVal::None, IntrinsicSize::None, None));
    }
    if allow_content && low == "content" {
        return Some((base_len, IntrinsicSize::Content, None));
    }
    match low.as_str() {
        "min-content" => return Some((base_len, IntrinsicSize::MinContent, None)),
        "max-content" => return Some((base_len, IntrinsicSize::MaxContent, None)),
        "fit-content" => return Some((base_len, IntrinsicSize::FitContent, None)),
        "stretch" | "-webkit-fill-available" => {
            return Some((base_len, IntrinsicSize::Stretch, None));
        }
        _ => {}
    }
    if low.starts_with("fit-content(") && trimmed.ends_with(')') {
        let arg = trimmed[12..trimmed.len() - 1].trim();
        let len = parse_nonneg_padding(arg, ctx)?;
        return Some((base_len, IntrinsicSize::FitContentFn, Some(len)));
    }
    if low.starts_with("stretch(") && trimmed.ends_with(')') {
        let arg = trimmed[8..trimmed.len() - 1].trim();
        let len = parse_nonneg_padding(arg, ctx)?;
        return Some((base_len, IntrinsicSize::StretchFn, Some(len)));
    }
    let len = parse_nonneg_padding(trimmed, ctx)?;
    if let Some(n) = low.strip_suffix("ch")
        && let Some(count) = crate::validate::is_valid_number(n)
        && count >= 0. && (count as f32).is_finite()
        && let LengthVal::Px(fallback) = len
    {
        return Some((LengthVal::Ch { count: count as f32, fallback }, IntrinsicSize::None, None));
    }
    Some((len, IntrinsicSize::None, None))
}

// CSS Text Decoration 3 §2. These flags describe the lines to paint, not
// inherited CSS properties. An inline child cannot erase an ancestor's
// line, but a positioned badge or an atomic inline starts a new context.
fn finish_text_decoration(st: &mut ComputedStyle, parent: &ComputedStyle) {
    if !parent.underline && !parent.line_through {
        return;
    }
    let boundary = st.display.is_atomic_inline()
        || st.float != FloatMode::None
        || matches!(st.position, Position::Absolute | Position::Fixed);
    if !boundary {
        st.underline |= parent.underline;
        st.line_through |= parent.line_through;
    } else if !st.explicit_decoration_inherit
        && st.own_text_props & text_prop_bits::TEXT_DECORATION == 0 {
        st.underline = false;
        st.line_through = false;
    }
}

fn finalize_box_paint(st: &mut ComputedStyle) {
    // Resolve after the complete cascade. In particular, the winning color
    // can come from an inline rule after an inherited shadow was copied.
    let color = st.color;
    if st.border_current_color[0] { st.border_top_color = color; }
    if st.border_current_color[1] { st.border_right_color = color; }
    if st.border_current_color[2] { st.border_bottom_color = color; }
    if st.border_current_color[3] { st.border_left_color = color; }
    for shadow in &mut st.box_shadows {
        if shadow.current_color {
            shadow.color = color;
        }
    }
    st.border_top_width = if st.border_styles[0].is_none() { 0.0 } else { st.raw_border_width[0] };
    st.border_right_width = if st.border_styles[1].is_none() { 0.0 } else { st.raw_border_width[1] };
    st.border_bottom_width = if st.border_styles[2].is_none() { 0.0 } else { st.raw_border_width[2] };
    st.border_left_width = if st.border_styles[3].is_none() { 0.0 } else { st.raw_border_width[3] };
}

fn parse_border_style_token(tok: &str) -> Option<BorderStyle> {
    Some(match tok.trim().to_ascii_lowercase().as_str() {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

fn parse_border_shorthand_full(
    val: &str,
    ctx: UnitContext,
    current_color: CssColor,
    dark_mode: bool,
) -> (f32, BorderStyle, Option<CssColor>) {
    let mut width = 3.0f32; // CSS initial `border-width: medium` (3px)
    let mut style = BorderStyle::None;
    let mut color = None;

    for tok in split_top_level_spaces(val) {
        let low = tok.to_ascii_lowercase();
        if let Some(parsed) = parse_border_style_token(&low) {
            style = parsed;
        } else if let Some(w) = parse_border_width_token(tok, ctx) {
            width = w;
        } else if low == "currentcolor" {
            color = None;
        } else if let Some(c) = parse_color_themed(tok, current_color, dark_mode) {
            color = Some(c);
        }
    }
    (width, style, color)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FontLineHeight {
    Normal,
    Ratio(f32),
    Px(f32),
}

fn parse_line_height(val: &str, ctx: UnitContext) -> Option<FontLineHeight> {
    if val.eq_ignore_ascii_case("normal") {
        Some(FontLineHeight::Normal)
    } else if let Some(n) = crate::values::parse_number(val, ctx) {
        (n.is_finite() && n >= 0.0).then_some(FontLineHeight::Ratio(n.min(1000.0)))
    } else {
        let h = parse_length(val, ctx)?.resolve(ctx.font_size)?;
        (h.is_finite() && h >= 0.0).then_some(FontLineHeight::Px(h))
    }
}

struct ParsedFontShorthand {
    italic: bool,
    font_weight: u16,
    font_size: f32,
    line_height: FontLineHeight,
    font_family: Option<String>,
}

fn parse_font_shorthand(
    val: &str,
    parent_weight: u16,
    parent_ctx: UnitContext,
) -> Option<ParsedFontShorthand> {
    let toks = split_top_level_spaces(val);
    if toks.is_empty() {
        return None;
    }
    let mut italic = false;
    let mut font_weight = 400u16;
    let mut i = 0usize;

    while i < toks.len() {
        let low = toks[i].to_ascii_lowercase();
        if low == "normal" || low == "small-caps" || low == "condensed" || low == "expanded" {
            i += 1;
            continue;
        }
        if low == "italic" || low == "oblique" {
            italic = true;
            i += 1;
            continue;
        }
        if low == "bold" {
            font_weight = 700;
            i += 1;
            continue;
        }
        if low == "bolder" {
            font_weight = (parent_weight + 300).min(900);
            i += 1;
            continue;
        }
        if low == "lighter" {
            font_weight = parent_weight.saturating_sub(300).max(100);
            i += 1;
            continue;
        }
        if !low.contains('/') && low.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(w) = low.parse::<u16>() {
                if (100..=900).contains(&w) {
                    font_weight = w;
                    i += 1;
                    continue;
                }
            }
        }
        break;
    }

    if i >= toks.len() {
        return None;
    }

    let size_tok = toks[i];
    i += 1;
    let (size_part, mut lh_part) = match size_tok.split_once('/') {
        Some((s, l)) => (s.trim(), Some(l.trim())),
        None => (size_tok.trim(), None),
    };
    let font_size = resolve_font_size(size_part, parent_ctx)?;

    if lh_part.is_none() && i < toks.len() {
        if toks[i] == "/" {
            i += 1;
            if i < toks.len() {
                lh_part = Some(toks[i]);
                i += 1;
            }
        } else if let Some(rest) = toks[i].strip_prefix('/') {
            lh_part = Some(rest);
            i += 1;
        }
    }

    let own_ctx = UnitContext {
        font_size,
        ..parent_ctx
    };
    let line_height = match lh_part.filter(|lh| !lh.is_empty()) {
        Some(lh) => parse_line_height(lh, own_ctx)?,
        None => FontLineHeight::Normal,
    };

    let fam_joined = toks[i..].join(" ");
    let cleaned_fams: Vec<&str> = fam_joined
        .split(',')
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|s| !s.is_empty())
        .collect();
    let font_family = if cleaned_fams.is_empty() {
        None
    } else {
        Some(cleaned_fams.join(", "))
    };

    Some(ParsedFontShorthand {
        italic,
        font_weight,
        font_size,
        line_height,
        font_family,
    })
}

fn parse_bg_pos_length(low: &str, ctx: UnitContext) -> Option<BgPos> {
    match parse_length(low, ctx)? {
        LengthVal::Auto | LengthVal::None => None,
        LengthVal::Px(px) | LengthVal::Ch { fallback:px, .. } => px.is_finite().then_some(BgPos::Px(px)),
        LengthVal::Percent(pct) => pct.is_finite().then_some(BgPos::Ratio(pct / 100.0)),
        len @ (LengthVal::Calc { .. } | LengthVal::Math(_)) => {
            let (p0, p100) = (len.resolve(0.0)?, len.resolve(100.0)?);
            if !p0.is_finite() || !p100.is_finite() {
                return None;
            }
            let pct = p100 - p0;
            if pct.abs() < 1e-4 {
                Some(BgPos::Px(p0))
            } else if p0.abs() < 1e-4 {
                Some(BgPos::Ratio(p100 / 100.0))
            } else {
                Some(BgPos::Calc {
                    px: p0,
                    ratio: pct / 100.0,
                })
            }
        }
    }
}

fn ensure_bg_layer_slots(st: &mut StyleData, count: usize) {
    if st.background_layers.is_empty() && count > 0 {
        let first_image = if let Some(ref u) = st.background_image_url {
            BackgroundLayerImage::Url(u.clone())
        } else if let Some(ref grads) = st.background_gradient
            && let Some(g) = grads.first()
        {
            BackgroundLayerImage::Gradient(g.clone())
        } else {
            BackgroundLayerImage::None
        };
        st.background_layers.push(BackgroundLayer {
            image: first_image,
            pos_x: st.background_pos_x,
            pos_y: st.background_pos_y,
            size: st.background_size,
            pattern: st.background_pattern,
            fixed: st.background_fixed,
        });
    }
    if st.background_layers.len() < count {
        let fallback = BackgroundLayer {
            image: BackgroundLayerImage::None,
            pos_x: st.background_pos_x,
            pos_y: st.background_pos_y,
            size: st.background_size,
            pattern: st.background_pattern,
            fixed: st.background_fixed,
        };
        st.background_layers.resize(count, fallback);
    }
}

fn parse_bg_layer_image(
    layer: &str,
    cc: CssColor,
    dark: bool,
    ctx: UnitContext,
) -> BackgroundLayerImage {
    let trimmed = layer.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return BackgroundLayerImage::None;
    }
    if let Some(url) = extract_css_url(trimmed) {
        return BackgroundLayerImage::Url(url);
    }
    if let Some(grads) = parse_layers(trimmed, cc, dark, ctx)
        && let Some(g) = grads.first()
    {
        return BackgroundLayerImage::Gradient(g.clone());
    }
    BackgroundLayerImage::None
}

fn invert_bg_pos(pos: BgPos) -> BgPos {
    match pos {
        BgPos::Ratio(r) => BgPos::Ratio(1.0 - r),
        BgPos::Px(px) => BgPos::Calc { px: -px, ratio: 1.0 },
        BgPos::Calc { px, ratio } => BgPos::Calc {
            px: -px,
            ratio: 1.0 - ratio,
        },
    }
}

fn radius_px_fallback(len: &LengthVal) -> f32 {
    match len {
        LengthVal::Px(n) => n.max(0.0),
        LengthVal::Percent(pct) => {
            if *pct >= 50.0 {
                9999.0
            } else {
                pct.max(0.0)
            }
        }
        other => other.resolve_or(0.0, 0.0).max(0.0),
    }
}

fn parse_border_radius_atom(tok: &str, ctx: UnitContext) -> Option<LengthVal> {
    let len = parse_length(tok.trim(), ctx)?;
    match len {
        LengthVal::Auto | LengthVal::None => None,
        LengthVal::Px(n) | LengthVal::Percent(n) if !n.is_finite() || n < 0.0 => None,
        other => Some(other),
    }
}

pub(crate) fn parse_single_border_radius_length(tok: &str, ctx: UnitContext) -> Option<LengthVal> {
    let toks = split_top_level_spaces(tok.trim());
    match toks.as_slice() {
        [first] => parse_border_radius_atom(first, ctx),
        [first, second] => {
            let a = parse_border_radius_atom(first, ctx)?;
            let _ = parse_border_radius_atom(second, ctx)?;
            Some(a)
        }
        _ => None,
    }
}

pub(crate) fn parse_border_radius_lengths(val: &str, ctx: UnitContext) -> Option<[LengthVal; 4]> {
    let before_slash = val.split('/').next().unwrap_or(val);
    let tokens = split_top_level_spaces(before_slash);
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let mut parts = Vec::with_capacity(tokens.len());
    for tok in tokens {
        parts.push(parse_border_radius_atom(tok, ctx)?);
    }
    expand_box_4(&parts)
}

fn parse_background_pos_pair(
    val: &str,
    ctx: UnitContext,
    out_x: &mut BgPos,
    out_y: &mut BgPos,
) -> bool {
    #[derive(Clone, Copy)]
    enum PosTok {
        Left,
        Right,
        Top,
        Bottom,
        Center,
        Val(BgPos),
    }
    let mut toks = Vec::new();
    for tok in split_top_level_spaces(val) {
        let low = tok.to_ascii_lowercase();
        match low.as_str() {
            "left" => toks.push(PosTok::Left),
            "right" => toks.push(PosTok::Right),
            "top" => toks.push(PosTok::Top),
            "bottom" => toks.push(PosTok::Bottom),
            "center" => toks.push(PosTok::Center),
            _ if low.ends_with('%') => {
                if let Ok(p) = low[..low.len() - 1].parse::<f32>()
                    && p.is_finite()
                {
                    toks.push(PosTok::Val(BgPos::Ratio(p / 100.0)));
                }
            }
            _ => {
                if !low.starts_with("url(")
                    && !low.starts_with("image-set(")
                    && !low.starts_with("-webkit-image-set(")
                    && !low.contains("repeat")
                    && !low.contains("gradient")
                    && let Some(pos) = parse_bg_pos_length(&low, ctx)
                {
                    toks.push(PosTok::Val(pos));
                }
            }
        }
    }
    if toks.is_empty() {
        return false;
    }
    // CSS Backgrounds & Borders 3 §3.6: 3-value and 4-value edge-offset syntax
    // (e.g. `right 10px bottom 20px`, `left 12px center`).
    if toks.len() >= 3 && toks.len() <= 4 {
        let mut hx: Option<BgPos> = None;
        let mut vy: Option<BgPos> = None;
        let mut center_seen = false;
        let mut i = 0;
        let mut ok = true;
        while i < toks.len() {
            match toks[i] {
                PosTok::Left | PosTok::Right if hx.is_none() => {
                    let from_end = matches!(toks[i], PosTok::Right);
                    i += 1;
                    let pos = if let Some(PosTok::Val(v)) = toks.get(i) {
                        i += 1;
                        if from_end { invert_bg_pos(*v) } else { *v }
                    } else {
                        BgPos::Ratio(if from_end { 1.0 } else { 0.0 })
                    };
                    hx = Some(pos);
                }
                PosTok::Top | PosTok::Bottom if vy.is_none() => {
                    let from_end = matches!(toks[i], PosTok::Bottom);
                    i += 1;
                    let pos = if let Some(PosTok::Val(v)) = toks.get(i) {
                        i += 1;
                        if from_end { invert_bg_pos(*v) } else { *v }
                    } else {
                        BgPos::Ratio(if from_end { 1.0 } else { 0.0 })
                    };
                    vy = Some(pos);
                }
                PosTok::Center if !center_seen => {
                    center_seen = true;
                    i += 1;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok && (hx.is_some() as u8) + (vy.is_some() as u8) + (center_seen as u8) == 2 {
            *out_x = hx.unwrap_or(BgPos::Ratio(0.5));
            *out_y = vy.unwrap_or(BgPos::Ratio(0.5));
            return true;
        }
    }
    let mut horiz: Option<BgPos> = None;
    let mut vert: Option<BgPos> = None;
    let mut positional: Vec<BgPos> = Vec::new();
    for tok in toks {
        match tok {
            PosTok::Left => horiz = Some(BgPos::Ratio(0.0)),
            PosTok::Right => horiz = Some(BgPos::Ratio(1.0)),
            PosTok::Top => vert = Some(BgPos::Ratio(0.0)),
            PosTok::Bottom => vert = Some(BgPos::Ratio(1.0)),
            PosTok::Center => positional.push(BgPos::Ratio(0.5)),
            PosTok::Val(p) => positional.push(p),
        }
    }
    if let Some(h) = horiz {
        *out_x = h;
    } else if let Some(&p) = positional.first() {
        *out_x = p;
    } else {
        *out_x = BgPos::Ratio(0.5);
    }
    if let Some(v) = vert {
        *out_y = v;
    } else if horiz.is_some() {
        *out_y = positional.first().copied().unwrap_or(BgPos::Ratio(0.5));
    } else {
        *out_y = positional.get(1).copied().unwrap_or(BgPos::Ratio(0.5));
    }
    true
}

pub(crate) fn parse_background_pos_pair_opt(val: &str, ctx: UnitContext) -> Option<(BgPos, BgPos)> {
    let mut x = BgPos::Ratio(0.0);
    let mut y = BgPos::Ratio(0.0);
    parse_background_pos_pair(val, ctx, &mut x, &mut y).then_some((x, y))
}

fn parse_background_pos_tokens(
    val: &str,
    ctx: UnitContext,
    style: &mut StyleData,
) {
    let _ = parse_background_pos_pair(val, ctx, &mut style.background_pos_x, &mut style.background_pos_y);
}

pub(crate) fn parse_background_pos_single(val: &str, ctx: UnitContext, horizontal: bool) -> Option<BgPos> {
    let tok = first_top_level_comma_layer(val).trim();
    if tok.is_empty() {
        return None;
    }
    let low = tok.to_ascii_lowercase();
    match low.as_str() {
        "left" if horizontal => Some(BgPos::Ratio(0.0)),
        "right" if horizontal => Some(BgPos::Ratio(1.0)),
        "top" if !horizontal => Some(BgPos::Ratio(0.0)),
        "bottom" if !horizontal => Some(BgPos::Ratio(1.0)),
        "center" => Some(BgPos::Ratio(0.5)),
        _ if low.ends_with('%') => low[..low.len() - 1]
            .parse::<f32>()
            .ok()
            .filter(|p| p.is_finite())
            .map(|p| BgPos::Ratio(p / 100.0)),
        _ => parse_bg_pos_length(&low, ctx),
    }
}

fn first_top_level_comma_layer(val: &str) -> &str {
    let bytes = val.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => return &val[..i],
                _ => {}
            }
        }
        i += 1;
    }
    val
}

fn split_top_level_slash(val: &str) -> (&str, Option<&str>) {
    let bytes = val.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'/' if depth == 0 => return (&val[..i], Some(&val[i + 1..])),
                _ => {}
            }
        }
        i += 1;
    }
    (val, None)
}

fn parse_bg_dim(tok: &str, ctx: UnitContext) -> Option<BgDim> {
    let low = tok.trim().to_ascii_lowercase();
    if low == "auto" {
        return Some(BgDim::Auto);
    }
    if low.starts_with("url(") || low.contains("repeat") || low.contains("gradient") {
        return None;
    }
    match parse_length(&low, ctx)? {
        LengthVal::Auto => Some(BgDim::Auto),
        LengthVal::None => None,
        LengthVal::Px(px) | LengthVal::Ch { fallback:px, .. } => (px.is_finite() && px >= 0.0).then_some(BgDim::Px(px)),
        LengthVal::Percent(pct) => (pct.is_finite() && pct >= 0.0).then_some(BgDim::Percent(pct)),
        len @ (LengthVal::Calc { .. } | LengthVal::Math(_)) => {
            let (p0, p100) = (len.resolve(0.0)?, len.resolve(100.0)?);
            if !p0.is_finite() || !p100.is_finite() {
                return None;
            }
            let pct = p100 - p0;
            if pct.abs() < 1e-4 {
                (p0 >= 0.0).then_some(BgDim::Px(p0))
            } else if p0.abs() < 1e-4 {
                (p100 >= 0.0).then_some(BgDim::Percent(p100))
            } else {
                Some(BgDim::Calc {
                    px: p0,
                    percent: pct,
                })
            }
        }
    }
}

fn parse_background_size_tokens(val: &str, ctx: UnitContext) -> Option<BgSize> {
    let layer = first_top_level_comma_layer(val).trim();
    if layer.is_empty() {
        return None;
    }
    let toks = split_top_level_spaces(layer);
    match toks.as_slice() {
        [t] => {
            if t.eq_ignore_ascii_case("auto") {
                Some(BgSize::Auto)
            } else if t.eq_ignore_ascii_case("cover") {
                Some(BgSize::Cover)
            } else if t.eq_ignore_ascii_case("contain") {
                Some(BgSize::Contain)
            } else {
                Some(BgSize::Dims(parse_bg_dim(t, ctx)?, BgDim::Auto))
            }
        }
        [tw, th] => {
            let w = parse_bg_dim(tw, ctx)?;
            let h = parse_bg_dim(th, ctx)?;
            if w == BgDim::Auto && h == BgDim::Auto {
                Some(BgSize::Auto)
            } else {
                Some(BgSize::Dims(w, h))
            }
        }
        _ => None,
    }
}

fn parse_background_size_shorthand_prefix(after_slash: &str, ctx: UnitContext) -> Option<BgSize> {
    let toks = split_top_level_spaces(after_slash.trim());
    let first = toks.first()?;
    if first.eq_ignore_ascii_case("cover") {
        return Some(BgSize::Cover);
    }
    if first.eq_ignore_ascii_case("contain") {
        return Some(BgSize::Contain);
    }
    let w = parse_bg_dim(first, ctx)?;
    let h = toks
        .get(1)
        .and_then(|t| parse_bg_dim(t, ctx))
        .unwrap_or(BgDim::Auto);
    if w == BgDim::Auto && h == BgDim::Auto {
        Some(BgSize::Auto)
    } else {
        Some(BgSize::Dims(w, h))
    }
}

fn parse_text_shadow(
    val: &str,
    ctx: UnitContext,
    cc: CssColor,
    dark: bool,
) -> Option<(f32, f32, CssColor)> {
    if val.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut color = cc;
    let mut nums = Vec::new();
    for tok in split_top_level_spaces(val) {
        if let Some(c) = parse_color_themed(tok, cc, dark) {
            color = c;
        } else if let Some(px) = parse_px(tok, ctx) {
            nums.push(px);
        }
    }
    if nums.len() >= 2 {
        Some((nums[0], nums[1], color))
    } else {
        None
    }
}

fn parse_grid_template_areas(val: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let row: Vec<String> = val[start..i]
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            if !row.is_empty() {
                rows.push(row);
            }
            i = (i + 1).min(bytes.len());
        } else {
            i += 1;
        }
    }
    rows
}

pub(crate) fn parse_clip_path(low: &str, ctx: UnitContext) -> Option<ClipPath> {
    if let Some(pos) = low.find("inset(") {
        let (inner, _) = parse_balanced_parens_inner(low, pos + 5)?;
        let (before_round, after_round) = match inner.split_once("round") {
            Some((a, b)) => (a, Some(b)),
            None => (inner, None),
        };
        let parts: Vec<LengthVal> = split_top_level_spaces(before_round)
            .into_iter()
            .filter_map(|p| parse_length(p, ctx))
            .filter(|l| !matches!(l, LengthVal::Auto | LengthVal::None))
            .collect();
        let edges = expand_box_4(&parts)?;
        let round = after_round
            .and_then(|r| parse_border_radius_lengths(r, ctx))
            .unwrap_or_else(|| std::array::from_fn(|_| LengthVal::Px(0.0)));
        return Some(ClipPath::Inset { edges, round });
    }
    if let Some(pos) = low.find("circle(") {
        let (inner, _) = parse_balanced_parens_inner(low, pos + 6)?;
        let inner = inner.trim();
        let (rad_str, pos_str) = match inner.split_once("at") {
            Some((a, b)) => (a.trim(), Some(b.trim())),
            None => (inner, None),
        };
        let radius = if rad_str.is_empty() || rad_str == "closest-side" {
            LengthVal::Auto
        } else if rad_str == "farthest-side" {
            LengthVal::None
        } else {
            let l = parse_length(rad_str, ctx)?;
            if matches!(l, LengthVal::Auto | LengthVal::None) {
                return None;
            }
            l
        };
        let parse_pos_tok = |tok: &str, horiz: bool| -> Option<LengthVal> {
            match tok {
                "center" => Some(LengthVal::Percent(50.0)),
                "left" if horiz => Some(LengthVal::Percent(0.0)),
                "right" if horiz => Some(LengthVal::Percent(100.0)),
                "top" if !horiz => Some(LengthVal::Percent(0.0)),
                "bottom" if !horiz => Some(LengthVal::Percent(100.0)),
                _ => parse_length(tok, ctx)
                    .filter(|l| !matches!(l, LengthVal::Auto | LengthVal::None)),
            }
        };
        let (cx, cy) = if let Some(ps) = pos_str {
            let toks = split_top_level_spaces(ps);
            match toks.as_slice() {
                [] => (LengthVal::Percent(50.0), LengthVal::Percent(50.0)),
                [a] => {
                    if matches!(*a, "top" | "bottom") {
                        (LengthVal::Percent(50.0), parse_pos_tok(a, false)?)
                    } else {
                        (parse_pos_tok(a, true)?, LengthVal::Percent(50.0))
                    }
                }
                [a, b, ..] => (parse_pos_tok(a, true)?, parse_pos_tok(b, false)?),
            }
        } else {
            (LengthVal::Percent(50.0), LengthVal::Percent(50.0))
        };
        return Some(ClipPath::Circle { radius, cx, cy });
    }
    if let Some(pos) = low.find("polygon(") {
        let (inner, _) = parse_balanced_parens_inner(low, pos + 7)?;
        let raw_pts = crate::values::split_top_level_commas(inner);
        let mut evenodd = false;
        let mut pts = Vec::new();
        for (idx, p) in raw_pts.iter().enumerate() {
            let p = p.trim();
            if idx == 0 && (p == "nonzero" || p == "evenodd") {
                evenodd = p == "evenodd";
                continue;
            }
            if pts.len() >= 256 {
                return None;
            }
            let coords = split_top_level_spaces(p);
            if coords.len() != 2 {
                return None;
            }
            let x = parse_length(coords[0], ctx)
                .filter(|l| !matches!(l, LengthVal::Auto | LengthVal::None))?;
            let y = parse_length(coords[1], ctx)
                .filter(|l| !matches!(l, LengthVal::Auto | LengthVal::None))?;
            pts.push((x, y));
        }
        if !pts.is_empty() {
            return Some(ClipPath::Polygon {
                evenodd,
                points: pts,
            });
        }
    }
    None
}

fn decode_css_escape(s: &str, backslash_idx: usize) -> Option<(Option<char>, usize)> {
    let rest = s.get(backslash_idx + 1..)?;
    let mut chars = rest.chars();
    let first = chars.next()?;
    if first == '\r' {
        let mut consumed = 2;
        if chars.as_str().starts_with('\n') {
            consumed += 1;
        }
        return Some((None, consumed));
    }
    if matches!(first, '\n' | '\x0c') {
        return Some((None, 2));
    }
    if first.is_ascii_hexdigit() {
        let mut value = first.to_digit(16)?;
        let mut consumed = 1 + first.len_utf8();
        for _ in 1..6 {
            let Some(next) = chars.clone().next().and_then(|c| c.to_digit(16)) else {
                break;
            };
            chars.next();
            consumed += 1;
            value = value * 16 + next;
        }
        if chars.as_str().starts_with("\r\n") {
            consumed += 2;
        } else if chars.as_str().starts_with([' ', '\t', '\r', '\n', '\x0c']) {
            consumed += 1;
        }
        let ch = char::from_u32(value)
            .filter(|&c| c != '\0')
            .unwrap_or('\u{fffd}');
        return Some((Some(ch), consumed));
    }
    Some((Some(first), 1 + first.len_utf8()))
}

fn parse_quoted_css_string(s: &str) -> Option<(String, usize)> {
    if let Some((decoded, tail)) = crate::values::css_string(s) {
        return Some((decoded, s.len() - tail.len()));
    }
    let bytes = s.as_bytes();
    let q = *bytes.first()?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let mut out = String::new();
    let mut i = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if let Some((ch_opt, step)) = decode_css_escape(s, i) {
                if let Some(ch) = ch_opt {
                    out.push(ch);
                }
                i += step;
                continue;
            }
        }
        if b == q {
            return Some((out, i + 1));
        }
        let ch = s[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_url_fn_at(s: &str) -> Option<(String, usize)> {
    // Caller ensures `s` starts with ASCII `url(`.
    let rest = &s[4..];
    let lead = rest.len() - rest.trim_start().len();
    let after_ws = &rest[lead..];
    if after_ws.starts_with('"') || after_ws.starts_with('\'') {
        let (url, consumed) = parse_quoted_css_string(after_ws)?;
        let tail = &after_ws[consumed..];
        let close = tail.find(')')?;
        if !url.is_empty() {
            return Some((url, 4 + lead + consumed + close + 1));
        }
        return None;
    }
    let bytes = after_ws.as_bytes();
    let is_data = bytes.get(..5).is_some_and(|v| v.eq_ignore_ascii_case(b"data:"));
    let mut out = String::new();
    let mut i = 0usize;
    let mut nested_parens = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if let Some((ch_opt, step)) = decode_css_escape(after_ws, i) {
                if let Some(ch) = ch_opt {
                    out.push(ch);
                }
                i += step;
                continue;
            }
        }
        if b == b'(' && is_data {
            nested_parens += 1;
            out.push('(');
            i += 1;
            continue;
        }
        // An unquoted URL cannot contain a literal opening parenthesis or
        // quote. In particular, url(path(...)) is not a relative filename.
        // Escaped delimiters were consumed above. Keep the existing tolerant
        // handling of inline data URLs used for SVG backgrounds.
        if !is_data && matches!(b, b'(' | b'\'' | b'"') {
            return None;
        }
        if b == b')' {
            if nested_parens > 0 {
                nested_parens -= 1;
                out.push(')');
                i += 1;
                continue;
            }
            let u = out.trim();
            return (!u.is_empty()).then(|| (u.to_owned(), 4 + lead + i + 1));
        }
        let ch = after_ws[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_balanced_parens_inner(s: &str, open_idx: usize) -> Option<(&str, usize)> {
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
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((&s[open_idx + 1..i], i + 1));
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn extract_image_set_url(inner: &str) -> Option<String> {
    let mut best: Option<(f32, String)> = None;
    for candidate in crate::values::split_top_level_commas(inner) {
        let c = candidate.trim();
        if c.is_empty() {
            continue;
        }
        let low = c.to_ascii_lowercase();
        // Skip image formats unsupported in zero-capability AppContainer
        if low.contains("image/avif") || low.contains("image/jxl") || low.contains("image/heic") {
            continue;
        }
        let (url, rest) = if c.starts_with('"') || c.starts_with('\'') {
            let (u, n) = parse_quoted_css_string(c)?;
            (u, &c[n..])
        } else if c.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url(")) {
            let (u, n) = parse_url_fn_at(c)?;
            (u, &c[n..])
        } else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let mut density = 1.0f32;
        for tok in split_top_level_spaces(rest) {
            let t = tok.to_ascii_lowercase();
            if let Some(num) = t.strip_suffix("dppx").or_else(|| t.strip_suffix('x'))
                && let Ok(v) = num.parse::<f32>()
                && v.is_finite()
                && v > 0.0
            {
                density = v;
            }
        }
        let score = (density - 1.0).abs();
        if best.as_ref().is_none_or(|(best_score, _)| score < *best_score) {
            best = Some((score, url));
        }
    }
    best.map(|(_, u)| u)
}

pub(crate) fn extract_css_url(val: &str) -> Option<String> {
    let bytes = val.as_bytes();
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
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b >= 0x80 {
            i += 1;
            continue;
        }
        let prev_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'-'
                || bytes[i - 1] == b'_');
        if !prev_ident {
            let slice = &val[i..];
            if slice
                .get(..18)
                .is_some_and(|p| p.eq_ignore_ascii_case("-webkit-image-set("))
                && let Some((inner, end)) = parse_balanced_parens_inner(slice, 17)
            {
                if let Some(u) = extract_image_set_url(inner) {
                    return Some(u);
                }
                i += end;
                continue;
            }
            if slice
                .get(..10)
                .is_some_and(|p| p.eq_ignore_ascii_case("image-set("))
                && let Some((inner, end)) = parse_balanced_parens_inner(slice, 9)
            {
                if let Some(u) = extract_image_set_url(inner) {
                    return Some(u);
                }
                i += end;
                continue;
            }
            if slice.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url("))
                && let Some((u, _)) = parse_url_fn_at(slice)
            {
                return Some(u);
            }
        }
        i += 1;
    }
    None
}

fn tokenize_grid_track_list(val: &str) -> Vec<&str> {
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
        if bytes[i] == b'[' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push(&val[start..i]);
        } else {
            let start = i;
            let mut paren_depth = 0i32;
            while i < bytes.len() {
                match bytes[i] {
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = (paren_depth - 1).max(0),
                    b'[' if paren_depth == 0 => break,
                    b if b.is_ascii_whitespace() && paren_depth == 0 => break,
                    _ => {}
                }
                i += 1;
            }
            if i > start {
                out.push(&val[start..i]);
            }
        }
    }
    out
}

fn parse_grid_tracks_with_names(
    val: &str,
    ctx: UnitContext,
) -> (Vec<GridTrack>, Vec<Vec<String>>, Option<f32>) {
    if val.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("subgrid")) {
        return match crate::validate::subgrid_line_names(&val[7..]) {
            Some(names) => (vec![GridTrack::Subgrid], names, None),
            None => (Vec::new(), Vec::new(), None),
        };
    }
    parse_grid_tracks(val, ctx, 0)
}

fn parse_grid_tracks(val: &str, ctx: UnitContext, depth: usize)
    -> (Vec<GridTrack>, Vec<Vec<String>>, Option<f32>) {
    const LIMIT: usize = 1024;
    if depth > 16 { return (Vec::new(), Vec::new(), None); }
    let mut tracks = Vec::new();
    let mut line_names: Vec<Vec<String>> = vec![Vec::new()];
    let mut auto_min = None;

    for tok in tokenize_grid_track_list(val) {
        if let Some(bracketed) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let idx = tracks.len();
            while line_names.len() <= idx {
                line_names.push(Vec::new());
            }
            for name in bracketed.split_whitespace() {
                let unescaped = crate::values::unescape_css_ident(name);
                if line_names[idx].len() < 64 && unescaped.len() <= 256 {
                    line_names[idx].push(unescaped);
                }
            }
            continue;
        }
        if tracks.len() >= LIMIT { break; }
        let low = tok.to_ascii_lowercase();
        if let Some(inner) = low.strip_prefix("repeat(").and_then(|x| x.strip_suffix(')')) {
            if let Some((count_str, pattern)) = inner.split_once(',') {
                let c = count_str.trim();
                if c == "auto-fit" || c == "auto-fill" {
                    let resolve_auto_track = |s: &str| -> Option<f32> {
                        match parse_length(s.trim(), ctx)? {
                            LengthVal::Px(p) if p.is_finite() && p > 0.0 => Some(p.max(1.0)),
                            LengthVal::Percent(pct) if pct.is_finite() && pct > 0.0 => {
                                Some((ctx.viewport_w * pct / 100.0).max(1.0))
                            }
                            len @ (LengthVal::Calc { .. } | LengthVal::Math(_)) => len
                                .resolve(ctx.viewport_w)
                                .filter(|p| p.is_finite() && *p > 0.0)
                                .map(|p| p.max(1.0)),
                            _ => None,
                        }
                    };
                    let pat = pattern.trim();
                    if let Some(mm) = pat
                        .strip_prefix("minmax(")
                        .and_then(|x| x.strip_suffix(')'))
                    {
                        let args = crate::values::split_top_level_commas(mm);
                        if let [lo, hi] = args.as_slice() {
                            if let Some(min_px) = resolve_auto_track(lo).or_else(|| resolve_auto_track(hi)) {
                                auto_min = Some(min_px);
                            }
                        }
                    } else if let Some(track_px) = resolve_auto_track(pat) {
                        auto_min = Some(track_px);
                    }
                } else if let Ok(n) = c.parse::<usize>() {
                    // Preserve case-sensitive line names and merge adjacent
                    // boundaries at the ends of repeated track lists.
                    let original = tok.split_once(',').and_then(|(_, r)| r.strip_suffix(')')).unwrap_or(pattern);
                    let (sub, names, _) = parse_grid_tracks(original, ctx, depth + 1);
                    if !sub.is_empty() {
                        for _ in 0..n.min(LIMIT) {
                            let count = sub.len().min(LIMIT - tracks.len());
                            if count == 0 { break; }
                            let at = tracks.len();
                            tracks.extend_from_slice(&sub[..count]);
                            line_names.resize_with(tracks.len() + 1, Vec::new);
                            for (i, line) in names.iter().take(count + 1).enumerate() {
                                let dest = &mut line_names[at + i];
                                for name in line.iter().take(64) {
                                    if dest.len() < 64 && name.len() <= 256 && !dest.contains(name) {
                                        dest.push(name.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else if low.starts_with("fit-content(") && tok.ends_with(')') {
            let arg = tok[12..tok.len() - 1].trim();
            if let Some(len) = parse_nonneg_padding(arg, ctx) {
                tracks.push(GridTrack::FitContent(len));
            } else {
                tracks.push(GridTrack::Auto);
            }
        } else if let Some(fr_str) = low.strip_suffix("fr") {
            if let Ok(fr) = fr_str.trim().parse::<f32>() && fr.is_finite() {
                tracks.push(GridTrack::Fr(fr.max(0.0)));
            }
        } else if low == "min-content" {
            tracks.push(GridTrack::MinContent);
        } else if low == "max-content" {
            tracks.push(GridTrack::MaxContent);
        } else if low == "auto" {
            tracks.push(GridTrack::Auto);
        } else if let Some(mm) = low.strip_prefix("minmax(").and_then(|x| x.strip_suffix(')')) {
            let args = crate::values::split_top_level_commas(mm);
            if let [lo, hi] = args.as_slice() {
                // A track breadth is a single size and cannot nest repeat/minmax.
                let breadth = |s: &str| {
                    if s.contains("repeat(") || s.contains("minmax(") { return None; }
                    let (mut sizes, _, _) = parse_grid_tracks(s.trim(), ctx, depth + 1);
                    (sizes.len() == 1).then(|| sizes.pop().unwrap())
                };
                if let (Some(min), Some(max)) = (breadth(lo), breadth(hi))
                    && !matches!(min, GridTrack::Fr(_))
                {
                    tracks.push(GridTrack::MinMax(Box::new((min, max))));
                }
            }
        } else if let Some(len) = parse_length(tok, ctx) {
            match len {
                v @ LengthVal::Math(_) => tracks.push(GridTrack::Math(v)),
                LengthVal::Px(p) => tracks.push(GridTrack::Px(p.max(0.0))),
                LengthVal::Percent(p) => tracks.push(GridTrack::Percent(p.max(0.0))),
                LengthVal::Calc { px, percent } => tracks.push(GridTrack::Calc { px, percent }),
                _ => tracks.push(GridTrack::Auto),
            }
        }
    }
    while line_names.len() <= tracks.len() {
        line_names.push(Vec::new());
    }

    (tracks, line_names, auto_min)
}

/// Computed styles for the generated view-transition pseudo-element tree of
/// one named participant.
#[derive(Clone, Debug, Default)]
pub struct ViewTransitionPseudoStyles {
    pub group: ComputedStyle,
    pub image_pair: ComputedStyle,
    pub old: ComputedStyle,
    pub new: ComputedStyle,
}

/// Computed styles for `::view-transition` plus every captured participant,
/// along with the `@keyframes` definitions visible to the document.
#[derive(Clone, Debug, Default)]
pub struct ViewTransitionStyles {
    pub root: ComputedStyle,
    pub groups: HashMap<String, ViewTransitionPseudoStyles>,
    pub keyframes: HashMap<String, std::sync::Arc<[crate::motion::Frame]>>,
}

struct VtCandidate<'a> {
    important: bool,
    origin: u8,
    layer: u32,
    specificity: Specificity,
    order: u32,
    decl: &'a Declaration,
}

fn vt_selector_matches(
    selector: &crate::selector::ComplexSelector,
    want: PseudoElement,
    name: &str,
) -> bool {
    if selector.pseudo_element != Some(want) {
        return false;
    }
    if selector.parts.len() != 1 || !selector.combinators.is_empty() {
        return false;
    }
    let part = &selector.parts[0];
    if part.id.is_some() || !part.classes.is_empty() || !part.attrs.is_empty() {
        return false;
    }
    if part
        .tag
        .as_deref()
        .is_some_and(|tag| !tag.eq_ignore_ascii_case("html"))
    {
        return false;
    }
    if part
        .pseudos
        .iter()
        .any(|p| !matches!(p, crate::selector::PseudoClass::Root))
    {
        return false;
    }
    match want {
        PseudoElement::ViewTransitionRoot => selector.view_transition_arg.is_none(),
        _ => selector
            .view_transition_arg
            .as_deref()
            .is_some_and(|arg| arg == "*" || arg == name),
    }
}

fn compute_vt_pseudo(
    sheets: &[&Stylesheet],
    viewport: MediaViewport,
    root_style: &ComputedStyle,
    want: PseudoElement,
    name: &str,
) -> ComputedStyle {
    let mut candidates: Vec<VtCandidate<'_>> = Vec::new();
    let mut order = 0u32;
    let mut media_cache: HashMap<&str, bool> = HashMap::new();
    for (sheet_index, sheet) in sheets.iter().enumerate() {
        for rule in &sheet.rules {
            if let Some(cond) = &rule.media_condition {
                let matched = *media_cache
                    .entry(cond.as_str())
                    .or_insert_with(|| matches_media_query(cond, viewport));
                if !matched {
                    continue;
                }
            }
            if !rule.containers.is_empty() {
                continue;
            }
            for selector in &rule.selectors {
                order = order.wrapping_add(1);
                if !vt_selector_matches(selector, want, name) {
                    continue;
                }
                let layer = rule.layer.map_or(u32::MAX, |l| l as u32);
                for decl in &rule.declarations {
                    candidates.push(VtCandidate {
                        important: decl.important,
                        origin: sheet_index as u8,
                        layer,
                        specificity: selector.specificity,
                        order,
                        decl,
                    });
                }
            }
        }
    }
    candidates.sort_by_key(|c| {
        (
            u8::from(c.important),
            if c.important { u8::from(c.origin == 0) } else { c.origin },
            if c.important { u32::MAX - c.layer } else { c.layer },
            c.specificity,
            c.order,
        )
    });
    let mut style = ComputedStyle::inherit_from(root_style);
    let custom: Vec<(&str, &str)> = candidates
        .iter()
        .filter(|c| c.decl.property.starts_with("--"))
        .map(|c| (c.decl.property.as_str(), c.decl.value.trim()))
        .collect();
    if !custom.is_empty() {
        style.custom_props.cascade(custom.into_iter());
    }
    for candidate in candidates {
        let prop = candidate.decl.property.as_str();
        if prop.starts_with("--") {
            continue;
        }
        let value = style
            .custom_props
            .substitute(&candidate.decl.value)
            .into_owned();
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ctx = UnitContext {
            font_size: style.font_size,
            root_font_size: 16.0,
            viewport_w: viewport.width,
            viewport_h: viewport.height,
            container: None,
        };
        let decl_ctx = DeclarationContext {
            units: ctx,
            color: style.color,
        };
        apply_declaration(&mut style, root_style, prop, trimmed, decl_ctx, ctx);
    }
    style
}

/// Computes the UA + author styles of the view-transition pseudo tree for the
/// given participant names. Matching ignores element selectors before the
/// pseudo-element and honours the argument (`*` or an exact name).
pub fn compute_view_transition_styles(
    author_sheets: &[&Stylesheet],
    viewport: MediaViewport,
    root_style: &ComputedStyle,
    names: &[String],
) -> ViewTransitionStyles {
    let mut sheets: Vec<&Stylesheet> = Vec::with_capacity(author_sheets.len() + 1);
    sheets.push(ua_stylesheet());
    sheets.extend_from_slice(author_sheets);
    let mut keyframes = HashMap::new();
    for sheet in &sheets {
        for kf in &sheet.keyframes {
            if kf
                .media
                .as_ref()
                .is_none_or(|q| matches_media_query(q, viewport))
            {
                keyframes.insert(kf.name.clone(), kf.frames.clone());
            }
        }
    }
    let root = compute_vt_pseudo(
        &sheets,
        viewport,
        root_style,
        PseudoElement::ViewTransitionRoot,
        "",
    );
    let mut groups = HashMap::new();
    for name in names {
        groups.insert(
            name.clone(),
            ViewTransitionPseudoStyles {
                group: compute_vt_pseudo(
                    &sheets,
                    viewport,
                    root_style,
                    PseudoElement::ViewTransitionGroup,
                    name,
                ),
                image_pair: compute_vt_pseudo(
                    &sheets,
                    viewport,
                    root_style,
                    PseudoElement::ViewTransitionImagePair,
                    name,
                ),
                old: compute_vt_pseudo(
                    &sheets,
                    viewport,
                    root_style,
                    PseudoElement::ViewTransitionOld,
                    name,
                ),
                new: compute_vt_pseudo(
                    &sheets,
                    viewport,
                    root_style,
                    PseudoElement::ViewTransitionNew,
                    name,
                ),
            },
        );
    }
    ViewTransitionStyles {
        root,
        groups,
        keyframes,
    }
}

#[cfg(test)]
mod stacking_and_bg_tests {
    use super::*;
    use ferrum_html::parse_html;

    fn styles_for(html: &str, css: &str) -> (Document, HashMap<NodeId, ComputedStyle>) {
        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 800.0,
                height: 600.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        (doc, styles)
    }

    #[test]
    fn lab_support_query_selects_translucent_shadow_with_custom_properties() {
        let (doc,styles) = styles_for(
            "<html><body><div id=card></div></body></html>",
            ":root { --ink: #edf2f4; --depth: 0 12px 32px var(--ink) }
             @supports (color:color-mix(in lab,red,red)) {
                :root { --depth: 0 12px 32px color-mix(in srgb,var(--ink) 8%,transparent) }
             }
             #card { box-shadow: var(--depth) }",
        );
        let card = &styles[&doc.get_element_by_id("card").unwrap()];
        assert_eq!(card.box_shadows.len(), 1);
        assert_eq!(card.box_shadows[0].color, CssColor::rgba(237,242,244,20));
    }

    #[test]
    fn explicitly_inherited_line_crosses_an_atomic_boundary() {
        let (doc, styles) = styles_for(
            "<div id=parent><span id=a></span><span id=b></span><span id=c></span><span id=d></span><span id=e></span></div>",
            "#parent{text-decoration:underline line-through}
             span{display:inline-block}#a{text-decoration:inherit}
             #b{position:absolute;text-decoration-line:inherit}
             #c{float:left;text-decoration:inherit}#d{text-decoration:unset}",
        );
        for id in ["a","b","c","d","e"] {
            let st=&styles[&doc.get_element_by_id(id).unwrap()];
            let explicit=matches!(id,"a"|"b"|"c");
            assert_eq!((st.underline,st.line_through),(explicit,explicit),"{id}");
        }
    }

    #[test]
    fn link_decorations_stop_at_atomic_and_out_of_flow_boxes() {
        let (doc, styles) = styles_for(
            r#"<a href="/"><span id=inline>title</span><span id=badge><span id=inner>New</span></span>
               <span id=fixed>0:30</span><span id=float>rating</span><span id=atomic>count</span>
               <span id=own>old</span></a>"#,
            "#inline{text-decoration:none}#badge{position:absolute;display:flex}
             #fixed{position:fixed}#float{float:left}#atomic{display:inline-grid}
             #own{display:inline-block;text-decoration:line-through}",
        );
        let st = |id| &styles[&doc.get_element_by_id(id).unwrap()];
        assert!(st("inline").underline);
        for id in ["badge", "inner", "fixed", "float", "atomic", "own"] {
            assert!(!st(id).underline, "{id}");
        }
        assert!(st("own").line_through);
    }

    #[test]
    fn stacking_context_creators_and_css_wide_resets() {
        let html = r#"<html><body>
            <div id="bf"></div>
            <div id="bf_none"></div>
            <div id="cp"></div>
            <div id="cp_none"></div>
            <div id="mb"></div>
            <div id="mb_norm"></div>
            <div id="persp"></div>
            <div id="p3d"></div>
            <div id="c_layout"></div>
            <div id="c_paint"></div>
            <div id="c_content"></div>
            <div id="c_strict"></div>
            <div id="c_size"></div>
            <div id="ctype"></div>
            <div id="wc_t"></div>
            <div id="wc_o"></div>
            <div id="wc_sp"></div>
            <div id="t3d"></div>
            <div id="ind_tr"></div>
            <div id="zcalc"></div>
            <div id="reset" class="all_sc"></div>
        </body></html>"#;
        let css = r#"
            #bf { backdrop-filter: blur(8px); }
            #bf_none { backdrop-filter: blur(8px); backdrop-filter: none; }
            #cp { clip-path: inset(0px); }
            #cp_none { clip-path: circle(50%); clip-path: none; }
            #mb { mix-blend-mode: multiply; }
            #mb_norm { mix-blend-mode: screen; mix-blend-mode: normal; }
            #persp { perspective: 600px; }
            #p3d { transform-style: preserve-3d; }
            #c_layout { contain: layout; }
            #c_paint { contain: paint; }
            #c_content { contain: content; }
            #c_strict { contain: strict; }
            #c_size { contain: size style; }
            #ctype { container-type: inline-size; }
            #wc_t { will-change: transform; }
            #wc_o { will-change: opacity; }
            #wc_sp { will-change: scroll-position; }
            #t3d { transform: translate3d(0, 0, 0); }
            #ind_tr { translate: 0px 0px; }
            #zcalc { position: relative; z-index: calc(2 + 3); }
            .all_sc {
                backdrop-filter: blur(4px);
                clip-path: inset(2px);
                mix-blend-mode: overlay;
                perspective: 500px;
                transform-style: preserve-3d;
                contain: strict;
                will-change: transform, opacity;
            }
            #reset {
                backdrop-filter: initial;
                clip-path: initial;
                mix-blend-mode: initial;
                perspective: initial;
                transform-style: initial;
                contain: initial;
                will-change: initial;
            }
        "#;
        let (doc, styles) = styles_for(html, css);
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];

        for id in [
            "bf", "cp", "mb", "persp", "p3d", "c_layout", "c_paint", "c_content", "c_strict",
            "wc_t", "wc_o", "t3d", "ind_tr", "zcalc",
        ] {
            assert!(
                st(id).creates_stacking_context(false),
                "expected #{id} to create a stacking context"
            );
        }
        // Per W3C CSS Containment 3 & Chrome 158, `container-type: inline-size`
        // does not imply layout containment / stacking context.
        for id in ["bf_none", "cp_none", "mb_norm", "c_size", "ctype", "wc_sp", "reset"] {
            assert!(
                !st(id).creates_stacking_context(false),
                "expected #{id} NOT to create a stacking context"
            );
        }

        // Containing-block properties (affect fixed/absolute descendants)
        for id in [
            "bf", "persp", "p3d", "c_layout", "c_paint", "c_content", "c_strict", "wc_t",
            "t3d", "ind_tr",
        ] {
            assert!(
                st(id).establishes_containing_block(),
                "expected #{id} to establish a containing block"
            );
        }
        for id in ["cp", "mb", "ctype", "wc_o", "wc_sp", "c_size", "reset"] {
            assert!(
                !st(id).establishes_containing_block(),
                "expected #{id} NOT to establish a containing block"
            );
        }
        assert!(st("zcalc").has_z_index);
        assert_eq!(st("zcalc").z_index, 5);
    }

    #[test]
    fn invalid_box_shorthand_cannot_drop_only_the_bad_component() {
        let (doc, styles) = styles_for(
            "<div id='shelf'></div>",
            "#shelf { margin:2px 3px; margin:unset -16px; margin-block:bad 4px;
               padding:16px 0; padding:inline 2px; padding-inline:4px 5px 6px;
               padding-block:auto 7px; padding:-4px 5px; inset:0 auto; inset:none 3px }",
        );
        let st = &styles[&doc.get_element_by_id("shelf").unwrap()];
        assert_eq!(st.margin_top, LengthVal::Px(2.));
        assert_eq!(st.margin_left, LengthVal::Px(3.));
        assert_eq!(st.padding_top, LengthVal::Px(16.));
        assert_eq!(st.padding_right, LengthVal::Px(0.));
        assert_eq!(st.top, LengthVal::Px(0.));
        assert_eq!(st.left, LengthVal::Auto);
    }

    #[test]
    fn single_bg_image_survives_multivalue_bg_props_and_four_value_bg_pos() {
        let html = r#"<html><body>
            <div id="sprite"></div>
            <div id="pos4"></div>
            <div id="pos2"></div>
        </body></html>"#;
        let css = r#"
            #sprite {
                background-image: url('/duck.jpg');
                background-size: 300% 300%, cover;
                background-repeat: no-repeat, no-repeat;
                background-position: 50% 100%, center;
            }
            #pos4 {
                background-position: right 10px bottom 20px;
            }
            #pos2 {
                background-position: left 20px;
            }
        "#;
        let (doc, styles) = styles_for(html, css);
        let sp = &styles[&doc.get_element_by_id("sprite").unwrap()];
        assert_eq!(sp.background_image_urls(), vec!["/duck.jpg"]);
        assert_eq!(
            sp.background_layers[0].size,
            BgSize::Dims(BgDim::Percent(300.0), BgDim::Percent(300.0))
        );
        assert_eq!(sp.background_layers[0].pos_x, BgPos::Ratio(0.5));
        assert_eq!(sp.background_layers[0].pos_y, BgPos::Ratio(1.0));

        let p4 = &styles[&doc.get_element_by_id("pos4").unwrap()];
        assert_eq!(p4.background_pos_x, BgPos::Calc { px: -10.0, ratio: 1.0 });
        assert_eq!(p4.background_pos_y, BgPos::Calc { px: -20.0, ratio: 1.0 });

        let p2 = &styles[&doc.get_element_by_id("pos2").unwrap()];
        assert_eq!(p2.background_pos_x, BgPos::Ratio(0.0));
        assert_eq!(p2.background_pos_y, BgPos::Px(20.0));
    }

    #[test]
    fn ua_checkbox_html_defaults_and_rich_positioned_after() {
        let html = r#"<html><body>
            <input id="chk" type="checkbox" style="appearance: none">
            <div id="host"></div>
        </body></html>"#;
        let css = r#"
            #host::after {
                content: "✓";
                position: absolute;
                inset: 0;
                z-index: 3;
                border: 1px solid #2563eb;
                background-color: rgba(59, 130, 246, 0.3);
            }
        "#;
        let (doc, styles) = styles_for(html, css);
        let html_st = &styles[&doc.document_element().unwrap()];
        assert_eq!(html_st.background_color.a, 0, "html UA background must be transparent");

        let chk_st = &styles[&doc.get_element_by_id("chk").unwrap()];
        assert!(chk_st.appearance_none);
        assert_eq!(chk_st.background_color.a, 0, "appearance:none checkbox must be transparent");
        assert_eq!(chk_st.border_top_width, 0.0, "appearance:none checkbox must have no UA border");

        let host_st = &styles[&doc.get_element_by_id("host").unwrap()];
        assert!(host_st.after_positioned.is_none(), "rich positioned ::after must not double-render");
        let after = host_st.after_block.as_deref().expect("expected after_block");
        assert!(after.has_z_index && after.z_index == 3);
        assert_eq!(after.border_top_width, 1.0);
    }

    #[test]
    fn logical_border_and_float_flip_under_direction_rtl() {
        let html = r#"<html><body>
            <div id="ltr" dir="ltr">
                <div id="b_ltr"></div>
                <div id="f_start_ltr"></div>
                <div id="f_end_ltr"></div>
            </div>
            <div id="rtl" dir="rtl">
                <div id="b_rtl"></div>
                <div id="f_start_rtl"></div>
                <div id="f_end_rtl"></div>
            </div>
        </body></html>"#;
        let css = r#"
            #b_ltr, #b_rtl {
                border-inline-start: 3px solid #de103e;
                border-inline-end: 1px solid #202227;
            }
            #f_start_ltr, #f_start_rtl { float: inline-start; clear: inline-start; }
            #f_end_ltr, #f_end_rtl { float: inline-end; clear: inline-end; }
        "#;
        let (doc, styles) = styles_for(html, css);

        let b_ltr = &styles[&doc.get_element_by_id("b_ltr").unwrap()];
        assert!(!b_ltr.direction_rtl);
        assert_eq!(b_ltr.border_left_width, 3.0);
        assert_eq!(b_ltr.border_right_width, 1.0);
        assert_eq!(b_ltr.border_left_color, CssColor::rgb(0xde, 0x10, 0x3e));

        let b_rtl = &styles[&doc.get_element_by_id("b_rtl").unwrap()];
        assert!(b_rtl.direction_rtl);
        assert_eq!(b_rtl.border_right_width, 3.0);
        assert_eq!(b_rtl.border_left_width, 1.0);
        assert_eq!(b_rtl.border_right_color, CssColor::rgb(0xde, 0x10, 0x3e));

        let fs_ltr = &styles[&doc.get_element_by_id("f_start_ltr").unwrap()];
        let fe_ltr = &styles[&doc.get_element_by_id("f_end_ltr").unwrap()];
        assert_eq!(fs_ltr.float, FloatMode::Left);
        assert_eq!(fs_ltr.clear, ClearMode::Left);
        assert_eq!(fe_ltr.float, FloatMode::Right);
        assert_eq!(fe_ltr.clear, ClearMode::Right);

        let fs_rtl = &styles[&doc.get_element_by_id("f_start_rtl").unwrap()];
        let fe_rtl = &styles[&doc.get_element_by_id("f_end_rtl").unwrap()];
        assert_eq!(fs_rtl.float, FloatMode::Right);
        assert_eq!(fs_rtl.clear, ClearMode::Right);
        assert_eq!(fe_rtl.float, FloatMode::Left);
        assert_eq!(fe_rtl.clear, ClearMode::Left);
    }

    #[test]
    fn ua_form_controls_match_blink_defaults() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <input id="text">
                <input id="search" type="search">
                <input id="email" type="email">
                <input id="password" type="password">
                <input id="submit" type="submit">
                <input id="button" type="button">
                <input id="reset" type="reset">
                <button id="btn">ok</button>
                <textarea id="ta"></textarea>
                <select id="sel"><option>one</option></select>
                <input id="cb" type="checkbox">
                <input id="radio" type="radio">
                <input id="range" type="range">
                <input id="file" type="file">
                <input id="hidden" type="hidden">
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        for id in ["text", "email", "password"] {
            let s = st(id);
            assert_eq!(s.display, Display::InlineBlock, "{id}");
            assert_eq!(s.box_sizing, BoxSizing::ContentBox, "{id}");
            assert_eq!(s.padding_top, LengthVal::Px(1.0), "{id}");
            assert_eq!(s.padding_right, LengthVal::Px(2.0), "{id}");
            assert_eq!(s.padding_bottom, LengthVal::Px(1.0), "{id}");
            assert_eq!(s.padding_left, LengthVal::Px(2.0), "{id}");
            assert_eq!(s.border_top_width, 2.0, "{id}");
            assert_eq!(s.border_styles[0], BorderStyle::Inset, "{id}");
            assert_eq!(s.border_top_color, CssColor::rgb(118, 118, 118), "{id}");
            assert!(
                s.border_radius_len.iter().all(|r| *r == LengthVal::Px(0.0)),
                "{id}: {:?}",
                s.border_radius_len
            );
            assert!((s.font_size - 13.3333).abs() < 0.001, "{id}");
            assert_eq!(s.font_family, "Arial", "{id}");
            assert_eq!(s.color, CssColor::rgb(0, 0, 0), "{id}");
            assert_eq!(s.background_color, CssColor::rgb(255, 255, 255), "{id}");
        }
        assert_eq!(st("search").box_sizing, BoxSizing::BorderBox);
        for id in ["submit", "button", "reset", "btn"] {
            let s = st(id);
            assert_eq!(s.box_sizing, BoxSizing::BorderBox, "{id}");
            assert_eq!(s.padding_top, LengthVal::Px(1.0), "{id}");
            assert_eq!(s.padding_right, LengthVal::Px(6.0), "{id}");
            assert_eq!(s.padding_bottom, LengthVal::Px(1.0), "{id}");
            assert_eq!(s.padding_left, LengthVal::Px(6.0), "{id}");
            assert_eq!(s.border_top_width, 2.0, "{id}");
            assert_eq!(s.border_styles[0], BorderStyle::Outset, "{id}");
            assert_eq!(s.background_color, CssColor::rgb(240, 240, 240), "{id}");
            assert!(
                s.border_radius_len.iter().all(|r| *r == LengthVal::Px(0.0)),
                "{id}: {:?}",
                s.border_radius_len
            );
        }
        let ta = st("ta");
        assert_eq!(ta.box_sizing, BoxSizing::ContentBox);
        assert_eq!(ta.padding_top, LengthVal::Px(2.0));
        assert_eq!(ta.border_top_width, 1.0);
        assert_eq!(ta.font_family, "monospace");
        assert!((ta.font_size - 13.3333).abs() < 0.001);
        let sel = st("sel");
        assert_eq!(sel.box_sizing, BoxSizing::BorderBox);
        assert_eq!(sel.padding_top, LengthVal::Px(0.0));
        assert_eq!(sel.border_top_width, 1.0);
        assert_eq!(sel.border_top_color, CssColor::rgb(118, 118, 118));
        let cb = st("cb");
        assert_eq!(cb.box_sizing, BoxSizing::BorderBox);
        assert_eq!(cb.width, LengthVal::Px(13.0));
        assert_eq!(cb.height, LengthVal::Px(13.0));
        assert_eq!(cb.border_top_width, 0.0);
        assert_eq!(cb.background_color.a, 0);
        let radio = st("radio");
        assert_eq!(radio.border_top_width, 0.0);
        assert_eq!(radio.background_color.a, 0);
        let range = st("range");
        assert_eq!(range.box_sizing, BoxSizing::ContentBox);
        assert_eq!(range.border_top_width, 0.0);
        let file = st("file");
        assert_eq!(file.box_sizing, BoxSizing::ContentBox);
        assert_eq!(file.padding_top, LengthVal::Px(0.0));
        assert_eq!(file.border_top_width, 0.0);
        assert_eq!(file.background_color.a, 0);
        assert_eq!(st("hidden").display, Display::None);
    }

    #[test]
    fn ua_nested_lists_use_circle_and_square_markers() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <ul id="u1"><li><ul id="u2"><li><ul id="u3"><li>x</li></ul></li></ul></li></ul>
                <ol id="o1"><li><ol id="o2"><li><ol id="o3"><li>x</li></ol></li></ol></li></ol>
                <ol id="o4"><li><ul id="u4"><li>x</li></ul></li></ol>
                <ul id="u5"><li><ol id="o5"><li>x</li></ol></li></ul>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("u1").list_style_type, ListStyleType::Disc);
        assert_eq!(st("u2").list_style_type, ListStyleType::Circle);
        assert_eq!(st("u3").list_style_type, ListStyleType::Square);
        assert_eq!(st("o1").list_style_type, ListStyleType::Decimal);
        assert_eq!(st("o2").list_style_type, ListStyleType::Decimal);
        assert_eq!(st("o3").list_style_type, ListStyleType::Decimal);
        assert_eq!(st("u4").list_style_type, ListStyleType::Circle);
        assert_eq!(st("u5").list_style_type, ListStyleType::Disc);
        assert_eq!(st("o5").list_style_type, ListStyleType::Decimal);
    }

    #[test]
    fn ua_sup_sub_vertical_align_and_blink_font_size_keywords() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <p><sup id="sup">1</sup><sub id="sub">2</sub><small id="small_el">s</small></p>
                <div id="xxs" style="font-size:xx-small"></div>
                <div id="xs" style="font-size:x-small"></div>
                <div id="sm" style="font-size:small"></div>
                <div id="md" style="font-size:medium"></div>
                <div id="lg" style="font-size:large"></div>
                <div id="xlg" style="font-size:x-large"></div>
                <div id="xxlg" style="font-size:xx-large"></div>
                <div id="smaller" style="font-size:smaller"></div>
                <div id="larger" style="font-size:larger"></div>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("sup").vertical_align, VerticalAlign::Super);
        assert_eq!(st("sub").vertical_align, VerticalAlign::Sub);
        let smaller = 16.0 / 1.2;
        assert!((st("small_el").font_size - smaller).abs() < 1e-3);
        for (id, expected) in [
            ("xxs", 9.0),
            ("xs", 10.0),
            ("sm", 13.0),
            ("md", 16.0),
            ("lg", 18.0),
            ("xlg", 24.0),
            ("xxlg", 32.0),
            ("smaller", smaller),
            ("larger", 19.2),
        ] {
            assert!(
                (st(id).font_size - expected).abs() < 1e-3,
                "{id}: got {}, expected {expected}",
                st(id).font_size
            );
        }
    }

    #[test]
    fn ua_table_is_border_box_and_media_is_inline() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <table id="tbl"><tr><td id="td">x</td></tr></table>
                <img id="img" alt="">
                <svg id="svg"></svg>
                <canvas id="canvas"></canvas>
                <video id="video"></video>
                <audio id="audio" controls></audio>
                <audio id="audio_plain"></audio>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("tbl").display, Display::Table);
        assert_eq!(st("tbl").box_sizing, BoxSizing::BorderBox);
        for id in ["img", "svg", "canvas", "video", "audio"] {
            assert_eq!(st(id).display, Display::Inline, "{id}");
        }
        assert_eq!(st("audio_plain").display, Display::None);
    }

    #[test]
    fn ua_html_color_follows_color_scheme() {
        let doc = parse_html("<!doctype html><html><body><p id='p'>x</p></body></html>");
        for (dark, expected) in [
            (false, CssColor::rgb(0, 0, 0)),
            (true, CssColor::rgb(255, 255, 255)),
        ] {
            let sheet = parse_stylesheet("html { color-scheme: light dark; }");
            let styles = compute_styles(
                &doc,
                &[sheet],
                MediaViewport {
                    width: 800.0,
                    height: 600.0,
                    dark_mode: dark,
                    reduced_motion: false,
                },
                &InteractionState::default(),
            );
            let html = &styles[&doc.document_element().unwrap()];
            assert_eq!(html.color, expected, "dark={dark}");
            let p = &styles[&doc.get_element_by_id("p").unwrap()];
            assert_eq!(p.color, expected, "dark={dark} inherited");
        }
    }

    #[test]
    fn webkit_progress_and_meter_pseudo_elements_cascade_separately() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <progress id="p" value="0.5"></progress>
                <meter id="m" value="0.5"></meter>
            </body></html>"#,
            r#"
                progress::-webkit-progress-bar { background: rgb(1, 2, 3); border-radius: 4px; }
                progress::-webkit-progress-value { background: rgb(4, 5, 6); }
                meter::-webkit-meter-bar { background: rgb(7, 8, 9); }
                meter::-webkit-meter-optimum-value { background: rgb(10, 11, 12); }
                meter::-webkit-meter-suboptimum-value { background: rgb(13, 14, 15); }
                meter::-webkit-meter-even-less-good-value { background: rgb(16, 17, 18); }
            "#,
        );
        let p = &styles[&doc.get_element_by_id("p").unwrap()];
        let pp = p.progress_webkit.as_deref().expect("progress pseudo styles");
        let bar = pp.bar.as_deref().expect("progress bar");
        let value = pp.value.as_deref().expect("progress value");
        assert_eq!(bar.background_color, CssColor::rgb(1, 2, 3));
        assert!(bar.has_border_radius());
        assert_eq!(value.background_color, CssColor::rgb(4, 5, 6));
        assert_eq!(p.background_color, CssColor::TRANSPARENT);

        let m = &styles[&doc.get_element_by_id("m").unwrap()];
        let mp = m.meter_webkit.as_deref().expect("meter pseudo styles");
        assert_eq!(
            mp.bar.as_deref().unwrap().background_color,
            CssColor::rgb(7, 8, 9)
        );
        assert_eq!(
            mp.optimum_value.as_deref().unwrap().background_color,
            CssColor::rgb(10, 11, 12)
        );
        assert_eq!(
            mp.suboptimum_value.as_deref().unwrap().background_color,
            CssColor::rgb(13, 14, 15)
        );
        assert_eq!(
            mp.even_less_good_value.as_deref().unwrap().background_color,
            CssColor::rgb(16, 17, 18)
        );
        assert_eq!(m.background_color, CssColor::TRANSPARENT);
    }

    #[test]
    fn quirks_mode_resets_table_text_align_without_affecting_standards() {
        let (doc, styles) = styles_for(
            r#"<body style="text-align:center">
                <table id="quirks"><tr><td id="quirks_cell">x</td></tr></table>
                <table id="quirks_inline" style="text-align:right"><tr><td id="quirks_inline_cell">x</td></tr></table>
                <table id="quirks_td_align"><tr><td id="quirks_td_align_cell" align="center">x</td></tr></table>
            </body>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("quirks").text_align, TextAlign::Start);
        assert_eq!(st("quirks_cell").text_align, TextAlign::Start);
        assert_eq!(st("quirks_inline").text_align, TextAlign::Right);
        assert_eq!(st("quirks_inline_cell").text_align, TextAlign::Right);
        // Presentational `align` on a cell wins over the inherited quirks
        // start value.
        assert_eq!(st("quirks_td_align").text_align, TextAlign::Start);
        assert_eq!(st("quirks_td_align_cell").text_align, TextAlign::WebkitCenter);

        // Author normal/important declarations override the quirks UA rule.
        let (doc, styles) = styles_for(
            r#"<body style="text-align:center">
                <table id="normal"><tr><td id="normal_cell">x</td></tr></table>
                <table id="important" style="text-align:left !important"><tr><td id="important_cell">x</td></tr></table>
            </body>"#,
            "table { text-align: right; } table#normal { text-align: left; }",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("normal").text_align, TextAlign::Left);
        assert_eq!(st("normal_cell").text_align, TextAlign::Left);
        assert_eq!(st("important").text_align, TextAlign::Left);
        assert_eq!(st("important_cell").text_align, TextAlign::Left);

        let (doc, styles) = styles_for(
            r#"<body style="text-align:center">
                <table id="important_author" style="text-align:left"><tr><td id="important_author_cell">x</td></tr></table>
            </body>"#,
            "table { text-align: right !important; }",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("important_author").text_align, TextAlign::Right);
        assert_eq!(st("important_author_cell").text_align, TextAlign::Right);

        let (doc, styles) = styles_for(
            r#"<!doctype html><html><body style="text-align:center">
                <table id="std"><tr><td id="std_cell">x</td></tr></table>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("std").text_align, TextAlign::Center);
        assert_eq!(st("std_cell").text_align, TextAlign::Center);

        // HTML 4.01 Transitional without a system identifier is quirks mode.
        let (doc, styles) = styles_for(
            r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"><html><body style="text-align:center">
                <table id="legacy"><tr><td id="legacy_cell">x</td></tr></table>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("legacy").text_align, TextAlign::Start);
        assert_eq!(st("legacy_cell").text_align, TextAlign::Start);

        // The system identifier switches the same doctype to limited quirks
        // (standards for the table reset).
        let (doc, styles) = styles_for(
            r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN" "http://www.w3.org/TR/html4/loose.dtd"><html><body style="text-align:center">
                <table id="loose"><tr><td id="loose_cell">x</td></tr></table>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("loose").text_align, TextAlign::Center);

        // XHTML 1.0 Transitional is limited-quirks mode too.
        let (doc, styles) = styles_for(
            r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN"><html><body style="text-align:center">
                <table id="xhtml"><tr><td id="xhtml_cell">x</td></tr></table>
            </body></html>"#,
            "",
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("xhtml").text_align, TextAlign::Center);

        // XML content types are standards even without a DOCTYPE.
        let mut xml_doc = parse_html(
            r#"<body style="text-align:center"><table id="xml"><tr><td id="xml_cell">x</td></tr></table></body>"#,
        );
        xml_doc.set_doc_meta(
            xml_doc.root(),
            "application/xml",
            "about:blank",
            false,
            ferrum_html::DocWrapperKind::XmlDocument,
        );
        let viewport = MediaViewport {
            width: 800.0,
            height: 600.0,
            dark_mode: false,
            reduced_motion: false,
        };
        let xml_styles = compute_styles_from_root(
            &xml_doc,
            xml_doc.root(),
            std::iter::empty::<&Stylesheet>(),
            viewport,
            &InteractionState::default(),
        );
        let xml_table = xml_doc.get_element_by_id("xml").unwrap();
        assert_eq!(xml_styles[&xml_table].text_align, TextAlign::Center);

        // A subdocument root resolves its own doctype/fixed mode: a
        // no-doctype subdocument is quirks (table reset active), an explicit
        // no-quirks override or a DOCTYPE keeps it in standards (reset
        // inactive), and a fixed about:srcdoc root stays standards even with
        // no DOCTYPE.
        let mut doc = Document::new();
        let sub = doc.alloc_node(ferrum_html::NodeKind::Document);
        doc.set_doc_meta(
            sub,
            "text/html",
            "about:blank",
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
        let html = doc.create_element("html", ferrum_html::Namespace::Html, Vec::new());
        let body = doc.create_element("body", ferrum_html::Namespace::Html, Vec::new());
        doc.set_attribute(body, "style", "text-align:center");
        let table = doc.create_element("table", ferrum_html::Namespace::Html, Vec::new());
        let tr = doc.create_element("tr", ferrum_html::Namespace::Html, Vec::new());
        let td = doc.create_element("td", ferrum_html::Namespace::Html, Vec::new());
        doc.append_child(tr, td);
        doc.append_child(table, tr);
        doc.append_child(body, table);
        doc.append_child(html, body);
        doc.append_child(sub, html);
        let sub_styles = compute_styles_from_root(
            &doc,
            sub,
            std::iter::empty::<&Stylesheet>(),
            viewport,
            &InteractionState::default(),
        );
        assert_eq!(sub_styles[&table].text_align, TextAlign::Start);
        doc.set_compat_override(sub, Some(ferrum_html::CompatMode::Standards));
        let standards_styles = compute_styles_from_root(
            &doc,
            sub,
            std::iter::empty::<&Stylesheet>(),
            viewport,
            &InteractionState::default(),
        );
        assert_eq!(standards_styles[&table].text_align, TextAlign::Center);
        doc.set_compat_override(sub, None);
        doc.set_fixed_no_quirks(sub, true);
        let fixed_styles = compute_styles_from_root(
            &doc,
            sub,
            std::iter::empty::<&Stylesheet>(),
            viewport,
            &InteractionState::default(),
        );
        assert_eq!(
            fixed_styles[&table].text_align,
            TextAlign::Center,
            "an about:srcdoc document stays in standards mode without a DOCTYPE"
        );
        doc.set_fixed_no_quirks(sub, false);
        let dt = doc.alloc_node(ferrum_html::NodeKind::Doctype(Box::new(
            ferrum_html::DoctypeData {
                name: "html".into(),
                ..Default::default()
            },
        )));
        doc.append_child(sub, dt);
        let doctype_styles = compute_styles_from_root(
            &doc,
            sub,
            std::iter::empty::<&Stylesheet>(),
            viewport,
            &InteractionState::default(),
        );
        assert_eq!(doctype_styles[&table].text_align, TextAlign::Center);
    }
}

#[cfg(test)]
mod writing_modes_and_scroll_tests {
    use super::*;
    use ferrum_html::parse_html;

    fn styles_for(html: &str, css: &str) -> (Document, HashMap<NodeId, ComputedStyle>) {
        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 800.0,
                height: 600.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        (doc, styles)
    }

    #[test]
    fn text_wrapping_properties_parse_inherit_and_default() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <div id="default"></div>
                <div id="set">
                    <div id="child"></div>
                </div>
                <div id="alias"></div>
                <div id="bad"></div>
            </body></html>"#,
            r#"
            #set {
                word-break: break-all;
                overflow-wrap: anywhere;
                hyphens: auto;
                line-break: strict;
            }
            #alias { word-wrap: break-word; }
            #bad {
                word-break: bogus;
                overflow-wrap: bogus;
                hyphens: bogus;
                line-break: bogus;
            }
            "#,
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(st("default").word_break, WordBreak::Normal);
        assert_eq!(st("default").overflow_wrap, OverflowWrap::Normal);
        assert_eq!(st("default").hyphens, Hyphens::Manual);
        assert_eq!(st("default").line_break, LineBreak::Auto);

        assert_eq!(st("set").word_break, WordBreak::BreakAll);
        assert_eq!(st("set").overflow_wrap, OverflowWrap::Anywhere);
        assert_eq!(st("set").hyphens, Hyphens::Auto);
        assert_eq!(st("set").line_break, LineBreak::Strict);
        let child = st("child");
        assert_eq!(child.word_break, WordBreak::BreakAll);
        assert_eq!(child.overflow_wrap, OverflowWrap::Anywhere);
        assert_eq!(child.hyphens, Hyphens::Auto);
        assert_eq!(child.line_break, LineBreak::Strict);

        assert_eq!(st("alias").overflow_wrap, OverflowWrap::BreakWord);
        assert_eq!(st("bad").word_break, WordBreak::Normal);
        assert_eq!(st("bad").overflow_wrap, OverflowWrap::Normal);
        assert_eq!(st("bad").hyphens, Hyphens::Manual);
        assert_eq!(st("bad").line_break, LineBreak::Auto);
    }

    #[test]
    fn writing_mode_maps_logical_sizes_and_edges() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <div id="rl"></div>
                <div id="lr"></div>
                <div id="rtl"></div>
                <div id="legacy"></div>
            </body></html>"#,
            r#"
            #rl {
                writing-mode: vertical-rl;
                text-orientation: upright;
                width: 120px;
                height: 40px;
                inline-size: 60px;
                block-size: 70px;
                margin-inline-start: 9px;
                margin-block-start: 7px;
                padding-inline-start: 5px;
            }
            #lr {
                writing-mode: vertical-lr;
                margin-block-start: 4px;
                margin-inline-end: 3px;
            }
            #rtl {
                writing-mode: vertical-rl;
                direction: rtl;
                margin-inline-start: 11px;
            }
            #legacy { writing-mode: tb-rl; }
            "#,
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        let rl = st("rl");
        assert_eq!(rl.writing_mode, WritingMode::VerticalRl);
        assert_eq!(rl.text_orientation, TextOrientation::Upright);
        assert_eq!(rl.width, LengthVal::Px(70.0));
        assert_eq!(rl.height, LengthVal::Px(60.0));
        assert_eq!(rl.margin_top, LengthVal::Px(9.0));
        assert_eq!(rl.margin_right, LengthVal::Px(7.0));
        assert_eq!(rl.padding_top, LengthVal::Px(5.0));

        let lr = st("lr");
        assert_eq!(lr.writing_mode, WritingMode::VerticalLr);
        assert_eq!(lr.margin_left, LengthVal::Px(4.0));
        assert_eq!(lr.margin_bottom, LengthVal::Px(3.0));

        assert_eq!(st("rtl").writing_mode, WritingMode::VerticalRl);
        assert_eq!(st("rtl").margin_bottom, LengthVal::Px(11.0));
        assert_eq!(st("legacy").writing_mode, WritingMode::VerticalRl);
    }

    #[test]
    fn scroll_snap_and_overscroll_properties_parse_and_map_logical_axes() {
        let (doc, styles) = styles_for(
            r#"<html><body>
                <div id="snap"></div>
                <div id="align"></div>
                <div id="padding"></div>
                <div id="margin"></div>
                <div id="vertical"></div>
                <div id="bad"></div>
            </body></html>"#,
            r#"
            #snap {
                scroll-snap-type: y mandatory;
                scroll-snap-stop: always;
            }
            #align { scroll-snap-align: start end; }
            #padding {
                scroll-padding: 1px 2px 3px 4px;
                scroll-padding-inline-start: 12px;
            }
            #margin { scroll-margin: 5px 6px 7px 8px; }
            #vertical {
                writing-mode: vertical-rl;
                scroll-snap-type: block proximity;
                scroll-snap-align: center;
                scroll-padding-block-start: 3px;
                scroll-margin-inline-start: 9px;
                overscroll-behavior-block: contain;
                overscroll-behavior-inline: none;
            }
            #bad {
                scroll-snap-type: none mandatory;
                scroll-snap-align: start end center;
                scroll-snap-stop: bogus;
            }
            "#,
        );
        let st = |id: &str| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(
            st("snap").scroll_snap_type,
            ScrollSnapType {
                axis: ScrollSnapAxis::Y,
                strictness: SnapStrictness::Mandatory,
            }
        );
        assert!(st("snap").scroll_snap_stop_always);
        assert_eq!(st("align").scroll_snap_align_block, ScrollSnapAlign::Start);
        assert_eq!(st("align").scroll_snap_align_inline, ScrollSnapAlign::End);
        assert_eq!(st("padding").scroll_padding_top, LengthVal::Px(1.0));
        assert_eq!(st("padding").scroll_padding_right, LengthVal::Px(2.0));
        assert_eq!(st("padding").scroll_padding_bottom, LengthVal::Px(3.0));
        assert_eq!(st("padding").scroll_padding_left, LengthVal::Px(12.0));
        assert_eq!(st("margin").scroll_margin_top, 5.0);
        assert_eq!(st("margin").scroll_margin_right, 6.0);
        assert_eq!(st("margin").scroll_margin_bottom, 7.0);
        assert_eq!(st("margin").scroll_margin_left, 8.0);

        let v = st("vertical");
        assert_eq!(v.scroll_snap_type.axis, ScrollSnapAxis::Block);
        assert_eq!(v.scroll_snap_type.strictness, SnapStrictness::Proximity);
        assert_eq!(v.scroll_snap_align_block, ScrollSnapAlign::Center);
        assert_eq!(v.scroll_snap_align_inline, ScrollSnapAlign::Center);
        assert_eq!(v.scroll_padding_right, LengthVal::Px(3.0));
        assert_eq!(v.scroll_margin_top, 9.0);
        assert_eq!(v.overscroll_behavior_x, OverscrollBehavior::Contain);
        assert_eq!(v.overscroll_behavior_y, OverscrollBehavior::None);

        let bad = st("bad");
        assert_eq!(bad.scroll_snap_type, ScrollSnapType::NONE);
        assert_eq!(bad.scroll_snap_align_block, ScrollSnapAlign::None);
        assert!(!bad.scroll_snap_stop_always);
    }
}
