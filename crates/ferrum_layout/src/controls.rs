//! Use the same glyph positions for selection, cursor painting and hit testing.
use crate::{LayoutNode, LayoutTree, PaintWebpageParams, Rect};
use ferrum_html::{ElementData, NodeId};
use ferrum_render::{FontSystem, Painter};
use std::borrow::Cow;
use std::ops::Range;

struct Line {
    start: usize,
    end: usize,
    text: String,
    xs: Vec<f32>,
}
impl Line {
    fn x(&self, raw: &str, offset: usize) -> f32 {
        let column = raw[self.start..offset.clamp(self.start, self.end)]
            .chars()
            .count();
        self.xs[column]
    }
    fn width(&self) -> f32 {
        self.xs.iter().copied().fold(0.0f32, f32::max)
    }
}
struct TextLayout<'a> {
    text: Cow<'a, str>,
    active_segment: Option<Range<usize>>,
    lines: Vec<Line>,
    caret_row: usize,
    line_height: f32,
    scroll_x: f32,
    scroll_y: f32,
    ascent: f32,
    height: f32,
}

impl<'a> TextLayout<'a> {
    fn new(
        fonts: &mut FontSystem,
        node: &LayoutNode,
        el: &'a ElementData,
        zoom: f32,
        focused: bool,
    ) -> Self {
        let temporal = el.temporal_display(focused);
        let active_segment = temporal.as_ref().and_then(|(_, active)| active.clone());
        let text: Cow<'a, str> = match temporal {
            Some((display, _)) => Cow::Owned(display),
            None => Cow::Borrowed(el.input_value.as_str()),
        };
        let family = &node.style.font_family;
        let fs = node.style.font_size * zoom;
        let width = node.dims.content.width * zoom;
        let height = node.dims.content.height * zoom;
        let password = el.tag_name == "input"
            && el
                .get_attr("type")
                .is_some_and(|s| s.eq_ignore_ascii_case("password"));
        let multi = el.tag_name == "textarea";
        let wrap =
            multi && el.get_attr("role") != Some("combobox") && el.get_attr("wrap") != Some("off");
        let (asc, desc) =
            fonts.font_vertical_metrics(family, fs, node.style.font_weight, node.style.italic);
        // Font descent is signed. Ascenders and descenders both occupy space.
        let glyph_height = (asc - desc).max(fs);
        let line_height = if multi {
            (node.style.line_height * zoom).max(fs * 1.15)
        } else {
            height
        }
        .max(1.);
        let mut lines = Vec::new();
        let mut offset = 0;
        for raw in text.split('\n') {
            let display = if password {
                "•".repeat(raw.chars().count())
            } else {
                raw.to_owned()
            };
            let xs = fonts.styled_positions(&display, &node.style, zoom);
            let monotonic = xs.windows(2).all(|w| w[1] >= w[0]);
            let mut first = 0;
            let mut begin = 0;
            if wrap && width > 0. {
                let mut stops = ferrum_render::text::caret_stops(raw).peekable();
                while let Some((column, idx)) = stops.next() {
                    let Some(&(after, after_idx)) = stops.peek() else {
                        break;
                    };
                    let seg_w = if monotonic {
                        xs[after] - xs[first]
                    } else {
                        fonts.measure_style(&raw[begin..after_idx], &node.style) * zoom
                    };
                    if column > first && seg_w > width {
                        let slice_xs = if monotonic {
                            xs[first..=column].iter().map(|x| x - xs[first]).collect()
                        } else {
                            fonts.styled_positions(&raw[begin..idx], &node.style, zoom)
                        };
                        lines.push(Line {
                            start: offset + begin,
                            end: offset + idx,
                            text: raw[begin..idx].into(),
                            xs: slice_xs,
                        });
                        first = column;
                        begin = idx;
                    }
                }
            }
            let text = if begin == 0 {
                display
            } else {
                raw[begin..].into()
            };
            let xs = if first == 0 {
                xs
            } else if monotonic {
                xs[first..].iter().map(|x| x - xs[first]).collect()
            } else {
                fonts.styled_positions(&text, &node.style, zoom)
            };
            lines.push(Line {
                start: offset + begin,
                end: offset + raw.len(),
                text,
                xs,
            });
            offset += raw.len() + 1;
        }
        let caret = el.selection_ends().1;
        let caret_row = lines
            .partition_point(|l| l.start <= caret)
            .saturating_sub(1);
        let mut scroll_x = 0.;
        let mut scroll_y = 0.;
        if focused {
            let scroll_caret = active_segment.as_ref().map_or(caret, |range| range.end);
            let x = lines[caret_row].x(text.as_ref(), scroll_caret);
            scroll_x = (x - (width - 2. * zoom).max(1.)).max(0.);
            scroll_y = (caret_row as f32 * line_height - (height - line_height).max(0.)).max(0.);
        }
        Self {
            text,
            active_segment,
            lines,
            caret_row,
            line_height,
            scroll_x,
            scroll_y,
            ascent: asc,
            height: glyph_height,
        }
    }
}

fn align(node: &LayoutNode, zoom: f32, line_width: f32) -> f32 {
    let available = (node.dims.content.width * zoom - line_width).max(0.);
    match node.style.text_align.physical(node.style.direction_rtl) {
        ferrum_css::TextAlign::Center => available * 0.5,
        ferrum_css::TextAlign::Right => available,
        _ => 0.,
    }
}

pub fn measure_text_control(
    fonts: &mut FontSystem,
    node: &LayoutNode,
    el: &ElementData,
) -> (f32, f32) {
    let text = TextLayout::new(fonts, node, el, 1., false);
    let w = text
        .lines
        .iter()
        .map(Line::width)
        .fold(0., f32::max);
    (w, text.lines.len() as f32 * text.line_height)
}

