//! CSS3 Cascade, Inheritance, Custom Properties (`var(--...)`), and `ComputedStyle` resolution.

use crate::parser::{
    matches_media_query, parse_declarations, parse_stylesheet, Declaration, MediaViewport,
    Stylesheet,
};
use crate::selector::{
    matches_complex, InteractionState, PseudoElement, Specificity,
};
use crate::ua::USER_AGENT_CSS;
use crate::values::{
    parse_box_shadows, parse_color_themed, parse_length, parse_linear_gradient, parse_px,
    split_top_level_spaces, BoxShadow, CssColor, LengthVal, LinearGradient, UnitContext,
};
use ferrum_html::{Document, NodeId};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    Table,
    TableRowGroup,
    TableRow,
    TableCell,
    ListItem,
    Contents,
    None,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
    Justify,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyContent {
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrack {
    Px(f32),
    Percent(f32),
    Calc { px: f32, percent: f32 },
    Fr(f32),
    MaxCapFr(f32),
    MinContent,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BgPos {
    Ratio(f32),
    Px(f32),
}

impl Default for BgPos {
    fn default() -> Self {
        BgPos::Ratio(0.0)
    }
}

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: Display,
    pub box_sizing: BoxSizing,
    pub position: Position,
    pub top: LengthVal,
    pub right: LengthVal,
    pub bottom: LengthVal,
    pub left: LengthVal,
    pub z_index: i32,
    pub has_z_index: bool,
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
    pub border_style_none: [bool; 4],
    pub border_top_color: CssColor,
    pub border_right_color: CssColor,
    pub border_bottom_color: CssColor,
    pub border_left_color: CssColor,
    pub border_radius: [f32; 4],

    pub background_color: CssColor,
    pub background_gradient: Option<LinearGradient>,
    pub background_image_url: Option<String>,
    pub background_no_repeat: bool,
    pub background_fixed: bool,
    pub background_size_fit: bool,
    pub background_pos_x: BgPos,
    pub background_pos_y: BgPos,
    pub has_mask_image: bool,
    pub mask_image_url: Option<String>,
    pub box_shadows: Vec<BoxShadow>,
    pub text_shadow: Option<(f32, f32, CssColor)>,
    pub vertical_align_px: f32,
    pub vertical_align_bottom: bool,
    pub transform_tx: LengthVal,
    pub transform_ty: LengthVal,

    pub color: CssColor,
    pub opacity: f32,
    pub visibility_hidden: bool,
    pub overflow_hidden: bool,
    pub overflow_y_scrollable: bool,

    pub font_family: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub line_height: f32,
    pub letter_spacing: f32,
    pub text_align: TextAlign,
    pub underline: bool,
    pub line_through: bool,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,

    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    pub align_self: Option<AlignItems>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: LengthVal,
    pub order: i32,
    pub row_gap: f32,
    pub column_gap: f32,

    pub grid_template_columns: Vec<GridTrack>,
    pub grid_template_rows: Vec<GridTrack>,
    pub grid_col_line_names: Vec<Vec<String>>,
    pub grid_row_line_names: Vec<Vec<String>>,
    pub grid_auto_fit_min: Option<f32>,
    pub grid_auto_flow_column: bool,
    pub grid_template_areas: Vec<Vec<String>>,
    pub grid_area: Option<String>,
    pub grid_column: Option<(usize, usize)>,
    pub grid_row: Option<(usize, usize)>,
    pub grid_col_named: Option<(String, Option<String>)>,
    pub grid_row_named: Option<(String, Option<String>)>,
    pub dark_color_scheme: bool,

    pub list_style_type: ListStyleType,
    pub border_collapse: bool,
    pub border_spacing: f32,

    pub before_content: Option<String>,
    pub after_content: Option<String>,
    pub before_out_of_flow: bool,
    pub after_out_of_flow: bool,
    pub after_positioned: Option<Box<PositionedPseudo>>,
    pub before_block: Option<Box<ComputedStyle>>,
    pub after_block: Option<Box<ComputedStyle>>,
    pub cursor_pointer: bool,
    pub cursor: String,
    pub outline_none: bool,
    pub pointer_events_none: bool,
    pub background_clip_text: bool,
    pub aspect_ratio: Option<f32>,
    pub width_fit_content: bool,
    pub object_fit: ObjectFit,
    pub custom_props: HashMap<String, String>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            box_sizing: BoxSizing::ContentBox,
            position: Position::Static,
            top: LengthVal::Auto,
            right: LengthVal::Auto,
            bottom: LengthVal::Auto,
            left: LengthVal::Auto,
            z_index: 0,
            has_z_index: false,
            float: FloatMode::None,
            clear: ClearMode::None,

            width: LengthVal::Auto,
            min_width: LengthVal::zero(),
            max_width: LengthVal::None,
            height: LengthVal::Auto,
            min_height: LengthVal::zero(),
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
            border_style_none: [true; 4],
            border_top_color: CssColor::BLACK,
            border_right_color: CssColor::BLACK,
            border_bottom_color: CssColor::BLACK,
            border_left_color: CssColor::BLACK,
            border_radius: [0.0; 4],

            background_color: CssColor::TRANSPARENT,
            background_gradient: None,
            background_image_url: None,
            background_no_repeat: false,
            background_fixed: false,
            background_size_fit: false,
            background_pos_x: BgPos::Ratio(0.0),
            background_pos_y: BgPos::Ratio(0.0),
            has_mask_image: false,
            mask_image_url: None,
            box_shadows: Vec::new(),
            text_shadow: None,
            vertical_align_px: 0.0,
            vertical_align_bottom: false,
            transform_tx: LengthVal::zero(),
            transform_ty: LengthVal::zero(),

            color: CssColor::rgb(24, 24, 27),
            opacity: 1.0,
            visibility_hidden: false,
            overflow_hidden: false,
            overflow_y_scrollable: false,

            font_family: String::from("Segoe UI"),
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            line_height: 24.0,
            letter_spacing: 0.0,
            text_align: TextAlign::Left,
            underline: false,
            line_through: false,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,

            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            justify_content: JustifyContent::FlexStart,
            align_items: AlignItems::Stretch,
            align_self: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LengthVal::Auto,
            order: 0,
            row_gap: 0.0,
            column_gap: 0.0,

            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_col_line_names: Vec::new(),
            grid_row_line_names: Vec::new(),
            grid_auto_fit_min: None,
            grid_auto_flow_column: false,
            grid_template_areas: Vec::new(),
            grid_area: None,
            grid_column: None,
            grid_row: None,
            grid_col_named: None,
            grid_row_named: None,
            dark_color_scheme: false,

            list_style_type: ListStyleType::Disc,
            border_collapse: false,
            border_spacing: 0.0,

            before_content: None,
            after_content: None,
            before_out_of_flow: false,
            after_out_of_flow: false,
            after_positioned: None,
            before_block: None,
            after_block: None,
            cursor_pointer: false,
            cursor: String::from("auto"),
            outline_none: false,
            pointer_events_none: false,
            background_clip_text: false,
            aspect_ratio: None,
            width_fit_content: false,
            object_fit: ObjectFit::Fill,
            custom_props: HashMap::new(),
        }
    }
}

impl ComputedStyle {
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        let ratio = if parent.font_size > 0.0 {
            parent.line_height / parent.font_size
        } else {
            1.5
        };
        Self {
            color: parent.color,
            visibility_hidden: parent.visibility_hidden,
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            italic: parent.italic,
            line_height: parent.font_size * ratio,
            letter_spacing: parent.letter_spacing,
            text_align: parent.text_align,
            underline: parent.underline,
            line_through: parent.line_through,
            text_transform: parent.text_transform,
            white_space: parent.white_space,
            list_style_type: parent.list_style_type,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            cursor_pointer: parent.cursor_pointer,
            cursor: parent.cursor.clone(),
            pointer_events_none: parent.pointer_events_none,
            dark_color_scheme: parent.dark_color_scheme,
            custom_props: parent.custom_props.clone(),
            ..Self::default()
        }
    }
}

