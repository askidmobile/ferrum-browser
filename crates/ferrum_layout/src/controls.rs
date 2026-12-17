//! Use the same glyph positions for selection, cursor painting and hit testing.
use crate::{LayoutNode, LayoutTree, PaintWebpageParams, Rect};
use ferrum_html::{ElementData, NodeId};
use ferrum_render::{FontSystem, Painter};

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
struct TextLayout {
    lines: Vec<Line>,
    caret_row: usize,
    line_height: f32,
    scroll_x: f32,
    scroll_y: f32,
    ascent: f32,
    height: f32,
}

impl TextLayout {
    fn new(
        fonts: &mut FontSystem,
        node: &LayoutNode,
        el: &ElementData,
        zoom: f32,
        focused: bool,
    ) -> Self {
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
        for raw in el.input_value.split('\n') {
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
            let x = lines[caret_row].x(&el.input_value, caret);
            scroll_x = (x - (width - 2. * zoom).max(1.)).max(0.);
            scroll_y = (caret_row as f32 * line_height - (height - line_height).max(0.)).max(0.);
        }
        Self {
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
    if el.input_value.is_empty()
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
            let c0 = el.input_value[line.start..s].chars().count();
            let c1 = el.input_value[line.start..e].chars().count();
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
        }
        if focused
            && row == metrics.caret_row
            && range.is_empty()
            && params.caret_visible
            && el.can_edit()
        {
            let caret_x = (x + line.x(&el.input_value, el.selection_ends().1))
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
        let raw = &el.input_value[line.start..line.end];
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