pub(crate) fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: &PaintWebpageParams<'_>,
    id: NodeId,
    node: &LayoutNode,
    rect: Rect,
    opacity: f32,
) {
    let Some(el) = params.doc.as_element(id) else {
        return;
    };
    let focused = params.focused_node == Some(id);
    let metrics = TextLayout::new(fonts, node, el, params.zoom, focused);
    let col = node.style.color.with_opacity(opacity).to_rgba_array();
    let lh = metrics.line_height;
    let pad = (lh.min(rect.height) - metrics.height) * 0.5;
    let range = el.selection_range();
    // A tight CSS line box may have negative leading. Allow ink to use the
    // vertical padding but never the border or the next scrolled line.
    let top = (-pad).clamp(0., node.dims.padding.top.max(0.) * params.zoom);
    let bottom = (-pad).clamp(0., node.dims.padding.bottom.max(0.) * params.zoom);
    painter.push_clip(rect.x, rect.y - top, rect.width, rect.height + top + bottom);
    if metrics.text.is_empty()
        && let Some(placeholder) = el.get_attr("placeholder")
    {
        let hint = node.style.placeholder.as_deref().unwrap_or(&node.style);
        let fs = hint.font_size * params.zoom;
        let (asc, desc) =
            fonts.font_vertical_metrics(&hint.font_family, fs, hint.font_weight, hint.italic);
        let base = (lh.min(rect.height) - (asc - desc).max(fs)) * 0.5 + asc;
        let alpha = if hint.visibility_hidden {
            0.
        } else if node.style.placeholder.is_some() {
            hint.opacity * opacity
        } else {
            opacity
        };
        let color = hint.color.with_opacity(alpha).to_rgba_array();
        for (i, line) in placeholder.split('\n').enumerate() {
            let y = rect.y + i as f32 * lh;
            if y > rect.y + rect.height {
                break;
            }
            let width = fonts.measure_style(line, hint) * params.zoom;
            let x = rect.x + align(node, params.zoom, width);
            painter.draw_styled_text(
                fonts,
                x,
                y + base,
                line,
                hint,
                params.zoom,
                color,
            );
        }
    }
    for (row, line) in metrics.lines.iter().enumerate() {
        let y = rect.y + row as f32 * lh - metrics.scroll_y;
        if y + lh < rect.y {
            continue;
        }
        if y >= rect.y + rect.height {
            break;
        }
        let width = line.width();
        let x = rect.x + align(node, params.zoom, width) - metrics.scroll_x;
        if focused && !range.is_empty() && range.start <= line.end && range.end > line.start {
            let s = range.start.clamp(line.start, line.end);
            let e = range.end.clamp(line.start, line.end);
            let c0 = metrics.text.as_ref()[line.start..s].chars().count();
            let c1 = metrics.text.as_ref()[line.start..e].chars().count();
            for (lo, hi) in fonts.styled_selection_spans(&line.text, c0..c1, &node.style, params.zoom)
            {
                painter.fill_rect(
                    x + lo,
                    y + pad,
                    (hi - lo).max(2.),
                    metrics.height,
                    [81, 151, 255, 115],
                );
            }
        }
        if focused
            && let Some(active) = metrics.active_segment.as_ref()
            && active.start <= line.end
            && active.end > line.start
        {
            let s = active.start.clamp(line.start, line.end);
            let e = active.end.clamp(line.start, line.end);
            let c0 = metrics.text.as_ref()[line.start..s].chars().count();
            let c1 = metrics.text.as_ref()[line.start..e].chars().count();
            for (lo, hi) in fonts.styled_selection_spans(&line.text, c0..c1, &node.style, params.zoom)
            {
                painter.fill_rect(
                    x + lo,
                    y + pad,
                    (hi - lo).max(2.),
                    metrics.height,
                    [81, 151, 255, 115],
                );
            }
        }
        if !line.text.is_empty() {
            painter.draw_styled_text(
                fonts,
                x,
                y + pad + metrics.ascent,
                &line.text,
                &node.style,
                params.zoom,
                col,
            );
            if el.can_edit() && crate::spellcheck::should_spellcheck(params.doc, id, el) {
                let misspelled = crate::spellcheck::global_find_misspelled(&line.text);
                if !misspelled.is_empty() {
                    let wave_y = y + pad + metrics.ascent + (2.0 * params.zoom).max(1.5);
                    for span in misspelled {
                        let c0 = line.text[..span.start].chars().count();
                        let c1 = line.text[..span.end].chars().count();
                        let x0 = x + line.xs.get(c0).copied().unwrap_or(0.0);
                        let x1 = x + line.xs.get(c1).copied().unwrap_or(width);
                        crate::spellcheck::draw_wavy_underline(
                            painter,
                            x0,
                            wave_y,
                            (x1 - x0).max(2.0),
                            params.zoom,
                            [220, 38, 38, 220],
                        );
                    }
                }
            }
        }
        if focused
            && row == metrics.caret_row
            && range.is_empty()
            && params.caret_visible
            && el.can_edit()
            && metrics.active_segment.is_none()
        {
            let caret_x = (x + line.x(metrics.text.as_ref(), el.selection_ends().1))
                .min(rect.x + rect.width - params.zoom);
            let color = if col[3] < 20 {
                [37, 99, 235, 255]
            } else {
                [col[0], col[1], col[2], col[3].max(230)]
            };
            painter.fill_rect(
                caret_x,
                y + pad,
                (1.6 * params.zoom).max(1.5),
                metrics.height,
                color,
            );
        }
    }
    painter.pop_clip();
}

/// Return the UTF-8 insertion point nearest the given offset in the border box.
pub fn text_control_offset(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    id: NodeId,
    el: &ElementData,
    offset: (f32, f32),
    zoom: f32,
    focused: bool,
) -> Option<usize> {
    let mut todo = vec![&tree.root];
    while let Some(node) = todo.pop() {
        if node.dom_node != Some(id) {
            todo.extend(node.children.iter());
            continue;
        }
        let layout = TextLayout::new(fonts, node, el, zoom, focused);
        let bb = node.dims.border_box();
        let content = node.dims.content;
        let x = (offset.0 + bb.x - content.x) * zoom + layout.scroll_x;
        let y = (offset.1 + bb.y - content.y) * zoom + layout.scroll_y;
        let row = (y / layout.line_height).floor() as usize;
        let line = &layout.lines[row.min(layout.lines.len() - 1)];
        let x = x - align(node, zoom, line.width());
        let mut best = line.start;
        let mut best_dist = f32::INFINITY;
        let raw = &layout.text.as_ref()[line.start..line.end];
        for (column, offset) in ferrum_render::text::caret_stops(raw) {
            let Some(&cx) = line.xs.get(column) else {
                break;
            };
            let dist = (cx - x).abs();
            if dist < best_dist {
                best_dist = dist;
                best = line.start + offset;
            }
        }
        return Some(best);
    }
    None
}

fn range_is_vertical(el: &ElementData, w: f32, h: f32) -> bool {
    el.get_attr("orient")
        .is_some_and(|v| v.eq_ignore_ascii_case("vertical"))
        || (h > w * 1.5 && w > 0.0)
}

fn range_thumb_diameter(minor: f32, major: f32, z: f32) -> f32 {
    minor
        .min(18.0 * z)
        .clamp(12.0 * z, 18.0 * z)
        .min(major.max(4.0 * z))
}

/// Paints `<input type="range">` with track, filled progress segment, and circular thumb.
pub(crate) fn paint_range(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    id: NodeId,
    node: &LayoutNode,
    el: &ElementData,
    rect: Rect,
    opacity: f32,
) {
    let z = params.zoom.max(0.1);
    if rect.width <= 0.5 || rect.height <= 0.5 {
        return;
    }
    let eff_opacity = if el.disabled { opacity * 0.45 } else { opacity };
    let a = (255.0 * eff_opacity).round().clamp(0.0, 255.0) as u8;
    let dark = node.style.dark_color_scheme;
    let accent = node
        .style
        .accent_color
        .map(|c| c.with_opacity(eff_opacity).to_rgba_array())
        .unwrap_or_else(|| {
            if dark {
                [96, 165, 250, a]
            } else {
                [37, 99, 235, a]
            }
        });
    let track_bg = if dark {
        [71, 85, 105, a]
    } else {
        [203, 213, 225, a]
    };

    let spec = el.range_spec();
    let frac = spec.fraction(el.range_value());
    let vertical = range_is_vertical(el, rect.width, rect.height);
    let rtl = node.style.direction_rtl;
    let minor = if vertical { rect.width } else { rect.height };
    let major = if vertical { rect.height } else { rect.width };
    let thumb_d = range_thumb_diameter(minor, major, z);
    let thumb_r = thumb_d * 0.5;
    let track_t = (minor * 0.3).clamp(4.0 * z, 8.0 * z).min(minor.max(2.0 * z));
    let track_r = [track_t * 0.5; 4];
    let travel = (major - thumb_d).max(0.0);

    let (thumb_cx, thumb_cy) = if vertical {
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.bottom() - thumb_r - frac * travel;
        if !node.style.appearance_none || node.style.background_color.a == 0 {
            painter.fill_rounded_rect(
                cx - track_t * 0.5,
                rect.y,
                track_t,
                rect.height,
                track_r,
                track_bg,
            );
        }
        let filled_h = (rect.bottom() - cy).clamp(0.0, rect.height);
        if filled_h > 0.5 {
            painter.fill_rounded_rect(
                cx - track_t * 0.5,
                cy,
                track_t,
                filled_h,
                track_r,
                accent,
            );
        }
        (cx, cy)
    } else {
        let vfrac = if rtl { 1.0 - frac } else { frac };
        let cx = rect.x + thumb_r + vfrac * travel;
        let cy = rect.y + rect.height * 0.5;
        if !node.style.appearance_none || node.style.background_color.a == 0 {
            painter.fill_rounded_rect(
                rect.x,
                cy - track_t * 0.5,
                rect.width,
                track_t,
                track_r,
                track_bg,
            );
        }
        if rtl {
            let filled_w = (rect.right() - cx).clamp(0.0, rect.width);
            if filled_w > 0.5 {
                painter.fill_rounded_rect(
                    cx,
                    cy - track_t * 0.5,
                    filled_w,
                    track_t,
                    track_r,
                    accent,
                );
            }
        } else {
            let filled_w = (cx - rect.x).clamp(0.0, rect.width);
            if filled_w > 0.5 {
                painter.fill_rounded_rect(
                    rect.x,
                    cy - track_t * 0.5,
                    filled_w,
                    track_t,
                    track_r,
                    accent,
                );
            }
        }
        (cx, cy)
    };

    if params.focused_node == Some(id) && !el.disabled {
        let halo_r = thumb_r + 3.0 * z;
        let halo_col = [accent[0], accent[1], accent[2], (a as u16 * 75 / 255) as u8];
        painter.fill_rounded_rect(
            thumb_cx - halo_r,
            thumb_cy - halo_r,
            halo_r * 2.0,
            halo_r * 2.0,
            [halo_r; 4],
            halo_col,
        );
    }

    let thumb_x = thumb_cx - thumb_r;
    let thumb_y = thumb_cy - thumb_r;
    painter.fill_rounded_rect(thumb_x, thumb_y, thumb_d, thumb_d, [thumb_r; 4], accent);
    let ring = if dark {
        [241, 245, 249, a]
    } else {
        [255, 255, 255, a]
    };
    painter.stroke_rounded_border(
        thumb_x,
        thumb_y,
        thumb_d,
        thumb_d,
        [thumb_r; 4],
        [1.5 * z; 4],
        [ring; 4],
    );
}

