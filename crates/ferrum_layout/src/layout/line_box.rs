//! Line boxes in horizontal writing mode, CSS 2.2 §10.8. A block's
//! zero-width "strut" participates in every line, even next to an image.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Strut {
    pub baseline: f32,
    height: f32,
    text_top: f32,
    text_bottom: f32,
    font_size: f32,
}

impl Strut {
    pub fn new(fonts: &mut FontSystem, style: &ComputedStyle) -> Self {
        let (asc, desc) = fonts.font_vertical_metrics(
            &style.font_family,
            style.font_size,
            style.font_weight,
            style.italic,
        );
        // Descent is signed, leading may be negative.
        Self {
            baseline: asc + (style.line_height - (asc - desc)) * 0.5,
            height: style.line_height,
            text_top: asc,
            text_bottom: -desc,
            font_size: style.font_size,
        }
    }

    pub fn metrics(self) -> Metrics {
        Metrics {
            above: self.baseline,
            below: self.height - self.baseline,
            top: 0.,
            bottom: 0.,
        }
    }

    pub fn position(self, style: &ComputedStyle, natural: f32, height: f32) -> Placement {
        use VerticalAlign as V;
        match &style.vertical_align {
            V::Top => Placement::Top,
            V::Bottom => Placement::Bottom,
            V::TextTop => Placement::Baseline(self.text_top),
            V::TextBottom => Placement::Baseline(height - self.text_bottom),
            // Approximate the x-height when no font-specific value is available.
            V::Middle => Placement::Baseline(height * 0.5 + self.font_size * 0.25),
            V::Baseline => Placement::Baseline(natural),
            V::Offset(v) => Placement::Baseline(natural + v.resolve_or(style.line_height, 0.)),
            V::Super => Placement::Baseline(natural + self.font_size / 3.0 + 1.0),
            V::Sub => Placement::Baseline(natural - (self.font_size / 5.0 + 1.0)),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Placement {
    Top,
    Bottom,
    Baseline(f32),
}

impl Placement {
    pub fn top(self, baseline: f32, line_height: f32, height: f32) -> f32 {
        match self {
            Self::Top => 0.,
            Self::Bottom => line_height - height,
            Self::Baseline(offset) => baseline - offset,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Metrics {
    above: f32,
    below: f32,
    top: f32,
    bottom: f32,
}

impl Metrics {
    pub fn include(&mut self, position: Placement, height: f32) {
        match position {
            Placement::Top => self.top = self.top.max(height),
            Placement::Bottom => self.bottom = self.bottom.max(height),
            Placement::Baseline(offset) => {
                self.above = self.above.max(offset);
                self.below = self.below.max(height - offset);
            }
        }
    }

    pub fn finish(self) -> (f32, f32) {
        // Top- and bottom-aligned subtrees may enlarge only one side.
        let height = (self.above + self.below).max(self.top).max(self.bottom);
        let ascent = if self.bottom > self.top {
            height - self.below
        } else {
            self.above
        };
        (ascent, height)
    }
}

/// Inline blocks export their last in-flow line, unless clipped. Inline tables
/// export the baseline of their first row (ignoring captions), and flex/grid
/// containers export the first baseline of their first line.
pub(super) fn atomic_baseline(item: &LayoutNode) -> f32 {
    let margin = item.dims.margin_box();
    if item.style.display == Display::InlineTable {
        return table_first_baseline_y(item)
            .map_or(margin.height, |y| y - margin.y);
    }
    if matches!(item.style.display, Display::InlineFlex | Display::InlineGrid) {
        return first_baseline_offset(item);
    }
    if !item.style.overflow_hidden {
        if let Some(offset) = item.last_baseline {
            return item.dims.content.y + offset - margin.y;
        }
        if let Some(run) = item.text_runs.last() {
            return run.baseline_y - margin.y;
        }
    }
    margin.height
}
