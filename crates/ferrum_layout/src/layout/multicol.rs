//! Line fragmentation for multi-column inline formatting contexts.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Columns {
    pub width: f32,
    pub step: f32,
    pub count: usize,
    pub rtl: bool,
    limit: Option<f32>,
    sequential: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Fragment {
    pub x: f32,
    pub y: f32,
    pub column: usize,
}

impl Columns {
    pub fn new(parent: &LayoutNode, space: f32, height: f32) -> Option<Self> {
        let style = &parent.style;
        let rule = style.multicol;
        if rule.count == 0 && rule.width.is_none()
            || !matches!(
                style.display,
                Display::Block
                    | Display::FlowRoot
                    | Display::InlineBlock
                    | Display::ListItem
                    | Display::FlowRootListItem
            )
            || space <= 0.
            || !space.is_finite()
        {
            return None;
        }
        let gap = if rule.explicit_gap { style.column_gap } else { style.font_size };
        let mut count = usize::from(rule.count);
        if let Some(width) = rule.width {
            let fit = (((space + gap) / (width + gap)).floor() as usize).clamp(1, 1000);
            count = if count == 0 { fit } else { count.min(fit) };
        }
        if count < 2 {
            return None;
        }
        let width = ((space + gap) / count as f32 - gap).max(0.);
        let limit = apply_explicit_height_constraints(
            style, height, &parent.dims.padding, &parent.dims.border, f32::INFINITY,
        );
        Some(Self {
            width,
            step: width + gap,
            count,
            rtl: style.direction_rtl,
            limit: limit.is_finite().then_some(limit.max(1.)),
            sequential: rule.fill_auto,
        })
    }

    /// Vertical writing-mode multi-column fragmentation: `width` is the
    /// column's inline length (physical height), `limit` is the explicit
    /// block-size cap (physical width), and `rtl` flips column order when
    /// the inline axis runs bottom-to-top.
    pub fn new_vertical(parent: &LayoutNode, inline_space: f32, block_space: f32) -> Option<Self> {
        let style = &parent.style;
        let rule = style.multicol;
        if rule.count == 0 && rule.width.is_none()
            || !matches!(
                style.display,
                Display::Block
                    | Display::FlowRoot
                    | Display::InlineBlock
                    | Display::ListItem
                    | Display::FlowRootListItem
            )
            || inline_space <= 0.
            || !inline_space.is_finite()
        {
            return None;
        }
        let gap = if rule.explicit_gap {
            style.column_gap
        } else {
            style.font_size
        };
        let mut count = usize::from(rule.count);
        if let Some(col_len) = rule.width {
            let fit = (((inline_space + gap) / (col_len + gap)).floor() as usize).clamp(1, 1000);
            count = if count == 0 { fit } else { count.min(fit) };
        }
        if count < 2 {
            return None;
        }
        let width = ((inline_space + gap) / count as f32 - gap).max(0.);
        let limit = if !style.width.is_auto() && block_space.is_finite() && block_space > 0. {
            Some(block_space.max(1.))
        } else {
            None
        };
        let inline_rtl = style.direction_rtl
            ^ matches!(style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
        Some(Self {
            width,
            step: width + gap,
            count,
            rtl: inline_rtl,
            limit,
            sequential: rule.fill_auto,
        })
    }

    pub fn left(&self, column: usize) -> f32 {
        if self.rtl {
            (self.count as f32 - 1. - column as f32) * self.step
        } else {
            column as f32 * self.step
        }
    }

    pub fn distribute(self, heights: &[f32]) -> (Vec<Fragment>, f32) {
        let mut high = heights.iter().sum::<f32>();
        let mut low = heights.iter().copied().fold(0., f32::max);
        if !self.sequential || self.limit.is_none() {
            // Find the shortest column height for which complete lines
            // fit in the available columns, including unequal line boxes.
            low = low.max(high / self.count as f32);
            for _ in 0..24 {
                if high - low < 0.001 { break; }
                let middle = (high + low) * 0.5;
                let mut used = 0.;
                let mut count = 1;
                for &h in heights {
                    if used > 0. && used + h > middle + 0.001 {
                        count += 1;
                        used = 0.;
                    }
                    used += h;
                }
                if count > self.count { low = middle; } else { high = middle; }
            }
        }
        let cap = self.limit.map_or(high, |limit| limit.min(high));
        let mut out = Vec::with_capacity(heights.len());
        let (mut index, mut y, mut height) = (0, 0., 0_f32);
        for &h in heights {
            if y > 0. && y + h > cap + 0.001 {
                y = 0.;
                index += 1;
            }
            out.push(Fragment { x: self.left(index), y, column: index });
            y += h;
            height = height.max(y);
        }
        (out, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balances_unequal_lines_and_limits_sequential_columns() {
        let mut columns = Columns {
            count: 2, width: 100., step: 120., rtl: false, limit: None, sequential: false,
        };
        let (lines, height) = columns.distribute(&[15., 15., 40., 10.]);
        assert_eq!(height, 50.);
        assert_eq!((lines[1].x, lines[1].y), (0., 15.));
        assert_eq!((lines[2].x, lines[2].y), (120., 0.));
        columns.rtl = true;
        columns.limit = Some(30.);
        columns.sequential = true;
        let (lines, _) = columns.distribute(&[10.; 7]);
        assert_eq!(lines[0].x, 120.);
        assert_eq!((lines[3].x, lines[3].y), (0., 0.));
        assert_eq!((lines[6].x, lines[6].column), (-120., 2));
    }
}