fn bar_geometry(rect: Rect) -> (f32, f32, [f32; 4]) {
    // Chrome 159 paints the native bar centered at half the content height.
    let bar_h = (rect.height * 0.5).max(1.0);
    let bar_y = rect.y + (rect.height - bar_h) * 0.5;
    (bar_y, bar_h, [bar_h * 0.5; 4])
}

fn control_author_styled(style: &ferrum_css::ComputedStyle) -> bool {
    use ferrum_css::LengthVal;
    style.appearance_none
        || style.background_color.a > 0
        || style.background_gradient.is_some()
        || style.background_image_url.is_some()
        || !style.background_layers.is_empty()
        || !style.box_shadows.is_empty()
        || style.border_top_width > 0.0
        || style.border_right_width > 0.0
        || style.border_bottom_width > 0.0
        || style.border_left_width > 0.0
        || style.has_border_radius()
        || [
            &style.padding_top,
            &style.padding_right,
            &style.padding_bottom,
            &style.padding_left,
        ]
        .into_iter()
        .any(|l| match l {
            LengthVal::Px(v) => *v > 0.05,
            LengthVal::Percent(p) => *p > 0.0,
            LengthVal::Calc { px, percent } => *px > 0.0 || *percent > 0.0,
            LengthVal::Ch { count, .. } => *count > 0.0,
            LengthVal::Math(_) => true,
            _ => false,
        })
}

fn style_has_background(style: &ferrum_css::ComputedStyle) -> bool {
    style.background_authored
        || style.background_color.a > 0
        || style.background_gradient.is_some()
        || style.background_image_url.is_some()
        || !style.background_layers.is_empty()
}

/// Returns whether an indeterminate `<progress>` paints a visible moving bar.
pub fn indeterminate_progress_paints_animation(style: &ferrum_css::ComputedStyle) -> bool {
    if style.display == ferrum_css::Display::None
        || style.visibility_hidden
        || style.opacity <= 0.0
    {
        return false;
    }
    if control_author_styled(style) {
        let pseudo = style.progress_webkit.as_deref();
        if pseudo.and_then(|p| p.bar.as_deref()).is_some_and(pseudo_hidden) {
            return false;
        }
        if let Some(vs) = pseudo.and_then(|p| p.value.as_deref()) {
            if pseudo_hidden(vs) {
                return false;
            }
            let empty_authored_bg = vs.background_authored
                && vs.background_color.a == 0
                && vs.background_gradient.is_none()
                && vs.background_image_url.is_none()
                && vs.background_layers.is_empty();
            let no_border = vs.border_top_width <= 0.05
                && vs.border_right_width <= 0.05
                && vs.border_bottom_width <= 0.05
                && vs.border_left_width <= 0.05;
            if empty_authored_bg && no_border {
                return false;
            }
        }
    }
    true
}

/// An authored pseudo-element rule that hides the pseudo box must suppress
/// the corresponding default part instead of falling back to native painting
/// (Chrome 159: `opacity:0`, `display:none` and `visibility:hidden` all hide
/// the value/bar).
fn pseudo_hidden(style: &ferrum_css::ComputedStyle) -> bool {
    style.display == ferrum_css::Display::None
        || style.opacity <= 0.0
        || style.visibility_hidden
}

fn pseudo_radii(style: &ferrum_css::ComputedStyle, rect: Rect, z: f32) -> [f32; 4] {
    let r = style.resolved_border_radius(
        (rect.width / z).max(0.0),
        (rect.height / z).max(0.0),
    );
    [r[0] * z, r[1] * z, r[2] * z, r[3] * z]
}

fn paint_pseudo_border(
    painter: &mut Painter,
    style: &ferrum_css::ComputedStyle,
    rect: Rect,
    radii: [f32; 4],
    opacity: f32,
    z: f32,
) {
    let widths = [
        style.border_top_width * z,
        style.border_right_width * z,
        style.border_bottom_width * z,
        style.border_left_width * z,
    ];
    if widths.iter().all(|&w| w <= 0.05) {
        return;
    }
    let colors = [
        style.border_top_color,
        style.border_right_color,
        style.border_bottom_color,
        style.border_left_color,
    ]
    .map(|c| c.with_opacity(opacity).to_rgba_array());
    painter.stroke_rounded_border(
        rect.x, rect.y, rect.width, rect.height, radii, widths, colors,
    );
}

/// Chrome 159 indeterminate progress sweep: a 20%-wide segment glides between
/// the pill edges in a 2 s ping-pong cycle. Returns the segment's left offset.
pub(crate) fn progress_indeterminate_offset(width: f32, time_ms: f64) -> f32 {
    let period = 2000.0_f64;
    let t = (time_ms.rem_euclid(period) / period) as f32;
    let tri = if t < 0.5 { t * 2.0 } else { 2.0 - t * 2.0 };
    width * 0.8 * tri.clamp(0.0, 1.0)
}

const FALLBACK_METER_TRACK: [[u8; 3]; 10] = [
    [225, 225, 225],
    [233, 233, 233],
    [231, 231, 231],
    [217, 217, 217],
    [204, 204, 204],
    [204, 204, 204],
    [208, 208, 208],
    [211, 211, 211],
    [215, 215, 215],
    [219, 219, 219],
];
const FALLBACK_METER_GREEN: [[u8; 3]; 10] = [
    [179, 225, 132],
    [195, 233, 157],
    [187, 224, 146],
    [153, 197, 98],
    [119, 170, 51],
    [119, 170, 51],
    [130, 181, 66],
    [141, 192, 81],
    [153, 204, 96],
    [164, 215, 111],
];

fn sample_stops(stops: &[[u8; 3]; 10], t: f32) -> [u8; 3] {
    let u = (t.clamp(0.0, 1.0) * 10.0 - 0.5).clamp(0.0, 9.0);
    let i = u.floor() as usize;
    let j = (i + 1).min(9);
    let f = u - i as f32;
    let a = stops[i];
    let b = stops[j];
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * f).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * f).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * f).round() as u8,
    ]
}

fn meter_fallback_fill(quality: ferrum_html::MeterQuality, t: f32) -> [u8; 3] {
    use ferrum_html::MeterQuality::{EvenLessGood, Optimum};
    let green = sample_stops(&FALLBACK_METER_GREEN, t);
    match quality {
        Optimum => green,
        EvenLessGood => {
            let delta = [216i32 - 119, 59 - 170, 1 - 51];
            [
                (green[0] as i32 + delta[0]).clamp(0, 255) as u8,
                (green[1] as i32 + delta[1]).clamp(0, 255) as u8,
                (green[2] as i32 + delta[2]).clamp(0, 255) as u8,
            ]
        }
        _ => {
            let delta = [255i32 - 119, 185 - 170, 0 - 51];
            [
                (green[0] as i32 + delta[0]).clamp(0, 255) as u8,
                (green[1] as i32 + delta[1]).clamp(0, 255) as u8,
                (green[2] as i32 + delta[2]).clamp(0, 255) as u8,
            ]
        }
    }
}