fn ua_stylesheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(USER_AGENT_CSS))
}

#[derive(Clone)]
struct IndexedRule<'a> {
    selector: &'a crate::selector::ComplexSelector,
    declarations: &'a [Declaration],
    is_author: bool,
    source_order: u32,
}

#[derive(Default)]
struct RuleIndex<'a> {
    by_id: HashMap<&'a str, Vec<IndexedRule<'a>>>,
    by_class: HashMap<&'a str, Vec<IndexedRule<'a>>>,
    by_tag: HashMap<&'a str, Vec<IndexedRule<'a>>>,
    universal: Vec<IndexedRule<'a>>,
}

impl<'a> RuleIndex<'a> {
    fn build(ua: &'a Stylesheet, author_sheets: &'a [Stylesheet], viewport: MediaViewport) -> Self {
        let mut idx = Self::default();
        let mut order = 0u32;

        for rule in &ua.rules {
            for sel in &rule.selectors {
                order += 1;
                idx.insert(IndexedRule {
                    selector: sel,
                    declarations: &rule.declarations,
                    is_author: false,
                    source_order: order,
                });
            }
        }

        for sheet in author_sheets {
            for rule in &sheet.rules {
                if let Some(cond) = &rule.media_condition
                    && !matches_media_query(cond, viewport)
                {
                    continue;
                }
                for sel in &rule.selectors {
                    order += 1;
                    idx.insert(IndexedRule {
                        selector: sel,
                        declarations: &rule.declarations,
                        is_author: true,
                        source_order: order,
                    });
                }
            }
        }

        idx
    }

    fn insert(&mut self, item: IndexedRule<'a>) {
        if let Some(key_part) = item.selector.parts.last() {
            if let Some(id) = &key_part.id {
                self.by_id.entry(id.as_str()).or_default().push(item);
                return;
            }
            if let Some(cls) = key_part.classes.first() {
                self.by_class.entry(cls.as_str()).or_default().push(item);
                return;
            }
            if let Some(tag) = &key_part.tag {
                self.by_tag.entry(tag.as_str()).or_default().push(item);
                return;
            }
        }
        self.universal.push(item);
    }

    fn collect_candidates<'b>(
        &'b self,
        el: &ferrum_html::ElementData,
        out: &mut Vec<&'b IndexedRule<'a>>,
    ) {
        out.clear();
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
        out.extend(self.universal.iter());
    }
}

#[derive(Clone)]
struct MatchedDecl<'a> {
    /// `(origin_rank, important_flag, inline_flag, specificity, source_order, decl_idx)`
    key: (u8, u8, u8, Specificity, u32, u16),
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

pub fn compute_styles_from_root(
    doc: &Document,
    doc_root: NodeId,
    author_sheets: &[Stylesheet],
    viewport: MediaViewport,
    interaction: &InteractionState,
) -> HashMap<NodeId, ComputedStyle> {
    let mut styles = HashMap::with_capacity(doc.nodes.len());
    let rule_index = RuleIndex::build(ua_stylesheet(), author_sheets, viewport);
    let root_default = ComputedStyle::default();
    let mut root_font_size = 16.0f32;
    let mut cand_buf = Vec::with_capacity(64);

    let html_opt = doc
        .element_children(doc_root)
        .into_iter()
        .find(|&c| doc.as_element(c).map(|e| e.tag_name.as_str()) == Some("html"))
        .or_else(|| doc.element_children(doc_root).into_iter().next());

    if let Some(html_id) = html_opt {
        compute_node_recursive(
            doc,
            html_id,
            &root_default,
            &mut root_font_size,
            true,
            0,
            &rule_index,
            viewport,
            interaction,
            &mut cand_buf,
            &mut styles,
        );
    } else {
        for child in doc.element_children(doc_root) {
            compute_node_recursive(
                doc,
                child,
                &root_default,
                &mut root_font_size,
                false,
                0,
                &rule_index,
                viewport,
                interaction,
                &mut cand_buf,
                &mut styles,
            );
        }
    }

    styles
}

