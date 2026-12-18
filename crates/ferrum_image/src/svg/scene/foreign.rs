//! Static block backgrounds inside foreignObject. This is deliberately a
//! paint-only operation. Image decoding never instantiates a browsing context,
//! runs HTML scripts, navigates a URL, or resolves an external resource.
use super::*;
use ferrum_css::{CssColor, UnitContext, gradient};

impl Scene {
    pub(super) fn foreign(&self, id: usize, state: &SvgStyle, dst: &mut RgbaImage, b: &mut Budget) {
        let e = &self.nodes[id];
        let (vw, vh) = state.viewport;
        let x = e.length("x", vw, 0.);
        let y = e.length("y", vh, 0.);
        let width = e.length("width", vw, 0.);
        let height = e.length("height", vh, 0.);
        if width <= 0. || height <= 0. {
            return;
        }
        let Some(inv) = state.transform.translated(x, y).inverse() else {
            return;
        };
        let mut top = 0.;
        for i in self.children(id) {
            let block = &self.nodes[i];
            if b.commands == 0 || b.source < block.cost || top >= height {
                break;
            }
            b.commands -= 1;
            b.source -= block.cost;
            if block.css.hidden
                || !matches!(
                    block.name.as_str(),
                    "div" | "p" | "section" | "body" | "span" | "article" | "main"
                )
            {
                continue;
            }
            let style = block.css.box_style.as_ref();
            let w = style
                .and_then(|st| st.width.resolve(width))
                .unwrap_or_else(|| block.length("width", width, width));
            let h = style
                .and_then(|st| st.height.resolve(height))
                .unwrap_or_else(|| block.length("height", height, 0.));
            if w <= 0. || h <= 0. || !w.is_finite() || !h.is_finite() {
                continue;
            }
            let bg = block.attr("background");
            let layers = style
                .and_then(|st| st.background_gradient.clone())
                .or_else(|| {
                    let raw = block.attr("background-image").or(bg)?;
                    gradient::parse_layers(raw, CssColor::BLACK, false, UnitContext::default())
                });
            let layers: Vec<_> = layers
                .iter()
                .flat_map(|all| all.iter().rev())
                .map(|g| g.resolve(w, h))
                .collect();
            let rgba = style
                .map(|st| st.background_color.to_rgba_array())
                .or_else(|| parse_svg_paint(block.attr("background-color").or(bg)?, state.color))
                .unwrap_or([0; 4]);
            let opacity = style
                .map(|st| st.opacity)
                .unwrap_or_else(|| block.length("opacity", 1., 1.))
                .clamp(0., 1.);
            let radii = style
                .map(|st| st.resolved_border_radius(w, h))
                .unwrap_or_else(|| [block.length("border-radius", w.min(h), 0.); 4]);
            if !b.spend(dst.width as usize * dst.height as usize * (1 + layers.len())) {
                return;
            }
            for iy in 0..dst.height as i32 {
                for ix in 0..dst.width as i32 {
                    let (u, v) = inv.apply(ix as f32 + 0.5, iy as f32 + 0.5);
                    if u < 0. || u >= w.min(width) || v < top || v >= (top + h).min(height) {
                        continue;
                    }
                    let v = v - top;
                    let corner = match (u > w * 0.5, v > h * 0.5) {
                        (false, false) => 0,
                        (true, false) => 1,
                        (true, true) => 2,
                        (false, true) => 3,
                    };
                    let r = radii[corner].clamp(0., w.min(h) * 0.5);
                    let dx = (r - u.min(w - u)).max(0.);
                    let dy = (r - v.min(h - v)).max(0.);
                    if dx * dx + dy * dy > r * r {
                        continue;
                    }
                    blend_pixel(dst, ix, iy, rgba, opacity);
                    for layer in &layers {
                        blend_pixel(dst, ix, iy, layer.sample(u, v).to_rgba_array(), opacity);
                    }
                }
            }
            top += h;
        }
    }
}