fn fill_fallback_gradient(
    painter: &mut Painter,
    rect: Rect,
    radii: [f32; 4],
    alpha: u8,
    sample: impl Fn(f32) -> [u8; 3],
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let h = rect.height.max(1.0);
    painter.fill_shaded_rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        radii,
        false,
        true,
        |_dx, dy| {
            let c = sample((dy / h).clamp(0.0, 1.0));
            [c[0], c[1], c[2], alpha]
        },
    );
}

/// Paints the native `<progress>` pill measured in Chrome 159 (light/dark
/// color-scheme, LTR/RTL, 20% indeterminate segment), the `appearance: none`/
/// author-styled fallback (green/gray), and author `::-webkit-progress-*`
/// styling that Chrome applies only in fallback mode.
pub(crate) fn paint_progress(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    _id: NodeId,
    node: &LayoutNode,
    el: &ElementData,
    rect: Rect,
    opacity: f32,
) {
    let z = params.zoom.max(0.1);
    if rect.width <= 0.5 || rect.height <= 0.5 {
        return;
    }
    let style = &node.style;
    let fallback = control_author_styled(style);
    let a = (255.0 * opacity).round().clamp(0.0, 255.0) as u8;
    let rtl = style.direction_rtl;
    let indeterminate = el.is_indeterminate_progress();
    if fallback {
        let pseudo = style.progress_webkit.as_deref();
        let bar_entry = pseudo.and_then(|p| p.bar.as_deref());
        if bar_entry.is_some_and(pseudo_hidden) {
            // Chrome hides the whole control when the progress bar pseudo is
            // hidden, including its value child.
            return;
        }
        let bar_style = bar_entry;
        let (value_style, value_hidden) = match pseudo.and_then(|p| p.value.as_deref()) {
            Some(s) if pseudo_hidden(s) => (None, true),
            Some(s) => (Some(s), false),
            None => (None, false),
        };
        let bar_opacity = opacity * bar_style.map_or(1.0, |s| s.opacity);
        let value_opacity = bar_opacity * value_style.map_or(1.0, |s| s.opacity);
        let bar_a = (255.0 * bar_opacity).round().clamp(0.0, 255.0) as u8;
        let val_a = (255.0 * value_opacity).round().clamp(0.0, 255.0) as u8;
        let bar_rect = rect;
        let bar_radii = bar_style
            .filter(|s| style_has_background(s))
            .map(|s| pseudo_radii(s, bar_rect, z))
            .unwrap_or([0.0; 4]);
        if let Some(bs) = bar_style.filter(|s| style_has_background(s)) {
            crate::paint_and_hit::paint_box_background(
                painter,
                params,
                bar_rect,
                bar_radii,
                bar_opacity,
                bs,
            );
        } else {
            painter.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                [0.0; 4],
                [128, 128, 128, bar_a],
            );
        }
        let (fill_x, fill_w) = if indeterminate {
            let seg_w = rect.width * 0.2;
            let offset = progress_indeterminate_offset(rect.width, params.animation_time_ms);
            let x = if rtl {
                rect.x + rect.width - offset - seg_w
            } else {
                rect.x + offset
            };
            (x, seg_w)
        } else {
            let fw =
                rect.width * (el.progress_value() / el.progress_max()).clamp(0.0, 1.0) as f32;
            let x = if rtl { rect.right() - fw } else { rect.x };
            (x, fw)
        };
        if fill_w > 0.0 && !value_hidden {
            let fill_rect = Rect {
                x: fill_x,
                y: rect.y,
                width: fill_w,
                height: rect.height,
            };
            let value_radii = value_style
                .filter(|s| style_has_background(s))
                .map(|s| pseudo_radii(s, fill_rect, z))
                .unwrap_or([0.0; 4]);
            painter.push_rounded_clip(rect.x, rect.y, rect.width, rect.height, bar_radii);
            if let Some(vs) = value_style.filter(|s| style_has_background(s)) {
                crate::paint_and_hit::paint_box_background(
                    painter,
                    params,
                    fill_rect,
                    value_radii,
                    value_opacity,
                    vs,
                );
            } else {
                painter.fill_rounded_rect(
                    fill_rect.x,
                    fill_rect.y,
                    fill_rect.width,
                    fill_rect.height,
                    [0.0; 4],
                    [0, 128, 0, val_a],
                );
            }
            painter.pop_clip();
            if let Some(vs) = value_style {
                paint_pseudo_border(
                    painter,
                    vs,
                    fill_rect,
                    value_radii,
                    value_opacity,
                    z,
                );
            }
        }
        if let Some(bs) = bar_style {
            let radii = pseudo_radii(bs, bar_rect, z);
            paint_pseudo_border(
                painter,
                bs,
                bar_rect,
                radii,
                bar_opacity,
                z,
            );
        }
        return;
    }

    let dark = style.dark_color_scheme;
    let (bar_y, bar_h, radii) = bar_geometry(rect);
    let track = if dark {
        [59, 59, 59, a]
    } else {
        [239, 239, 239, a]
    };
    let fill = style
        .accent_color
        .map(|c| c.with_opacity(opacity).to_rgba_array())
        .unwrap_or_else(|| {
            if dark {
                [153, 200, 255, a]
            } else {
                [0, 117, 255, a]
            }
        });
    painter.fill_rounded_rect(rect.x, bar_y, rect.width, bar_h, radii, track);
    let bw = z.min(bar_h * 0.5);
    let inner_x = rect.x + bw;
    let inner_w = (rect.width - 2.0 * bw).max(0.0);
    let inner_y = bar_y + bw;
    let inner_h = (bar_h - 2.0 * bw).max(0.0);
    if indeterminate && inner_w > 0.0 && inner_h > 0.0 {
        let seg_w = inner_w * 0.2;
        let offset = progress_indeterminate_offset(inner_w, params.animation_time_ms);
        let seg_x = if rtl {
            inner_x + inner_w - offset - seg_w
        } else {
            inner_x + offset
        };
        if seg_w > 0.0 {
            let r = [inner_h * 0.5; 4];
            painter.fill_rounded_rect(seg_x, inner_y, seg_w, inner_h, r, fill);
        }
    } else if !indeterminate {
        let frac = (el.progress_value() / el.progress_max()).clamp(0.0, 1.0) as f32;
        let fill_w = rect.width * frac;
        if fill_w > 0.0 {
            let fill_x = if rtl { rect.right() - fill_w } else { rect.x };
            painter.push_rounded_clip(rect.x, bar_y, rect.width, bar_h, radii);
            painter.fill_rect(fill_x, bar_y, fill_w, bar_h, fill);
            painter.pop_clip();
        }
    }
    let border = if dark {
        [133, 133, 133, a]
    } else {
        [
            118,
            118,
            118,
            (128.0 * opacity).round().clamp(0.0, 255.0) as u8,
        ]
    };
    painter.stroke_rounded_border(
        rect.x,
        bar_y,
        rect.width,
        bar_h,
        radii,
        [bw; 4],
        [border; 4],
    );
}