#[allow(clippy::too_many_arguments)]
fn compute_node_recursive<'a, 'b>(
    doc: &Document,
    node: NodeId,
    parent_style: &ComputedStyle,
    root_font_size: &mut f32,
    is_root_html: bool,
    depth: usize,
    rule_index: &'b RuleIndex<'a>,
    viewport: MediaViewport,
    interaction: &InteractionState,
    cand_buf: &mut Vec<&'b IndexedRule<'a>>,
    out: &mut HashMap<NodeId, ComputedStyle>,
) {
    if depth > 512 {
        return;
    }
    let Some(el) = doc.as_element(node) else {
        return;
    };

    let mut style = ComputedStyle::inherit_from(parent_style);
    let mut matched: Vec<MatchedDecl<'_>> = Vec::with_capacity(32);

    // 1. Indexed UA + Author rules (O(1) bucket lookup by `#id`, `.class`, `tag`, `*`)
    rule_index.collect_candidates(el, cand_buf);
    for ir in cand_buf.iter() {
        if matches_complex(doc, node, ir.selector, interaction) {
            for (di, d) in ir.declarations.iter().enumerate() {
                let origin = if !ir.is_author {
                    0
                } else if d.important {
                    4
                } else {
                    2
                };
                matched.push(MatchedDecl {
                    key: (
                        origin,
                        u8::from(d.important),
                        0,
                        ir.selector.specificity,
                        ir.source_order,
                        di as u16,
                    ),
                    decl: d,
                    pseudo_el: ir.selector.pseudo_element,
                });
            }
        }
    }

    // 2. HTML presentational attributes
    let pres_decls = extract_presentational_attrs(el);
    for (di, d) in pres_decls.iter().enumerate() {
        matched.push(MatchedDecl {
            key: (1, 0, 0, Specificity(0, 0, 0), 0, di as u16),
            decl: d,
            pseudo_el: None,
        });
    }

    // 3. Inline `style="..."` attribute
    let inline_decls = el
        .get_attr("style")
        .map(parse_declarations)
        .unwrap_or_default();
    for (di, d) in inline_decls.iter().enumerate() {
        matched.push(MatchedDecl {
            key: (
                if d.important { 5 } else { 3 },
                u8::from(d.important),
                1,
                Specificity(1000, 0, 0),
                0,
                di as u16,
            ),
            decl: d,
            pseudo_el: None,
        });
    }

    matched.sort_by_key(|m| m.key);

    // Pass A1: Collect all raw custom properties (`--*`) on this element (stylesheet + inline style)
    // BEFORE expanding `var(--*)` references so rules like `--a: var(--b)` resolve against inline `--b: 280px`!
    let mut local_custom_keys: Vec<String> = Vec::new();
    for m in &matched {
        if m.pseudo_el.is_none() && m.decl.property.starts_with("--") {
            let key = m.decl.property.clone();
            if !local_custom_keys.contains(&key) {
                local_custom_keys.push(key.clone());
            }
            style.custom_props.insert(key, m.decl.value.clone());
        }
    }
    // Pass A2: Iteratively resolve chained `var(--*)` references among this element's custom properties
    if !local_custom_keys.is_empty() {
        for _ in 0..4 {
            let mut changed = false;
            let snapshot = style.custom_props.clone();
            for key in &local_custom_keys {
                if let Some(cur) = style.custom_props.get(key)
                    && cur.contains("var(")
                {
                    let resolved = substitute_css_vars(cur, &snapshot, 0);
                    if resolved != *cur {
                        style.custom_props.insert(key.clone(), resolved);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    // Pass B: Resolve `color-scheme` and `font-size` (including `font` shorthand) early so
    // `em`/`rem` units and `light-dark(...)` colors use this element's resolved context.
    let parent_unit_ctx = UnitContext {
        font_size: parent_style.font_size,
        root_font_size: *root_font_size,
        viewport_w: viewport.width,
        viewport_h: viewport.height,
    };
    let mut explicit_line_height_ratio: Option<f32> = None;
    for m in &matched {
        if m.pseudo_el.is_some() {
            continue;
        }
        if m.decl.property == "color-scheme" {
            let val = substitute_css_vars(&m.decl.value, &style.custom_props, 0);
            let low = val.trim().to_ascii_lowercase();
            if low == "dark" || (low.contains("dark") && viewport.dark_mode) {
                style.dark_color_scheme = true;
            } else if low == "light" || low == "normal" {
                style.dark_color_scheme = false;
            }
        } else if m.decl.property == "font-size" {
            let val = substitute_css_vars(&m.decl.value, &style.custom_props, 0);
            if let Some(fs) = resolve_font_size(&val, parent_unit_ctx) {
                style.font_size = fs.clamp(0.0, 400.0);
                style.line_height = style.font_size * 1.45;
            }
        } else if m.decl.property == "font" {
            let val = substitute_css_vars(&m.decl.value, &style.custom_props, 0);
            if let Some(parsed) = parse_font_shorthand(val.trim(), parent_style.font_weight, parent_unit_ctx) {
                style.font_size = parsed.font_size.clamp(0.0, 400.0);
                style.line_height = style.font_size * 1.45;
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
    };

    // Pass C: Apply all cascaded declarations
    let mut after_pos_decl: Option<PositionedPseudo> = None;
    let mut before_decls: Vec<(&str, String)> = Vec::new();
    let mut after_decls: Vec<(&str, String)> = Vec::new();
    for m in &matched {
        if m.decl.property.starts_with("--") {
            continue;
        }
        let val = substitute_css_vars(&m.decl.value, &style.custom_props, 0);
        if let Some(pe) = m.pseudo_el {
            match pe {
                PseudoElement::Before => {
                    before_decls.push((m.decl.property.as_str(), val.trim().to_owned()));
                }
                PseudoElement::After => {
                    after_decls.push((m.decl.property.as_str(), val.trim().to_owned()));
                }
            }
            if m.decl.property == "content" {
                let parsed = parse_pseudo_content(&val);
                match pe {
                    PseudoElement::Before => style.before_content = parsed,
                    PseudoElement::After => {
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
                    "color" => {
                        if let Some(c) = parse_color_themed(v, style.color, style.dark_color_scheme) {
                            ap.color = c;
                        }
                    }
                    "background" | "background-color" => {
                        if let Some(c) = parse_color_themed(v, style.color, style.dark_color_scheme) {
                            ap.background_color = c;
                        }
                    }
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
        apply_declaration(
            &mut style,
            parent_style,
            &m.decl.property,
            val.trim(),
            unit_ctx,
            parent_unit_ctx,
            &mut explicit_line_height_ratio,
        );
    }
    finalize_border_widths(&mut style);
    if style.after_out_of_flow
        && let Some(ap) = after_pos_decl
        && !ap.content.is_empty()
    {
        style.after_positioned = Some(Box::new(ap));
    }
    if style.before_content.is_some() && !before_decls.is_empty() {
        let mut bst = ComputedStyle::inherit_from(&style);
        let mut blh = None;
        for (prop, val) in &before_decls {
            apply_declaration(&mut bst, &style, prop, val, unit_ctx, unit_ctx, &mut blh);
        }
        finalize_border_widths(&mut bst);
        if bst.display == Display::Block || bst.mask_image_url.is_some() {
            style.before_block = Some(Box::new(bst));
        }
    }
    if style.after_content.is_some() && !after_decls.is_empty() && !style.after_out_of_flow {
        let mut ast = ComputedStyle::inherit_from(&style);
        let mut alh = None;
        for (prop, val) in &after_decls {
            apply_declaration(&mut ast, &style, prop, val, unit_ctx, unit_ctx, &mut alh);
        }
        finalize_border_widths(&mut ast);
        if ast.display == Display::Block || ast.mask_image_url.is_some() {
            style.after_block = Some(Box::new(ast));
        }
    }

    if let Some(ratio) = explicit_line_height_ratio {
        style.line_height = style.font_size * ratio;
    }

    out.insert(node, style.clone());

    for child in doc.element_children(node) {
        compute_node_recursive(
            doc,
            child,
            &style,
            root_font_size,
            false,
            depth + 1,
            rule_index,
            viewport,
            interaction,
            cand_buf,
            out,
        );
    }
}

fn extract_presentational_attrs(el: &ferrum_html::ElementData) -> Vec<Declaration> {
    let mut out = Vec::new();
    let tag = el.tag_name.as_str();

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
        out.push(Declaration {
            property: String::from("text-align"),
            value: al.to_owned(),
            important: false,
        });
    }
    out
}

fn substitute_css_vars(
    input: &str,
    vars: &HashMap<String, String>,
    depth: usize,
) -> String {
    const MAX_VAR_EXPANDED_LEN: usize = 4096;
    if depth > 12 || input.len() > MAX_VAR_EXPANDED_LEN || !input.contains("var(") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len().min(MAX_VAR_EXPANDED_LEN));
    let mut rest = input;

    while let Some(idx) = rest.find("var(") {
        if out.len() + idx > MAX_VAR_EXPANDED_LEN {
            return out;
        }
        out.push_str(&rest[..idx]);
        let after_var = &rest[idx + 4..];
        let mut paren = 1i32;
        let mut close_off = None;
        for (i, b) in after_var.bytes().enumerate() {
            if b == b'(' {
                paren += 1;
            } else if b == b')' {
                paren -= 1;
                if paren == 0 {
                    close_off = Some(i);
                    break;
                }
            }
        }
        let Some(end) = close_off else {
            out.push_str(&rest[idx..]);
            return out;
        };
        let inner = after_var[..end].trim();
        rest = &after_var[end + 1..];

        let (var_name, fallback) = match inner.split_once(',') {
            Some((n, fb)) => (n.trim(), Some(fb.trim())),
            None => (inner, None),
        };

        let expanded = if let Some(val) = vars.get(var_name) {
            substitute_css_vars(val, vars, depth + 1)
        } else if let Some(fb) = fallback {
            substitute_css_vars(fb, vars, depth + 1)
        } else {
            String::new()
        };
        if out.len() + expanded.len() > MAX_VAR_EXPANDED_LEN {
            return out;
        }
        out.push_str(&expanded);
    }
    if out.len() + rest.len() <= MAX_VAR_EXPANDED_LEN {
        out.push_str(rest);
    }
    out
}

fn resolve_font_size(val: &str, parent_ctx: UnitContext) -> Option<f32> {
    let lower = val.trim().to_ascii_lowercase();
    match lower.as_str() {
        "xx-small" => Some(10.0),
        "x-small" => Some(12.0),
        "small" => Some(13.3),
        "medium" | "initial" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some(parent_ctx.font_size * 0.85),
        "larger" => Some(parent_ctx.font_size * 1.2),
        "inherit" => Some(parent_ctx.font_size),
        _ => parse_px(val, parent_ctx),
    }
}

fn parse_pseudo_content(val: &str) -> Option<String> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("normal") {
        return None;
    }
    if (v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')) {
        if v.len() >= 2 {
            return Some(v[1..v.len() - 1].to_owned());
        }
    }
    None
}

fn expand_box_4<T: Copy>(vals: &[T]) -> Option<[T; 4]> {
    match vals.len() {
        1 => Some([vals[0], vals[0], vals[0], vals[0]]),
        2 => Some([vals[0], vals[1], vals[0], vals[1]]),
        3 => Some([vals[0], vals[1], vals[2], vals[1]]),
        4 => Some([vals[0], vals[1], vals[2], vals[3]]),
        _ => None,
    }
}

fn apply_declaration(
    st: &mut ComputedStyle,
    parent: &ComputedStyle,
    prop: &str,
    val: &str,
    ctx: UnitContext,
    parent_ctx: UnitContext,
    line_height_ratio: &mut Option<f32>,
) {
    if val.eq_ignore_ascii_case("inherit") {
        match prop {
            "color" => st.color = parent.color,
            "background-color" => st.background_color = parent.background_color,
            "background" => {
                st.background_color = parent.background_color;
                st.background_gradient = parent.background_gradient.clone();
                st.background_image_url = parent.background_image_url.clone();
                st.background_no_repeat = parent.background_no_repeat;
                st.background_fixed = parent.background_fixed;
                st.background_pos_x = parent.background_pos_x;
                st.background_pos_y = parent.background_pos_y;
            }
            "float" => st.float = parent.float,
            "clear" => st.clear = parent.clear,
            "display" => st.display = parent.display,
            "position" => st.position = parent.position,
            "border-top-color" => st.border_top_color = parent.border_top_color,
            "border-right-color" => st.border_right_color = parent.border_right_color,
            "border-bottom-color" => st.border_bottom_color = parent.border_bottom_color,
            "border-left-color" => st.border_left_color = parent.border_left_color,
            "border-color" => {
                st.border_top_color = parent.border_top_color;
                st.border_right_color = parent.border_right_color;
                st.border_bottom_color = parent.border_bottom_color;
                st.border_left_color = parent.border_left_color;
            }
            "font-family" => st.font_family = parent.font_family.clone(),
            "font-weight" => st.font_weight = parent.font_weight,
            "font-style" => st.italic = parent.italic,
            "line-height" => {
                st.line_height = parent.line_height;
                *line_height_ratio = None;
            }
            "text-align" => st.text_align = parent.text_align,
            "visibility" => st.visibility_hidden = parent.visibility_hidden,
            "font" => {
                st.font_family = parent.font_family.clone();
                st.font_size = parent.font_size;
                st.font_weight = parent.font_weight;
                st.italic = parent.italic;
                st.line_height = parent.line_height;
            }
            _ => {}
        }
        return;
    }

    let cc = st.color;
    let dark = st.dark_color_scheme;

    match prop {
        "display" => {
            st.display = match val.to_ascii_lowercase().as_str() {
                "none" => Display::None,
                "block" | "flow-root" => Display::Block,
                "inline" => Display::Inline,
                "contents" => Display::Contents,
                "inline-block" => Display::InlineBlock,
                "flex" | "-webkit-box" | "-webkit-flex" => Display::Flex,
                "inline-flex" => Display::InlineFlex,
                "grid" | "inline-grid" => Display::Grid,
                "table" | "inline-table" => Display::Table,
                "table-row-group" | "table-header-group" | "table-footer-group" => {
                    Display::TableRowGroup
                }
                "table-row" => Display::TableRow,
                "table-cell" => Display::TableCell,
                "list-item" => Display::ListItem,
                _ => st.display,
            };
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
            st.position = match val.to_ascii_lowercase().as_str() {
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
        "transform" => {
            if val.eq_ignore_ascii_case("none") {
                st.transform_tx = LengthVal::zero();
                st.transform_ty = LengthVal::zero();
            } else {
                let (tx, ty) = parse_transform_translate(val, ctx);
                st.transform_tx = tx;
                st.transform_ty = ty;
            }
        }
        "inset" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.top = t;
                st.right = r;
                st.bottom = b;
                st.left = l;
            }
        }
        "z-index" => {
            let low = val.trim().to_ascii_lowercase();
            if low == "auto" {
                st.z_index = 0;
                st.has_z_index = false;
            } else if let Ok(z) = low.parse::<i32>() {
                st.z_index = z;
                st.has_z_index = true;
            }
        }
        "float" => {
            st.float = match val.to_ascii_lowercase().as_str() {
                "left" | "inline-start" => FloatMode::Left,
                "right" | "inline-end" => FloatMode::Right,
                "none" => FloatMode::None,
                "inherit" => parent.float,
                _ => st.float,
            };
        }
        "clear" => {
            st.clear = match val.to_ascii_lowercase().as_str() {
                "left" => ClearMode::Left,
                "right" => ClearMode::Right,
                "both" => ClearMode::Both,
                "none" => ClearMode::None,
                _ => st.clear,
            };
        }
        "width" | "inline-size" => {
            let low = val.trim().to_ascii_lowercase();
            if low == "unset" || low == "initial" || low == "auto" {
                st.width = LengthVal::Auto;
                st.width_fit_content = false;
            } else if low == "min-content" || low == "max-content" || low == "fit-content" {
                st.width = LengthVal::Auto;
                st.width_fit_content = true;
            } else if let Some(l) = parse_length(val, ctx) {
                st.width = l;
                st.width_fit_content = false;
            }
        }
        "min-width" | "min-inline-size" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.min_width = LengthVal::zero();
            } else if let Some(l) = parse_length(val, ctx) {
                st.min_width = l;
            }
        }
        "max-width" | "max-inline-size" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.max_width = LengthVal::None;
            } else if let Some(l) = parse_length(val, ctx) {
                st.max_width = l;
            }
        }
        "height" | "block-size" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.height = LengthVal::Auto;
            } else if let Some(l) = parse_length(val, ctx) {
                st.height = l;
            }
        }
        "min-height" | "min-block-size" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.min_height = LengthVal::zero();
            } else if let Some(l) = parse_length(val, ctx) {
                st.min_height = l;
            }
        }
        "max-height" | "max-block-size" => {
            if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("initial") {
                st.max_height = LengthVal::None;
            } else if let Some(l) = parse_length(val, ctx) {
                st.max_height = l;
            }
        }
        "margin" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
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
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some(&first) = parts.first() {
                st.margin_left = first;
                st.margin_right = parts.get(1).copied().unwrap_or(first);
            }
        }
        "margin-block" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some(&first) = parts.first() {
                st.margin_top = first;
                st.margin_bottom = parts.get(1).copied().unwrap_or(first);
            }
        }
        "padding" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.padding_top = t;
                st.padding_right = r;
                st.padding_bottom = b;
                st.padding_left = l;
            }
        }
        "padding-top" | "padding-block-start" => {
            if let Some(l) = parse_length(val, ctx) {
                st.padding_top = l;
            }
        }
        "padding-right" | "padding-inline-end" => {
            if let Some(l) = parse_length(val, ctx) {
                st.padding_right = l;
            }
        }
        "padding-bottom" | "padding-block-end" => {
            if let Some(l) = parse_length(val, ctx) {
                st.padding_bottom = l;
            }
        }
        "padding-left" | "padding-inline-start" => {
            if let Some(l) = parse_length(val, ctx) {
                st.padding_left = l;
            }
        }
        "padding-inline" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some(&first) = parts.first() {
                st.padding_left = first;
                st.padding_right = parts.get(1).copied().unwrap_or(first);
            }
        }
        "padding-block" => {
            let parts: Vec<LengthVal> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_length(p, ctx))
                .collect();
            if let Some(&first) = parts.first() {
                st.padding_top = first;
                st.padding_bottom = parts.get(1).copied().unwrap_or(first);
            }
        }
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => {
            let low = val.trim().to_ascii_lowercase();
            st.has_mask_image = low != "none" && (low.contains("url(") || low.contains("gradient("));
            st.mask_image_url = if low == "none" { None } else { extract_css_url(val) };
        }
        "border" => {
            let (raw_w, is_none, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width = [raw_w; 4];
            st.border_style_none = [is_none; 4];
            let c = col.unwrap_or(cc);
            st.border_top_color = c;
            st.border_right_color = c;
            st.border_bottom_color = c;
            st.border_left_color = c;
        }
        "border-top" | "border-block-start" => {
            let (raw_w, is_none, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[0] = raw_w;
            st.border_style_none[0] = is_none;
            st.border_top_color = col.unwrap_or(cc);
        }
        "border-right" | "border-inline-end" => {
            let (raw_w, is_none, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[1] = raw_w;
            st.border_style_none[1] = is_none;
            st.border_right_color = col.unwrap_or(cc);
        }
        "border-bottom" | "border-block-end" => {
            let (raw_w, is_none, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[2] = raw_w;
            st.border_style_none[2] = is_none;
            st.border_bottom_color = col.unwrap_or(cc);
        }
        "border-left" | "border-inline-start" => {
            let (raw_w, is_none, col) = parse_border_shorthand_full(val, ctx, cc, dark);
            st.raw_border_width[3] = raw_w;
            st.border_style_none[3] = is_none;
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
            let parts: Vec<CssColor> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_color_themed(p, cc, dark))
                .collect();
            if let Some([t, r, b, l]) = expand_box_4(&parts) {
                st.border_top_color = t;
                st.border_right_color = r;
                st.border_bottom_color = b;
                st.border_left_color = l;
            }
        }
        "border-top-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_top_color = parent.border_top_color;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_top_color = c;
            }
        }
        "border-right-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_right_color = parent.border_right_color;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_right_color = c;
            }
        }
        "border-bottom-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_bottom_color = parent.border_bottom_color;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_bottom_color = c;
            }
        }
        "border-left-color" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.border_left_color = parent.border_left_color;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.border_left_color = c;
            }
        }
        "border-style" => {
            let parts: Vec<bool> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| match p.to_ascii_lowercase().as_str() {
                    "none" | "hidden" => Some(true),
                    "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset"
                    | "outset" => Some(false),
                    _ => None,
                })
                .collect();
            if let Some(flags) = expand_box_4(&parts) {
                st.border_style_none = flags;
            }
        }
        "border-radius" => {
            let before_slash = val.split('/').next().unwrap_or(val);
            let parts: Vec<f32> = split_top_level_spaces(before_slash)
                .into_iter()
                .filter_map(|p| {
                    if p.ends_with('%') {
                        p.trim_end_matches('%')
                            .parse::<f32>()
                            .ok()
                            .map(|pct| if pct >= 50.0 { 9999.0 } else { pct })
                    } else {
                        parse_px(p, ctx)
                    }
                })
                .collect();
            if let Some(r) = expand_box_4(&parts) {
                st.border_radius = r;
            }
        }
        "border-top-left-radius" => {
            if let Some(r) = parse_px(val, ctx) {
                st.border_radius[0] = r;
            }
        }
        "border-top-right-radius" => {
            if let Some(r) = parse_px(val, ctx) {
                st.border_radius[1] = r;
            }
        }
        "border-bottom-right-radius" => {
            if let Some(r) = parse_px(val, ctx) {
                st.border_radius[2] = r;
            }
        }
        "border-bottom-left-radius" => {
            if let Some(r) = parse_px(val, ctx) {
                st.border_radius[3] = r;
            }
        }
        "color" => {
            if let Some(c) = parse_color_themed(val, cc, dark) {
                st.color = c;
            }
        }
        "background-color" => {
            if val.eq_ignore_ascii_case("initial") || val.eq_ignore_ascii_case("unset") {
                st.background_color = CssColor::TRANSPARENT;
            } else if let Some(c) = parse_color_themed(val, cc, dark) {
                st.background_color = c;
            }
        }
        "background-image" => {
            if val.eq_ignore_ascii_case("none") {
                st.background_gradient = None;
                st.background_image_url = None;
            } else if let Some(grad) = parse_linear_gradient(val, cc) {
                st.background_gradient = Some(grad);
            } else if let Some(url) = extract_css_url(val) {
                st.background_image_url = Some(url);
            }
        }
        "background-repeat" => {
            st.background_no_repeat = val.to_ascii_lowercase().contains("no-repeat");
        }
        "background-size" => {
            let low = val.trim().to_ascii_lowercase();
            st.background_size_fit = low != "auto" && !low.is_empty();
        }
        "background-attachment" => {
            st.background_fixed = val.trim().eq_ignore_ascii_case("fixed");
        }
        "background" => {
            if val.eq_ignore_ascii_case("none")
                || val.eq_ignore_ascii_case("transparent")
                || val.eq_ignore_ascii_case("initial")
                || val.eq_ignore_ascii_case("unset")
            {
                st.background_color = CssColor::TRANSPARENT;
                st.background_gradient = None;
                st.background_image_url = None;
                st.background_no_repeat = false;
                st.background_fixed = false;
                st.background_pos_x = BgPos::Ratio(0.0);
                st.background_pos_y = BgPos::Ratio(0.0);
            } else {
                // CSS2.1 §14.2.1: reject `background:` shorthand containing >1 color (e.g. `background: red pink`)
                let toks = split_top_level_spaces(val);
                let mut found_color: Option<CssColor> = None;
                let mut color_count = 0usize;
                for tok in &toks {
                    if let Some(c) = parse_color_themed(tok, cc, dark) {
                        found_color = Some(c);
                        color_count += 1;
                    }
                }
                if color_count > 1 {
                    return;
                }
                // Shorthand resets unspecified sub-properties to initial values
                st.background_color = CssColor::TRANSPARENT;
                st.background_gradient = None;
                st.background_image_url = None;
                st.background_no_repeat = false;
                st.background_fixed = false;
                st.background_pos_x = BgPos::Ratio(0.0);
                st.background_pos_y = BgPos::Ratio(0.0);

                let low = val.to_ascii_lowercase();
                if low.contains("no-repeat") {
                    st.background_no_repeat = true;
                }
                if toks.iter().any(|t| t.eq_ignore_ascii_case("fixed")) {
                    st.background_fixed = true;
                }
                if let Some(u) = extract_css_url(val) {
                    st.background_image_url = Some(u);
                }
                parse_background_pos_tokens(val, ctx, &mut st.background_pos_x, &mut st.background_pos_y);
                if let Some(grad) = parse_linear_gradient(val, cc) {
                    st.background_gradient = Some(grad);
                } else if let Some(c) = parse_color_themed(val, cc, dark) {
                    st.background_color = c;
                } else if let Some(c) = found_color {
                    st.background_color = c;
                }
            }
        }
        "background-position" => {
            parse_background_pos_tokens(val, ctx, &mut st.background_pos_x, &mut st.background_pos_y);
        }
        "text-shadow" => {
            st.text_shadow = parse_text_shadow(val, ctx, cc, dark);
        }
        "vertical-align" => {
            let low = val.trim().to_ascii_lowercase();
            st.vertical_align_bottom = low == "bottom" || low == "text-bottom";
            if matches!(low.as_str(), "baseline" | "sub" | "super" | "top" | "text-top" | "middle" | "bottom" | "text-bottom") {
                st.vertical_align_px = 0.0;
            } else if let Some(px) = parse_px(val, ctx) {
                st.vertical_align_px = px;
            }
        }
        "box-shadow" => {
            st.box_shadows = parse_box_shadows(val, ctx, cc);
        }
        "opacity" => {
            if let Ok(op) = val.parse::<f32>() {
                st.opacity = op.clamp(0.0, 1.0);
            }
        }
        "visibility" => {
            st.visibility_hidden = val.eq_ignore_ascii_case("hidden") || val.eq_ignore_ascii_case("collapse");
        }
        "pointer-events" => {
            let low = val.trim().to_ascii_lowercase();
            if low == "none" {
                st.pointer_events_none = true;
            } else if !low.is_empty() && low != "inherit" {
                st.pointer_events_none = false;
            }
        }
        "outline" => {
            let low = val.trim().to_ascii_lowercase();
            st.outline_none = low == "none"
                || low == "0"
                || low == "0px"
                || low.split_whitespace().any(|t| t == "none" || t == "0" || t == "0px");
        }
        "outline-style" => {
            st.outline_none = val.trim().eq_ignore_ascii_case("none");
        }
        "outline-width" => {
            let low = val.trim().to_ascii_lowercase();
            st.outline_none = low == "0" || low == "0px";
        }
        "background-clip" | "-webkit-background-clip" => {
            st.background_clip_text = val.trim().eq_ignore_ascii_case("text");
        }
        "aspect-ratio" => {
            let low = val.trim().to_ascii_lowercase();
            if low == "auto" {
                st.aspect_ratio = None;
            } else if let Some((a, b)) = low.split_once('/') {
                if let (Ok(num), Ok(den)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>())
                    && num > 0.0
                    && den > 0.0
                {
                    st.aspect_ratio = Some(num / den);
                }
            } else if let Ok(r) = low.parse::<f32>()
                && r > 0.0
            {
                st.aspect_ratio = Some(r);
            }
        }
        "object-fit" | "-o-object-fit" => {
            st.object_fit = match val.trim().to_ascii_lowercase().as_str() {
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
        "overflow" | "overflow-x" | "overflow-y" => {
            let low = val.to_ascii_lowercase();
            let tokens: Vec<&str> = low.split_whitespace().collect();
            let y_tok = if prop == "overflow" && tokens.len() >= 2 {
                tokens[1]
            } else {
                tokens.first().copied().unwrap_or("")
            };
            if low.contains("hidden") || low.contains("clip") || low.contains("auto") || low.contains("scroll") {
                st.overflow_hidden = true;
            } else if low == "visible" {
                st.overflow_hidden = false;
            }
            if prop == "overflow" || prop == "overflow-y" {
                if y_tok == "auto" || y_tok == "scroll" {
                    st.overflow_y_scrollable = true;
                } else if y_tok == "hidden" || y_tok == "clip" || y_tok == "visible" {
                    st.overflow_y_scrollable = false;
                }
            }
        }
        "font" => {
            if val.eq_ignore_ascii_case("inherit") {
                st.font_size = parent.font_size;
                st.font_weight = parent.font_weight;
                st.italic = parent.italic;
                st.font_family = parent.font_family.clone();
            } else if let Some(p) = parse_font_shorthand(val, parent.font_weight, parent_ctx) {
                st.italic = p.italic;
                st.font_weight = p.font_weight;
                st.font_size = p.font_size.clamp(0.0, 400.0);
                match p.line_height {
                    FontLineHeight::Normal => {
                        *line_height_ratio = Some(1.45);
                    }
                    FontLineHeight::Ratio(r) => {
                        *line_height_ratio = Some(r);
                    }
                    FontLineHeight::Px(px) => {
                        *line_height_ratio = None;
                        st.line_height = px.max(0.0);
                    }
                }
                if let Some(fam) = p.font_family {
                    st.font_family = fam;
                }
            }
        }
        "font-size" => {
            if let Some(fs) = resolve_font_size(val, parent_ctx) {
                st.font_size = fs.clamp(0.0, 400.0);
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
            }
        }
        "font-weight" => {
            st.font_weight = match val.to_ascii_lowercase().as_str() {
                "normal" => 400,
                "bold" => 700,
                "bolder" => (parent.font_weight + 300).min(900),
                "lighter" => parent.font_weight.saturating_sub(300).max(100),
                num => num.parse::<u16>().unwrap_or(st.font_weight).clamp(100, 900),
            };
        }
        "font-style" => {
            st.italic = matches!(val.to_ascii_lowercase().as_str(), "italic" | "oblique");
        }
        "line-height" => {
            if val.eq_ignore_ascii_case("normal") {
                *line_height_ratio = Some(1.45);
            } else if let Ok(unitless) = val.parse::<f32>() {
                *line_height_ratio = Some(unitless.clamp(0.0, 10.0));
            } else if let Some(px) = parse_px(val, ctx) {
                *line_height_ratio = None;
                st.line_height = px.max(0.0);
            }
        }
        "letter-spacing" => {
            if val.eq_ignore_ascii_case("normal") {
                st.letter_spacing = 0.0;
            } else if let Some(px) = parse_px(val, ctx) {
                st.letter_spacing = px;
            }
        }
        "text-align" => {
            st.text_align = match val.to_ascii_lowercase().as_str() {
                "left" | "start" => TextAlign::Left,
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                "justify" => TextAlign::Justify,
                _ => st.text_align,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            let low = val.to_ascii_lowercase();
            if low.contains("none") {
                st.underline = false;
                st.line_through = false;
            } else {
                if low.contains("underline") {
                    st.underline = true;
                }
                if low.contains("line-through") {
                    st.line_through = true;
                }
            }
        }
        "text-transform" => {
            st.text_transform = match val.to_ascii_lowercase().as_str() {
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                "none" => TextTransform::None,
                _ => st.text_transform,
            };
        }
        "white-space" => {
            st.white_space = match val.to_ascii_lowercase().as_str() {
                "normal" => WhiteSpace::Normal,
                "nowrap" => WhiteSpace::Nowrap,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" | "pre-line" | "break-spaces" => WhiteSpace::PreWrap,
                _ => st.white_space,
            };
        }
        "flex-direction" => {
            st.flex_direction = match val.to_ascii_lowercase().as_str() {
                "row" => FlexDirection::Row,
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => st.flex_direction,
            };
        }
        "-webkit-box-orient" | "box-orient" => {
            st.flex_direction = match val.to_ascii_lowercase().as_str() {
                "vertical" | "block-axis" => FlexDirection::Column,
                "horizontal" | "inline-axis" => FlexDirection::Row,
                _ => st.flex_direction,
            };
        }
        "flex-wrap" => {
            st.flex_wrap = if val.to_ascii_lowercase().starts_with("wrap") {
                FlexWrap::Wrap
            } else {
                FlexWrap::Nowrap
            };
        }
        "justify-content" => {
            st.justify_content = match val.to_ascii_lowercase().as_str() {
                "flex-start" | "start" | "left" => JustifyContent::FlexStart,
                "flex-end" | "end" | "right" => JustifyContent::FlexEnd,
                "center" => JustifyContent::Center,
                "space-between" => JustifyContent::SpaceBetween,
                "space-around" => JustifyContent::SpaceAround,
                "space-evenly" => JustifyContent::SpaceEvenly,
                _ => st.justify_content,
            };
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
        "flex-grow" => {
            if let Ok(g) = val.parse::<f32>() {
                st.flex_grow = g.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Ok(s) = val.parse::<f32>() {
                st.flex_shrink = s.max(0.0);
            }
        }
        "flex-basis" => {
            if let Some(l) = parse_length(val, ctx) {
                st.flex_basis = l;
            }
        }
        "flex" => {
            if val.eq_ignore_ascii_case("none") {
                st.flex_grow = 0.0;
                st.flex_shrink = 0.0;
                st.flex_basis = LengthVal::Auto;
            } else if val.eq_ignore_ascii_case("auto") {
                st.flex_grow = 1.0;
                st.flex_shrink = 1.0;
                st.flex_basis = LengthVal::Auto;
            } else {
                let parts = split_top_level_spaces(val);
                if parts.len() == 1 {
                    if let Ok(g) = parts[0].parse::<f32>() {
                        st.flex_grow = g.max(0.0);
                        st.flex_shrink = 1.0;
                        st.flex_basis = LengthVal::Px(0.0);
                    } else if let Some(b) = parse_length(parts[0], ctx) {
                        st.flex_basis = b;
                    }
                } else {
                    if let Some(Ok(g)) = parts.first().map(|s| s.parse::<f32>()) {
                        st.flex_grow = g.max(0.0);
                    }
                    if let Some(Ok(sh)) = parts.get(1).map(|s| s.parse::<f32>()) {
                        st.flex_shrink = sh.max(0.0);
                    }
                    if let Some(b_str) = parts.get(2) {
                        if let Some(b) = parse_length(b_str, ctx) {
                            st.flex_basis = b;
                        }
                    }
                }
            }
        }
        "gap" | "grid-gap" => {
            let parts: Vec<f32> = split_top_level_spaces(val)
                .into_iter()
                .filter_map(|p| parse_px(p, ctx))
                .collect();
            if let Some(&rg) = parts.first() {
                st.row_gap = rg.max(0.0);
                st.column_gap = parts.get(1).copied().unwrap_or(rg).max(0.0);
            }
        }
        "row-gap" => {
            if let Some(g) = parse_px(val, ctx) {
                st.row_gap = g.max(0.0);
            }
        }
        "column-gap" => {
            if let Some(g) = parse_px(val, ctx) {
                st.column_gap = g.max(0.0);
            }
        }
        "grid-template" => {
            if let Some((before_slash, after_slash)) = val.split_once('/') {
                let areas = parse_grid_template_areas(before_slash);
                if !areas.is_empty() {
                    st.grid_template_areas = areas;
                }
                let (tracks, names, auto_min) = parse_grid_tracks_with_names(after_slash.trim(), ctx);
                if !tracks.is_empty() || auto_min.is_some() {
                    st.grid_template_columns = tracks;
                    st.grid_col_line_names = names;
                    st.grid_auto_fit_min = auto_min;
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
            st.grid_auto_flow_column = val.to_ascii_lowercase().contains("column");
        }
        "grid-template-areas" => {
            if val.eq_ignore_ascii_case("none") {
                st.grid_template_areas.clear();
            } else {
                st.grid_template_areas = parse_grid_template_areas(val);
            }
        }
        "grid-area" => {
            let v = val.trim();
            if v.eq_ignore_ascii_case("auto") {
                st.grid_area = None;
            } else if v.contains('/') {
                let parts: Vec<&str> = v.split('/').map(str::trim).collect();
                if parts.len() >= 2 {
                    let r_str = if parts.len() >= 3 {
                        format!("{} / {}", parts[0], parts[2])
                    } else {
                        parts[0].to_owned()
                    };
                    let c_str = if parts.len() >= 4 {
                        format!("{} / {}", parts[1], parts[3])
                    } else {
                        parts[1].to_owned()
                    };
                    st.grid_row = parse_grid_line_range(&r_str);
                    st.grid_column = parse_grid_line_range(&c_str);
                }
            } else {
                st.grid_area = Some(v.to_owned());
            }
        }
        "grid-column" => {
            st.grid_column = parse_grid_line_range(val);
            st.grid_col_named = if st.grid_column.is_none() {
                parse_grid_named_range(val)
            } else {
                None
            };
        }
        "grid-column-start" => {
            if let Ok(n) = val.trim().parse::<i32>() {
                let s = n.max(1) as usize - 1;
                let e = st.grid_column.map(|(_, e)| e.max(s + 1)).unwrap_or(s + 1);
                st.grid_column = Some((s, e));
            }
        }
        "grid-column-end" => {
            let low = val.trim().to_ascii_lowercase();
            let s = st.grid_column.map(|(s, _)| s).unwrap_or(0);
            if let Some(sp) = low.strip_prefix("span") {
                if let Ok(span) = sp.trim().parse::<usize>() {
                    st.grid_column = Some((s, s + span.max(1)));
                }
            } else if let Ok(n) = low.parse::<i32>() {
                let e = if n < 0 { 99 } else { (n.max(1) as usize - 1).max(s + 1) };
                st.grid_column = Some((s, e));
            }
        }
        "grid-row" => {
            st.grid_row = parse_grid_line_range(val);
            st.grid_row_named = if st.grid_row.is_none() {
                parse_grid_named_range(val)
            } else {
                None
            };
        }
        "grid-row-start" => {
            if let Ok(n) = val.trim().parse::<i32>() {
                let s = n.max(1) as usize - 1;
                let e = st.grid_row.map(|(_, e)| e.max(s + 1)).unwrap_or(s + 1);
                st.grid_row = Some((s, e));
            }
        }
        "grid-row-end" => {
            let low = val.trim().to_ascii_lowercase();
            let s = st.grid_row.map(|(s, _)| s).unwrap_or(0);
            if let Some(sp) = low.strip_prefix("span") {
                if let Ok(span) = sp.trim().parse::<usize>() {
                    st.grid_row = Some((s, s + span.max(1)));
                }
            } else if let Ok(n) = low.parse::<i32>() {
                let e = if n < 0 { 99 } else { (n.max(1) as usize - 1).max(s + 1) };
                st.grid_row = Some((s, e));
            }
        }
        "list-style" | "list-style-type" => {
            let low = val.to_ascii_lowercase();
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
        "border-collapse" => {
            st.border_collapse = val.eq_ignore_ascii_case("collapse");
            if st.border_collapse {
                st.border_spacing = 0.0;
            }
        }
        "border-spacing" => {
            if let Some(first) = split_top_level_spaces(val).first() {
                if let Some(px) = parse_px(first, ctx) {
                    st.border_spacing = px.max(0.0);
                }
            }
        }
        "cursor" => {
            let low = val.trim().to_ascii_lowercase();
            let valid = matches!(
                low.as_str(),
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
                st.cursor = low;
            }
        }
        _ => {}
    }
}

fn parse_align_items(val: &str) -> Option<AlignItems> {
    match val.to_ascii_lowercase().as_str() {
        "stretch" => Some(AlignItems::Stretch),
        "flex-start" | "start" | "self-start" => Some(AlignItems::FlexStart),
        "flex-end" | "end" | "self-end" => Some(AlignItems::FlexEnd),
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

fn finalize_border_widths(st: &mut ComputedStyle) {
    st.border_top_width = if st.border_style_none[0] { 0.0 } else { st.raw_border_width[0] };
    st.border_right_width = if st.border_style_none[1] { 0.0 } else { st.raw_border_width[1] };
    st.border_bottom_width = if st.border_style_none[2] { 0.0 } else { st.raw_border_width[2] };
    st.border_left_width = if st.border_style_none[3] { 0.0 } else { st.raw_border_width[3] };
}

fn parse_border_shorthand_full(
    val: &str,
    ctx: UnitContext,
    current_color: CssColor,
    dark_mode: bool,
) -> (f32, bool, Option<CssColor>) {
    let mut width = 3.0f32; // CSS initial `border-width: medium` (3px)
    let mut style_none = false;
    let mut has_visible_style = false;
    let mut color = None;

    for tok in split_top_level_spaces(val) {
        let low = tok.to_ascii_lowercase();
        if low == "none" || low == "hidden" {
            style_none = true;
        } else if matches!(
            low.as_str(),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"
        ) {
            has_visible_style = true;
        } else if let Some(w) = parse_border_width_token(tok, ctx) {
            width = w;
        } else if let Some(c) = parse_color_themed(tok, current_color, dark_mode) {
            color = Some(c);
        }
    }
    let is_none = style_none || !has_visible_style;
    (width, is_none, color)
}

enum FontLineHeight {
    Normal,
    Ratio(f32),
    Px(f32),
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
    let line_height = if let Some(lh) = lh_part {
        if lh.is_empty() || lh.eq_ignore_ascii_case("normal") {
            FontLineHeight::Normal
        } else if let Ok(unitless) = lh.parse::<f32>() {
            FontLineHeight::Ratio(unitless.clamp(0.0, 10.0))
        } else if let Some(px) = parse_px(lh, own_ctx) {
            FontLineHeight::Px(px.max(0.0))
        } else {
            FontLineHeight::Normal
        }
    } else {
        FontLineHeight::Normal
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

fn parse_transform_translate(val: &str, ctx: UnitContext) -> (LengthVal, LengthVal) {
    let mut tx = LengthVal::zero();
    let mut ty = LengthVal::zero();
    let lower = val.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = lower[i..].find("translate") {
            let start = i + rel;
            let after_kw = start + "translate".len();
            let Some(paren_rel) = lower[after_kw..].find('(') else {
                break;
            };
            let kind = &lower[after_kw..after_kw + paren_rel];
            let arg_start = after_kw + paren_rel + 1;
            let mut depth = 1i32;
            let mut end = arg_start;
            while end < bytes.len() {
                if bytes[end] == b'(' {
                    depth += 1;
                } else if bytes[end] == b')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                end += 1;
            }
            let inner = &val[arg_start..end];
            let args: Vec<&str> = inner.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            match kind {
                "x" => {
                    if let Some(&a0) = args.first()
                        && let Some(l) = parse_length(a0, ctx)
                    {
                        tx = l;
                    }
                }
                "y" => {
                    if let Some(&a0) = args.first()
                        && let Some(l) = parse_length(a0, ctx)
                    {
                        ty = l;
                    }
                }
                "" | "3d" => {
                    if let Some(&a0) = args.first()
                        && let Some(l) = parse_length(a0, ctx)
                    {
                        tx = l;
                    }
                    if let Some(&a1) = args.get(1)
                        && let Some(l) = parse_length(a1, ctx)
                    {
                        ty = l;
                    }
                }
                _ => {}
            }
            i = (end + 1).min(bytes.len());
        } else {
            break;
        }
    }
    (tx, ty)
}

fn parse_background_pos_tokens(
    val: &str,
    ctx: UnitContext,
    out_x: &mut BgPos,
    out_y: &mut BgPos,
) {
    let mut horiz: Option<BgPos> = None;
    let mut vert: Option<BgPos> = None;
    let mut positional: Vec<BgPos> = Vec::new();
    for tok in split_top_level_spaces(val) {
        let low = tok.to_ascii_lowercase();
        match low.as_str() {
            "left" => horiz = Some(BgPos::Ratio(0.0)),
            "right" => horiz = Some(BgPos::Ratio(1.0)),
            "top" => vert = Some(BgPos::Ratio(0.0)),
            "bottom" => vert = Some(BgPos::Ratio(1.0)),
            "center" => positional.push(BgPos::Ratio(0.5)),
            _ if low.ends_with('%') => {
                if let Ok(p) = low[..low.len() - 1].parse::<f32>() {
                    positional.push(BgPos::Ratio(p / 100.0));
                }
            }
            _ => {
                if !low.starts_with("url(")
                    && !low.contains("repeat")
                    && !low.contains("gradient")
                    && let Some(px) = parse_px(&low, ctx)
                {
                    positional.push(BgPos::Px(px));
                }
            }
        }
    }
    if let Some(h) = horiz {
        *out_x = h;
    } else if let Some(&p) = positional.first() {
        *out_x = p;
    }
    if let Some(v) = vert {
        *out_y = v;
    } else if horiz.is_some() {
        if let Some(&p) = positional.first() {
            *out_y = p;
        }
    } else if let Some(&p) = positional.get(1) {
        *out_y = p;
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

fn parse_grid_line_range(val: &str) -> Option<(usize, usize)> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("auto") || v.is_empty() {
        return None;
    }
    if let Some((a, b)) = v.split_once('/') {
        let a = a.trim();
        let b = b.trim();
        let start = a.parse::<i32>().ok()?.max(1) as usize - 1;
        let low_b = b.to_ascii_lowercase();
        if let Some(span_str) = low_b.strip_prefix("span") {
            let span = span_str.trim().parse::<usize>().ok()?.max(1);
            return Some((start, start + span));
        }
        let end_i = b.parse::<i32>().ok()?;
        let end = if end_i < 0 {
            99
        } else {
            (end_i.max(1) as usize - 1).max(start + 1)
        };
        Some((start, end))
    } else {
        let low = v.to_ascii_lowercase();
        if let Some(span_str) = low.strip_prefix("span") {
            let span = span_str.trim().parse::<usize>().ok()?.max(1);
            return Some((0, span));
        }
        let start = v.parse::<i32>().ok()?.max(1) as usize - 1;
        Some((start, start + 1))
    }
}

fn extract_css_url(val: &str) -> Option<String> {
    let low = val.to_ascii_lowercase();
    let idx = low.find("url(")?;
    let rest = &val[idx + 4..];
    let end = rest.find(')')?;
    let u = rest[..end]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'');
    if u.is_empty() {
        None
    } else {
        Some(u.to_owned())
    }
}

fn parse_grid_named_range(val: &str) -> Option<(String, Option<String>)> {
    let v = val.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("auto") {
        return None;
    }
    if let Some((a, b)) = v.split_once('/') {
        let a = a.trim();
        let b = b.trim();
        if !a.is_empty() && a.parse::<i32>().is_err() {
            let b_opt = if b.is_empty() || b.eq_ignore_ascii_case("auto") {
                None
            } else {
                Some(b.to_owned())
            };
            return Some((a.to_owned(), b_opt));
        }
    } else if v.parse::<i32>().is_err() && !v.to_ascii_lowercase().starts_with("span") {
        return Some((v.to_owned(), None));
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
                line_names[idx].push(name.to_owned());
            }
            continue;
        }
        let low = tok.to_ascii_lowercase();
        if let Some(inner) = low.strip_prefix("repeat(").and_then(|x| x.strip_suffix(')')) {
            if let Some((count_str, pattern)) = inner.split_once(',') {
                let c = count_str.trim();
                if c == "auto-fit" || c == "auto-fill" {
                    if let Some(mm) = pattern
                        .trim()
                        .strip_prefix("minmax(")
                        .and_then(|x| x.strip_suffix(')'))
                    {
                        if let Some((min_part, _)) = mm.split_once(',') {
                            if let Some(min_px) = parse_px(min_part.trim(), ctx) {
                                auto_min = Some(min_px.max(40.0));
                            }
                        }
                    }
                } else if let Ok(n) = c.parse::<usize>() {
                    let (sub, _, _) = parse_grid_tracks_with_names(pattern, ctx);
                    for _ in 0..n.min(32) {
                        tracks.extend_from_slice(&sub);
                    }
                }
            }
        } else if let Some(fc) = low.strip_prefix("fit-content(").and_then(|x| x.strip_suffix(')')) {
            if let Some(px) = parse_px(fc.trim(), ctx) {
                if px <= 0.5 {
                    tracks.push(GridTrack::Px(0.0));
                } else {
                    tracks.push(GridTrack::MaxCapFr(px));
                }
            } else {
                tracks.push(GridTrack::Auto);
            }
        } else if let Some(fr_str) = low.strip_suffix("fr") {
            if let Ok(fr) = fr_str.trim().parse::<f32>() {
                tracks.push(GridTrack::Fr(fr.max(0.0)));
            }
        } else if low == "min-content" || low == "max-content" {
            tracks.push(GridTrack::MinContent);
        } else if low == "auto" {
            tracks.push(GridTrack::Auto);
        } else if let Some(mm) = low.strip_prefix("minmax(").and_then(|x| x.strip_suffix(')')) {
            if let Some((min_part, max_part)) = mm.split_once(',') {
                let (sub, _, _) = parse_grid_tracks_with_names(max_part.trim(), ctx);
                if let Some(&t) = sub.first() {
                    let min_is_zero = parse_px(min_part.trim(), ctx).is_some_and(|p| p <= 0.5);
                    if min_is_zero {
                        if let GridTrack::Px(max_px) = t {
                            tracks.push(GridTrack::MaxCapFr(max_px));
                            continue;
                        }
                    }
                    tracks.push(t);
                }
            }
        } else if let Some(len) = parse_length(tok, ctx) {
            match len {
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