/// Paints the native `<meter>` pill measured in Chrome 159: the `appearance:
/// none`/author-styled fallback (half-height square gradient bars) and author
/// `::-webkit-meter-*` styling that Chrome applies even with `appearance: auto`.
pub(crate) fn paint_meter(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    _id: NodeId,
    node: &LayoutNode,
    el: &ElementData,
    rect: Rect,
    opacity: f32,
) {
    let z = params.zoom.max(0.1);
    if rect.width <= 0.5 || rect.height <= 0.5 {
        return;
    }
    let style = &node.style;
    let fallback = control_author_styled(style);
    let dark = style.dark_color_scheme;
    let rtl = style.direction_rtl;
    let spec = el.meter_spec();
    let quality = spec.quality();
    let pseudo = style.meter_webkit.as_deref();
    let bar_entry = pseudo.and_then(|p| p.bar.as_deref());
    if bar_entry.is_some_and(pseudo_hidden) {
        // Chrome hides the whole meter when `::-webkit-meter-bar` is hidden.
        return;
    }
    let bar_style = bar_entry;
    let (value_style, value_hidden) = match pseudo.and_then(|p| {
        use ferrum_html::MeterQuality::{EvenLessGood, Optimum};
        match quality {
            Optimum => p.optimum_value.as_deref(),
            EvenLessGood => p.even_less_good_value.as_deref(),
            _ => p.suboptimum_value.as_deref(),
        }
    }) {
        Some(s) if pseudo_hidden(s) => (None, true),
        Some(s) => (Some(s), false),
        None => (None, false),
    };
    let bar_opacity = opacity * bar_style.map_or(1.0, |s| s.opacity);
    let value_opacity = bar_opacity * value_style.map_or(1.0, |s| s.opacity);
    let bar_a = (255.0 * bar_opacity).round().clamp(0.0, 255.0) as u8;
    let val_a = (255.0 * value_opacity).round().clamp(0.0, 255.0) as u8;
    let (bar_y, bar_h, radii) = bar_geometry(rect);
    let bar_rect = Rect {
        x: rect.x,
        y: bar_y,
        width: rect.width,
        height: bar_h,
    };
    let fill_w = rect.width * spec.fraction();
    let fill_x = if rtl { rect.right() - fill_w } else { rect.x };
    let fill_rect = Rect {
        x: fill_x,
        y: bar_y,
        width: fill_w,
        height: bar_h,
    };

    if fallback {
        let square = [0.0; 4];
        let bar_radii = bar_style
            .filter(|s| style_has_background(s))
            .map(|s| pseudo_radii(s, bar_rect, z))
            .unwrap_or(square);
        if let Some(bs) = bar_style.filter(|s| style_has_background(s)) {
            crate::paint_and_hit::paint_box_background(
                painter,
                params,
                bar_rect,
                bar_radii,
                bar_opacity,
                bs,
            );
        } else {
            fill_fallback_gradient(painter, bar_rect, square, bar_a, |t| {
                sample_stops(&FALLBACK_METER_TRACK, t)
            });
        }
        if fill_w > 0.0 && !value_hidden {
            let value_radii = value_style
                .filter(|s| style_has_background(s))
                .map(|s| pseudo_radii(s, fill_rect, z))
                .unwrap_or(square);
            painter.push_rounded_clip(rect.x, bar_y, rect.width, bar_h, bar_radii);
            if let Some(vs) = value_style.filter(|s| style_has_background(s)) {
                crate::paint_and_hit::paint_box_background(
                    painter,
                    params,
                    fill_rect,
                    value_radii,
                    value_opacity,
                    vs,
                );
            } else {
                fill_fallback_gradient(painter, fill_rect, square, val_a, |t| {
                    meter_fallback_fill(quality, t)
                });
            }
            painter.pop_clip();
            if let Some(vs) = value_style {
                paint_pseudo_border(
                    painter,
                    vs,
                    fill_rect,
                    value_radii,
                    value_opacity,
                    z,
                );
            }
        }
        if let Some(bs) = bar_style {
            let radii = pseudo_radii(bs, bar_rect, z);
            paint_pseudo_border(
                painter,
                bs,
                bar_rect,
                radii,
                bar_opacity,
                z,
            );
        }
        return;
    }

    let native_track = if dark {
        [59, 59, 59, bar_a]
    } else {
        [239, 239, 239, bar_a]
    };
    let native_fill = match quality {
        ferrum_html::MeterQuality::Optimum => {
            if dark { [116, 179, 116, val_a] } else { [16, 124, 16, val_a] }
        }
        ferrum_html::MeterQuality::EvenLessGood => {
            if dark { [233, 143, 109, val_a] } else { [216, 59, 1, val_a] }
        }
        _ => {
            if dark { [242, 200, 18, val_a] } else { [255, 185, 0, val_a] }
        }
    };
    let bar_bg_authored = bar_style.is_some_and(style_has_background);
    if let Some(bs) = bar_style.filter(|s| style_has_background(s)) {
        let r = if bs.has_border_radius() {
            pseudo_radii(bs, bar_rect, z)
        } else {
            radii
        };
        crate::paint_and_hit::paint_box_background(
            painter,
            params,
            bar_rect,
            r,
            bar_opacity,
            bs,
        );
    } else {
        painter.fill_rounded_rect(rect.x, bar_y, rect.width, bar_h, radii, native_track);
    }
    if fill_w > 0.0 && !value_hidden {
        painter.push_rounded_clip(rect.x, bar_y, rect.width, bar_h, radii);
        if let Some(vs) = value_style.filter(|s| style_has_background(s)) {
            crate::paint_and_hit::paint_box_background(
                painter,
                params,
                fill_rect,
                [0.0; 4],
                value_opacity,
                vs,
            );
        } else {
            painter.fill_rect(fill_rect.x, bar_y, fill_w, bar_h, native_fill);
        }
        painter.pop_clip();
        if let Some(vs) = value_style {
            paint_pseudo_border(
                painter,
                vs,
                fill_rect,
                [0.0; 4],
                value_opacity,
                z,
            );
        }
    }
    let mut author_border = false;
    if let Some(bs) = bar_style {
        let r = if bs.has_border_radius() {
            pseudo_radii(bs, bar_rect, z)
        } else {
            radii
        };
        if bs.border_top_width > 0.0
            || bs.border_right_width > 0.0
            || bs.border_bottom_width > 0.0
            || bs.border_left_width > 0.0
        {
            paint_pseudo_border(painter, bs, bar_rect, r, bar_opacity, z);
            author_border = true;
        }
    }
    if !bar_bg_authored && !author_border {
        let border = if dark {
            [133, 133, 133, bar_a]
        } else {
            [203, 203, 203, bar_a]
        };
        let bw = z.min(bar_h * 0.5);
        painter.stroke_rounded_border(
            rect.x,
            bar_y,
            rect.width,
            bar_h,
            radii,
            [bw; 4],
            [border; 4],
        );
    }
}

/// Maps a screen coordinate `(screen_x, screen_y)` onto the slider's unclamped
/// normalized fraction and reports whether the point landed inside the current
/// painted thumb (using the exact track/thumb geometry painted by `paint_range`).
#[allow(clippy::too_many_arguments)]
pub fn range_hit_at_point(
    tree: &LayoutTree,
    id: NodeId,
    el: &ElementData,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll: Option<&dyn crate::ElementScroll>,
) -> Option<(f32, bool)> {
    let scale = zoom.max(0.1);
    let (content, world, rtl) =
        tree.node_control_placement(id, scroll_x / scale, scroll_y / scale, elem_scroll)?;
    let vx = (screen_x - viewport_rect.x) / scale;
    let vy = (screen_y - viewport_rect.y) / scale;
    let (lx, ly) = if world == ferrum_css::matrix::Affine::IDENTITY {
        (vx, vy)
    } else {
        world.inverse()?.point(vx, vy)
    };
    let vertical = range_is_vertical(el, content.width, content.height);
    let minor = if vertical { content.width } else { content.height };
    let major = if vertical { content.height } else { content.width };
    let thumb_d = range_thumb_diameter(minor, major, 1.0);
    let thumb_r = thumb_d * 0.5;
    let travel = (major - thumb_d).max(1e-3);
    let spec = el.range_spec();
    let cur_frac = spec.fraction(el.range_value());
    let (thumb_cx, thumb_cy, raw_frac) = if vertical {
        let cx = content.x + content.width * 0.5;
        let cy = content.bottom() - thumb_r - cur_frac * travel;
        let f = (content.bottom() - thumb_r - ly) / travel;
        (cx, cy, f)
    } else {
        let vfrac = if rtl { 1.0 - cur_frac } else { cur_frac };
        let cx = content.x + thumb_r + vfrac * travel;
        let cy = content.y + content.height * 0.5;
        let raw = (lx - (content.x + thumb_r)) / travel;
        let f = if rtl { 1.0 - raw } else { raw };
        (cx, cy, f)
    };
    let on_thumb = (lx - thumb_cx).hypot(ly - thumb_cy) <= thumb_r + 1.5;
    Some((raw_frac, on_thumb))
}

/// Maps a screen coordinate `(screen_x, screen_y)` onto a normalized `[0.0, 1.0]`
/// slider fraction using the exact track/thumb geometry painted by `paint_range`.
#[allow(clippy::too_many_arguments)]
pub fn range_fraction_at_point(
    tree: &LayoutTree,
    id: NodeId,
    el: &ElementData,
    viewport_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll: Option<&dyn crate::ElementScroll>,
) -> Option<f32> {
    range_hit_at_point(
        tree,
        id,
        el,
        viewport_rect,
        screen_x,
        screen_y,
        scroll_x,
        scroll_y,
        zoom,
        elem_scroll,
    )
    .map(|(f, _)| f.clamp(0.0, 1.0))
}

/// One row in an open `<select>` dropdown popup (`option_node == None` for `<optgroup>` headers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectPopupEntry {
    pub option_node: Option<NodeId>,
    pub label: String,
    pub disabled: bool,
    pub selected: bool,
    pub indented: bool,
}

/// Interactive overlay popup menu for a `<select>` element.
#[derive(Debug, Clone)]
pub struct SelectPopup {
    pub select_node: NodeId,
    pub items: Vec<SelectPopupEntry>,
    pub highlighted: Option<usize>,
    pub scroll_offset: usize,
    pub dark_mode: bool,
    pub font_size: f32,
    pub font_family: String,
    pub accent_color: Option<[u8; 4]>,
}

/// Resolved screen-pixel geometry for an open `<select>` popup menu.
#[derive(Debug, Clone, Copy)]
pub struct SelectPopupGeometry {
    pub popup_rect: Rect,
    pub row_height: f32,
    pub pad_y: f32,
    pub visible_count: usize,
    pub scroll_offset: usize,
}

fn option_label(doc: &ferrum_html::Document, opt_id: NodeId, el: &ElementData) -> String {
    if let Some(lbl) = el.get_attr("label").map(str::trim).filter(|s| !s.is_empty()) {
        return lbl.to_owned();
    }
    doc.text_content(opt_id)
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn option_is_disabled(doc: &ferrum_html::Document, opt_id: NodeId) -> bool {
    if doc.as_element(opt_id).is_some_and(|e| e.disabled) {
        return true;
    }
    for anc in doc.ancestors(opt_id) {
        if let Some(e) = doc.as_element(anc) {
            if e.tag_name == "optgroup" && e.disabled {
                return true;
            }
            if e.tag_name == "select" {
                break;
            }
        }
    }
    false
}

fn option_is_hidden(
    doc: &ferrum_html::Document,
    styles: &std::collections::HashMap<NodeId, ferrum_css::ComputedStyle>,
    select_id: NodeId,
    opt_id: NodeId,
    opt_el: &ElementData,
) -> bool {
    if option_or_group_hidden(opt_el, styles.get(&opt_id)) {
        return true;
    }
    for anc in doc.ancestors(opt_id) {
        if anc == select_id {
            break;
        }
        if let Some(anc_el) = doc.as_element(anc)
            && anc_el.tag_name == "optgroup"
            && option_or_group_hidden(anc_el, styles.get(&anc))
        {
            return true;
        }
    }
    false
}

/// Computes the intrinsic text width of a closed `<select>` as the widest
/// visible `<option>` label (plus any explicitly selected option, even if hidden).
pub(crate) fn select_intrinsic_label_width(
    doc: &ferrum_html::Document,
    styles: &std::collections::HashMap<NodeId, ferrum_css::ComputedStyle>,
    fonts: &mut FontSystem,
    select_id: NodeId,
    el: &ElementData,
    style: &ferrum_css::ComputedStyle,
) -> f32 {
    let mut max_w = 0.0f32;
    let mut any_option = false;
    for desc in doc.descendants(select_id) {
        if let Some(opt_el) = doc.as_element(desc)
            && opt_el.tag_name == "option"
        {
            if !opt_el.selected && option_is_hidden(doc, styles, select_id, desc, opt_el) {
                continue;
            }
            any_option = true;
            let label = option_label(doc, desc, opt_el);
            if !label.is_empty() {
                max_w = max_w.max(fonts.measure_style(&label, style));
            }
        }
    }
    if !any_option {
        let fallback = select_display_label(doc, styles, select_id, el);
        if !fallback.is_empty() {
            max_w = fonts.measure_style(&fallback, style);
        }
    }
    max_w
}

/// Returns the label of the currently selected visible `<option>` for a closed `<select>`.
pub(crate) fn select_display_label(
    doc: &ferrum_html::Document,
    styles: &std::collections::HashMap<NodeId, ferrum_css::ComputedStyle>,
    select_id: NodeId,
    el: &ElementData,
) -> String {
    let mut selected_label: Option<String> = None;
    let mut first_enabled_label: Option<String> = None;
    for desc in doc.descendants(select_id) {
        if let Some(opt_el) = doc.as_element(desc)
            && opt_el.tag_name == "option"
        {
            let label = option_label(doc, desc, opt_el);
            // Preserve the explicitly selected option's label even if hidden from the popup
            // (e.g. `<option hidden selected value="ph">Choose...</option>`).
            if opt_el.selected {
                selected_label = Some(label.clone());
            }
            if first_enabled_label.is_none()
                && !option_is_hidden(doc, styles, select_id, desc, opt_el)
                && !option_is_disabled(doc, desc)
            {
                first_enabled_label = Some(label);
            }
        }
    }
    if let Some(lbl) = selected_label {
        return lbl;
    }
    if !el.dirty_value
        && let Some(lbl) = first_enabled_label
    {
        return lbl;
    }
    if !el.input_value.is_empty() {
        return el.input_value.clone();
    }
    String::new()
}

fn option_or_group_hidden(
    el: &ElementData,
    style: Option<&ferrum_css::ComputedStyle>,
) -> bool {
    if let Some(st) = style {
        st.display == ferrum_css::Display::None
    } else {
        el.get_attr("hidden").is_some()
    }
}

impl SelectPopup {
    /// Builds a dropdown popup from the live DOM subtree of `select_node`.
    pub fn from_dom(
        doc: &ferrum_html::Document,
        select_node: NodeId,
        styles: &std::collections::HashMap<NodeId, ferrum_css::ComputedStyle>,
        dark_mode: bool,
    ) -> Option<Self> {
        let sel_el = doc.as_element(select_node)?;
        if sel_el.tag_name != "select" || sel_el.disabled {
            return None;
        }
        if sel_el.get_attr("multiple").is_some()
            || sel_el
                .get_attr("size")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .is_some_and(|n| n > 1)
        {
            return None;
        }

        // Determine currently selected option matching HTML / `forms::selected`.
        let mut selected_opt: Option<NodeId> = None;
        let mut first_enabled: Option<NodeId> = None;
        for desc in doc.descendants(select_node) {
            if let Some(opt_el) = doc.as_element(desc)
                && opt_el.tag_name == "option"
            {
                if first_enabled.is_none() && !option_is_disabled(doc, desc) {
                    first_enabled = Some(desc);
                }
                if opt_el.selected {
                    selected_opt = Some(desc);
                }
            }
        }
        if selected_opt.is_none() && !sel_el.dirty_value {
            selected_opt = first_enabled;
        }

        let mut items = Vec::new();
        for child_id in doc.element_children(select_node) {
            let Some(child_el) = doc.as_element(child_id) else {
                continue;
            };
            if option_or_group_hidden(child_el, styles.get(&child_id)) {
                continue;
            }
            match child_el.tag_name.as_str() {
                "option" => {
                    let label = option_label(doc, child_id, child_el);
                    items.push(SelectPopupEntry {
                        option_node: Some(child_id),
                        label,
                        disabled: child_el.disabled,
                        selected: selected_opt == Some(child_id),
                        indented: false,
                    });
                }
                "optgroup" => {
                    let group_disabled = child_el.disabled;
                    let group_label = child_el
                        .get_attr("label")
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    items.push(SelectPopupEntry {
                        option_node: None,
                        label: group_label,
                        disabled: true,
                        selected: false,
                        indented: false,
                    });
                    for opt_id in doc.element_children(child_id) {
                        if let Some(opt_el) = doc.as_element(opt_id)
                            && opt_el.tag_name == "option"
                            && !option_or_group_hidden(opt_el, styles.get(&opt_id))
                        {
                            let label = option_label(doc, opt_id, opt_el);
                            items.push(SelectPopupEntry {
                                option_node: Some(opt_id),
                                label,
                                disabled: group_disabled || opt_el.disabled,
                                selected: selected_opt == Some(opt_id),
                                indented: true,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        if items.is_empty() {
            return None;
        }

        let highlighted = items
            .iter()
            .position(|it| it.selected && it.option_node.is_some() && !it.disabled)
            .or_else(|| {
                items
                    .iter()
                    .position(|it| it.option_node.is_some() && !it.disabled)
            });

        let (font_size, font_family, accent_color, is_dark) =
            if let Some(st) = styles.get(&select_node) {
            (
                st.font_size.clamp(11.0, 28.0),
                st.font_family.clone(),
                st.accent_color.map(|c| c.to_rgba_array()),
                st.dark_color_scheme || dark_mode,
            )
        } else {
            (14.0, String::from("Segoe UI, Arial, sans-serif"), None, dark_mode)
        };

        let mut popup = Self {
            select_node,
            items,
            highlighted,
            scroll_offset: 0,
            dark_mode: is_dark,
            font_size,
            font_family,
            accent_color,
        };
        popup.ensure_highlighted_visible(10);
        Some(popup)
    }

    pub fn highlighted_option(&self) -> Option<NodeId> {
        let idx = self.highlighted?;
        let item = self.items.get(idx)?;
        if item.disabled {
            None
        } else {
            item.option_node
        }
    }

    pub fn move_highlight(&mut self, delta: isize, max_visible: usize) -> bool {
        let enabled: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| (it.option_node.is_some() && !it.disabled).then_some(i))
            .collect();
        if enabled.is_empty() {
            return false;
        }
        let next = match self.highlighted.and_then(|cur| enabled.iter().position(|&i| i == cur)) {
            Some(pos) => {
                let target = (pos as isize + delta).clamp(0, enabled.len() as isize - 1) as usize;
                enabled[target]
            }
            None => {
                if delta < 0 {
                    *enabled.last().unwrap()
                } else {
                    enabled[0]
                }
            }
        };
        let prev_hi = self.highlighted;
        let prev_scroll = self.scroll_offset;
        self.highlighted = Some(next);
        self.ensure_highlighted_visible(max_visible);
        self.highlighted != prev_hi || self.scroll_offset != prev_scroll
    }

    pub fn highlight_edge(&mut self, end: bool, max_visible: usize) -> bool {
        let next = if end {
            self.items
                .iter()
                .rposition(|it| it.option_node.is_some() && !it.disabled)
        } else {
            self.items
                .iter()
                .position(|it| it.option_node.is_some() && !it.disabled)
        };
        if let Some(idx) = next {
            let prev_hi = self.highlighted;
            let prev_scroll = self.scroll_offset;
            self.highlighted = Some(idx);
            self.ensure_highlighted_visible(max_visible);
            self.highlighted != prev_hi || self.scroll_offset != prev_scroll
        } else {
            false
        }
    }

    pub fn ensure_highlighted_visible(&mut self, max_visible: usize) {
        let vis = max_visible.max(1);
        let max_off = self.items.len().saturating_sub(vis);
        self.scroll_offset = self.scroll_offset.min(max_off);
        if let Some(hi) = self.highlighted {
            if hi < self.scroll_offset {
                self.scroll_offset = hi;
            } else if hi >= self.scroll_offset + vis {
                self.scroll_offset = hi + 1 - vis;
            }
            self.scroll_offset = self.scroll_offset.min(max_off);
        }
    }

    pub fn scroll_by_rows(&mut self, delta: isize, max_visible: usize) -> bool {
        let vis = max_visible.max(1);
        let max_off = self.items.len().saturating_sub(vis);
        let next = (self.scroll_offset as isize + delta).clamp(0, max_off as isize) as usize;
        if next != self.scroll_offset {
            self.scroll_offset = next;
            true
        } else {
            false
        }
    }
}

/// Computes the screen-pixel geometry of an open `<select>` dropdown popup
/// anchored to an explicit screen-pixel `anchor` rectangle.
pub fn select_popup_geometry_for_anchor(
    anchor: Rect,
    fonts: &mut FontSystem,
    popup: &SelectPopup,
    viewport_rect: Rect,
    zoom: f32,
) -> SelectPopupGeometry {
    let scale = zoom.max(0.1);
    let fs = popup.font_size * scale;
    let row_height = (fs * 1.75).clamp(24.0 * scale, 42.0 * scale);
    let pad_y = 4.0 * scale;
    let avail_below = (viewport_rect.bottom() - anchor.bottom() - 6.0 * scale).max(0.0);
    let avail_above = (anchor.y - viewport_rect.y - 6.0 * scale).max(0.0);
    let max_avail_h = avail_below.max(avail_above).max(row_height + pad_y * 2.0);
    let max_fit_rows = ((max_avail_h - pad_y * 2.0) / row_height).floor().max(1.0) as usize;
    let visible_count = popup.items.len().min(10).min(max_fit_rows).max(1);

    let mut max_text_w = 0.0f32;
    for item in &popup.items {
        let indent = if item.indented { 12.0 * scale } else { 0.0 };
        let weight = if item.option_node.is_none() { 700 } else { 400 };
        let tw = fonts.measure_text(&item.label, &popup.font_family, fs, weight, false, 0.0);
        max_text_w = max_text_w.max(tw + indent);
    }
    let min_w = anchor.width.max(120.0 * scale);
    let max_w = (viewport_rect.width - 8.0 * scale).max(min_w.min(viewport_rect.width));
    let popup_w = (max_text_w + 38.0 * scale).max(min_w).min(max_w);
    let popup_h = visible_count as f32 * row_height + pad_y * 2.0;

    let place_above = avail_below < popup_h && avail_above > avail_below;
    let y = if place_above {
        (anchor.y - 2.0 * scale - popup_h).max(viewport_rect.y + 4.0)
    } else {
        let raw = anchor.bottom() + 2.0 * scale;
        if raw + popup_h > viewport_rect.bottom() - 4.0 {
            (viewport_rect.bottom() - 4.0 - popup_h).max(viewport_rect.y + 4.0)
        } else {
            raw
        }
    };
    let x = anchor
        .x
        .min(viewport_rect.right() - popup_w - 4.0)
        .max(viewport_rect.x + 4.0);
    let max_off = popup.items.len().saturating_sub(visible_count);
    let scroll_offset = popup.scroll_offset.min(max_off);

    SelectPopupGeometry {
        popup_rect: Rect {
            x,
            y,
            width: popup_w,
            height: popup_h,
        },
        row_height,
        pad_y,
        visible_count,
        scroll_offset,
    }
}

/// Computes the screen-pixel geometry of an open `<select>` dropdown popup.
#[allow(clippy::too_many_arguments)]
pub fn select_popup_geometry(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    popup: &SelectPopup,
    viewport_rect: Rect,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    elem_scroll: Option<&dyn crate::ElementScroll>,
) -> Option<SelectPopupGeometry> {
    let scale = zoom.max(0.1);
    let anchor_css = tree.node_border_box_in_viewport(
        popup.select_node,
        scroll_x / scale,
        scroll_y / scale,
        elem_scroll,
    )?;
    let anchor = Rect {
        x: viewport_rect.x + anchor_css.x * scale,
        y: viewport_rect.y + anchor_css.y * scale,
        width: anchor_css.width * scale,
        height: anchor_css.height * scale,
    };
    Some(select_popup_geometry_for_anchor(
        anchor,
        fonts,
        popup,
        viewport_rect,
        zoom,
    ))
}

/// Returns the item index inside `popup.items` under `(screen_x, screen_y)`, if inside the popup.
pub fn select_popup_hit_item(
    geom: &SelectPopupGeometry,
    popup: &SelectPopup,
    screen_x: f32,
    screen_y: f32,
) -> Option<usize> {
    if !geom.popup_rect.contains(screen_x, screen_y) {
        return None;
    }
    let rel_y = screen_y - geom.popup_rect.y - geom.pad_y;
    if rel_y < 0.0 {
        return None;
    }
    let row = (rel_y / geom.row_height).floor() as usize;
    if row >= geom.visible_count {
        return None;
    }
    let idx = geom.scroll_offset + row;
    (idx < popup.items.len()).then_some(idx)
}

/// Paints the open `<select>` dropdown popup menu on top of the webpage.
pub fn paint_select_popup(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    popup: &SelectPopup,
    geom: &SelectPopupGeometry,
    viewport_rect: Rect,
    zoom: f32,
) {
    let z = zoom.max(0.1);
    let r = geom.popup_rect;
    let corner = [6.0 * z; 4];

    painter.push_clip(
        viewport_rect.x,
        viewport_rect.y,
        viewport_rect.width,
        viewport_rect.height,
    );

    // Subtle elevation shadow
    painter.fill_rounded_rect(
        r.x + 2.0 * z,
        r.y + 4.0 * z,
        r.width,
        r.height,
        corner,
        [0, 0, 0, if popup.dark_mode { 95 } else { 42 }],
    );

    let bg = if popup.dark_mode {
        [30, 33, 42, 255]
    } else {
        [255, 255, 255, 255]
    };
    let border = if popup.dark_mode {
        [71, 85, 105, 255]
    } else {
        [203, 213, 225, 255]
    };
    let fg = if popup.dark_mode {
        [241, 245, 249, 255]
    } else {
        [24, 24, 27, 255]
    };
    let muted = if popup.dark_mode {
        [148, 163, 184, 255]
    } else {
        [100, 116, 139, 255]
    };
    let accent = popup.accent_color.unwrap_or(if popup.dark_mode {
        [59, 130, 246, 255]
    } else {
        [37, 99, 235, 255]
    });
    let selected_tint = if popup.dark_mode {
        [51, 65, 85, 255]
    } else {
        [239, 246, 255, 255]
    };

    painter.fill_rounded_rect(r.x, r.y, r.width, r.height, corner, bg);
    painter.stroke_rounded_border(r.x, r.y, r.width, r.height, corner, [1.0 * z; 4], [border; 4]);

    let fs = popup.font_size * z;
    let (asc, desc) = fonts.font_vertical_metrics(&popup.font_family, fs, 400, false);
    let glyph_h = (asc - desc).max(fs);
    let scrollable = popup.items.len() > geom.visible_count;
    let right_pad = if scrollable { 10.0 * z } else { 4.0 * z };

    painter.push_clip(r.x + 1.0, r.y + 1.0, (r.width - 2.0).max(0.0), (r.height - 2.0).max(0.0));
    for row in 0..geom.visible_count {
        let idx = geom.scroll_offset + row;
        let Some(item) = popup.items.get(idx) else {
            break;
        };
        let row_y = r.y + geom.pad_y + row as f32 * geom.row_height;
        let is_highlighted = popup.highlighted == Some(idx) && !item.disabled && item.option_node.is_some();

        if is_highlighted {
            painter.fill_rounded_rect(
                r.x + 4.0 * z,
                row_y + 1.0 * z,
                (r.width - 4.0 * z - right_pad).max(0.0),
                (geom.row_height - 2.0 * z).max(1.0),
                [4.0 * z; 4],
                accent,
            );
        } else if item.selected && item.option_node.is_some() {
            painter.fill_rounded_rect(
                r.x + 4.0 * z,
                row_y + 1.0 * z,
                (r.width - 4.0 * z - right_pad).max(0.0),
                (geom.row_height - 2.0 * z).max(1.0),
                [4.0 * z; 4],
                selected_tint,
            );
        }

        let is_group = item.option_node.is_none();
        let weight = if is_group { 700 } else { 400 };
        let text_col = if is_highlighted {
            [255, 255, 255, 255]
        } else if item.disabled || is_group {
            muted
        } else {
            fg
        };
        let check_w = 18.0 * z;
        let indent = if item.indented { 12.0 * z } else { 0.0 };
        let text_x = if is_group {
            r.x + 10.0 * z
        } else {
            r.x + 6.0 * z + check_w + indent
        };
        if item.selected && item.option_node.is_some() {
            let icon_sz = 12.0 * z;
            painter.stroke_svg_icon(
                "M 5 12 L 10 17 L 19 7",
                r.x + 8.0 * z,
                row_y + (geom.row_height - icon_sz) * 0.5,
                icon_sz,
                24.0,
                1.8 * z,
                if is_highlighted { [255, 255, 255, 255] } else { accent },
            );
        }
        let baseline = row_y + (geom.row_height - glyph_h) * 0.5 + asc;
        painter.draw_text(
            fonts,
            text_x,
            baseline,
            &item.label,
            &popup.font_family,
            fs,
            weight,
            false,
            0.0,
            text_col,
        );
    }

    if scrollable {
        let track_h = (r.height - geom.pad_y * 2.0).max(8.0);
        let ratio = geom.visible_count as f32 / popup.items.len() as f32;
        let thumb_h = (track_h * ratio).clamp(18.0 * z, track_h);
        let max_off = popup.items.len().saturating_sub(geom.visible_count).max(1) as f32;
        let thumb_y = r.y + geom.pad_y + (geom.scroll_offset as f32 / max_off) * (track_h - thumb_h);
        painter.fill_rounded_rect(
            r.right() - 6.0 * z,
            thumb_y,
            4.0 * z,
            thumb_h,
            [2.0 * z; 4],
            [148, 163, 184, 170],
        );
    }

    painter.pop_clip();
    painter.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::{progress_indeterminate_offset, select_display_label};
    use ferrum_css::{InteractionState, MediaViewport, compute_styles};
    use ferrum_html::parse_html;

    #[test]
    fn select_display_label_preserves_selected_hidden_option_and_skips_unselected_hidden_fallback() {
        let doc = parse_html(
            r#"<!doctype html>
            <select id="s1"><option hidden selected value="ph">Choose...</option><option value="a">A</option></select>
            <select id="s2"><option style="display:none" value="h">Hidden</option><option value="v">Visible</option></select>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 800.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let s1 = doc.get_element_by_id("s1").unwrap();
        let s2 = doc.get_element_by_id("s2").unwrap();
        assert_eq!(
            select_display_label(&doc, &styles, s1, doc.as_element(s1).unwrap()),
            "Choose..."
        );
        assert_eq!(
            select_display_label(&doc, &styles, s2, doc.as_element(s2).unwrap()),
            "Visible"
        );
    }

    #[test]
    fn indeterminate_progress_offset_ping_pongs_inside_the_track() {
        // Chrome 159 frames (probe_extra.out.txt) show a 20%-wide segment
        // gliding between the pill edges instead of wrapping past them.
        assert_eq!(progress_indeterminate_offset(200.0, 0.0), 0.0);
        assert!((progress_indeterminate_offset(200.0, 500.0) - 80.0).abs() < 0.01);
        assert!((progress_indeterminate_offset(200.0, 1000.0) - 160.0).abs() < 0.01);
        assert!((progress_indeterminate_offset(200.0, 1500.0) - 80.0).abs() < 0.01);
        assert!(progress_indeterminate_offset(200.0, 2000.0).abs() < 0.01);
    }
}
