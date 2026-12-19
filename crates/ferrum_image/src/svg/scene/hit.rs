//! Exact reverse-paint-order vector hit-testing for inline `<svg>` scenes.
use super::*;
use ferrum_css::Display;
use ferrum_html::NodeId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SvgHit {
    Dom(NodeId),
    /// Geometric hit inside an external sprite scene without host DOM IDs.
    Geometry,
}

fn hit_element(e: &Element) -> Option<SvgHit> {
    Some(e.dom_id.map_or(SvgHit::Geometry, SvgHit::Dom))
}

/// Whether a nested `<svg>` clips children to its `(0..width, 0..height)` viewport.
/// Matches `Scene::render` so visible overflowing shapes remain hit-testable.
pub(super) fn nested_svg_clips_viewport(e: &Element) -> bool {
    if let Some(st) = &e.css.box_style {
        return st.overflow_hidden;
    }
    e.attr("overflow").is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "hidden" | "clip" | "scroll" | "auto"
        )
    })
}

pub(super) fn is_display_none(e: &Element) -> bool {
    if let Some(st) = &e.css.box_style {
        st.display == Display::None
    } else {
        e.attr("display")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
    }
}

pub(super) fn is_display_contents(e: &Element) -> bool {
    if let Some(st) = &e.css.box_style {
        st.display == Display::Contents
    } else {
        e.attr("display")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("contents"))
    }
}

pub(super) fn is_contents_unboxable(e: &Element, id: usize) -> bool {
    matches!(e.name.as_str(), "g" | "use" | "a" | "tspan") || (e.name == "svg" && id != 0)
}

fn pointer_test_modes(e: &Element, state: &SvgStyle) -> (bool, bool) {
    let has_fill = e.name != "line" && (state.fill.is_some() || state.fill_link.is_some());
    let has_stroke =
        state.stroke_width > 0.0 && (state.stroke.is_some() || state.stroke_link.is_some());
    match state.pointer_events {
        PointerEvents::None => (false, false),
        PointerEvents::VisiblePainted => (state.visible && has_fill, state.visible && has_stroke),
        PointerEvents::VisibleFill => (state.visible && e.name != "line", false),
        PointerEvents::VisibleStroke => (false, state.visible && state.stroke_width > 0.0),
        PointerEvents::Visible => (
            state.visible && e.name != "line",
            state.visible && state.stroke_width > 0.0,
        ),
        PointerEvents::Painted => (has_fill, has_stroke),
        PointerEvents::Fill => (e.name != "line", false),
        PointerEvents::Stroke => (false, state.stroke_width > 0.0),
        PointerEvents::All => (e.name != "line", state.stroke_width > 0.0),
    }
}

fn point_in_rounded_rect(x: f32, y: f32, x0: f32, y0: f32, w: f32, h: f32, rx: f32, ry: f32) -> bool {
    if x < x0 || x > x0 + w || y < y0 || y > y0 + h {
        return false;
    }
    if rx <= 0.0 || ry <= 0.0 {
        return true;
    }
    let (cx, cy) = if x < x0 + rx && y < y0 + ry {
        (x0 + rx, y0 + ry)
    } else if x > x0 + w - rx && y < y0 + ry {
        (x0 + w - rx, y0 + ry)
    } else if x > x0 + w - rx && y > y0 + h - ry {
        (x0 + w - rx, y0 + h - ry)
    } else if x < x0 + rx && y > y0 + h - ry {
        (x0 + rx, y0 + h - ry)
    } else {
        return true;
    };
    let dx = (x - cx) / rx;
    let dy = (y - cy) / ry;
    dx * dx + dy * dy <= 1.0
}

fn point_in_paths(px: f32, py: f32, paths: &Paths, even_odd: bool) -> bool {
    let mut winding = 0i32;
    let mut crossings = 0u32;
    for (pts, _) in paths {
        let n = pts.len();
        if n < 3 {
            continue;
        }
        let mut prev = pts[n - 1];
        for &cur in pts {
            let (x0, y0) = prev;
            let (x1, y1) = cur;
            if even_odd {
                if (y0 > py) != (y1 > py) {
                    let ix = x0 + (py - y0) * (x1 - x0) / (y1 - y0);
                    if px < ix {
                        crossings += 1;
                    }
                }
            } else if y0 <= py {
                if y1 > py && (x1 - x0) * (py - y0) - (px - x0) * (y1 - y0) > 0.0 {
                    winding += 1;
                }
            } else if y1 <= py && (x1 - x0) * (py - y0) - (px - x0) * (y1 - y0) < 0.0 {
                winding -= 1;
            }
            prev = cur;
        }
    }
    if even_odd {
        crossings % 2 == 1
    } else {
        winding != 0
    }
}

fn point_near_paths(
    px: f32,
    py: f32,
    paths: &Paths,
    half_stroke: f32,
    linecap: StrokeLineCap,
) -> bool {
    if half_stroke <= 0.0 {
        return false;
    }
    for (pts, closed) in paths {
        if pts.len() < 2 {
            continue;
        }
        let seg_count = if *closed { pts.len() } else { pts.len() - 1 };
        for k in 0..seg_count {
            let a = pts[k];
            let b = pts[(k + 1) % pts.len()];
            let abx = b.0 - a.0;
            let aby = b.1 - a.1;
            let ab_len2 = abx * abx + aby * aby;
            let open_start = !*closed && k == 0;
            let open_end = !*closed && k + 1 == seg_count;

            if ab_len2 <= 1e-10 {
                if !(open_start && open_end) || linecap == StrokeLineCap::Butt {
                    continue;
                }
                let dx = px - a.0;
                let dy = py - a.1;
                let dist = match linecap {
                    StrokeLineCap::Round => dx.hypot(dy),
                    StrokeLineCap::Square => dx.abs().max(dy.abs()),
                    StrokeLineCap::Butt => unreachable!(),
                };
                if dist <= half_stroke {
                    return true;
                }
                continue;
            }
            let ab_len = ab_len2.sqrt();
            let ux = abx / ab_len;
            let uy = aby / ab_len;
            if stroke_segment_sd(
                px,
                py,
                a,
                ux,
                uy,
                ab_len,
                half_stroke,
                linecap,
                open_start,
                open_end,
            ) <= 0.0
            {
                return true;
            }
        }
    }
    false
}

fn hit_shape_fill_local(
    e: &Element,
    state: &SvgStyle,
    ux: f32,
    uy: f32,
    clip_mode: bool,
) -> bool {
    let (width, height) = state.viewport;
    let x = |name| e.length(name, width, 0.0);
    let y = |name| e.length(name, height, 0.0);
    let even_odd = if clip_mode {
        e.attr("clip-rule") == Some("evenodd") || state.fill_rule_evenodd
    } else {
        state.fill_rule_evenodd
    };

    match e.name.as_str() {
        "circle" => {
            let cx = x("cx");
            let cy = y("cy");
            let r = e.length(
                "r",
                width.hypot(height) * std::f32::consts::FRAC_1_SQRT_2,
                0.0,
            );
            r > 0.0 && (ux - cx).hypot(uy - cy) <= r
        }
        "ellipse" => {
            let cx = x("cx");
            let cy = y("cy");
            let rx = x("rx");
            let ry = y("ry");
            if rx <= 0.0 || ry <= 0.0 {
                return false;
            }
            let nx = (ux - cx) / rx;
            let ny = (uy - cy) / ry;
            nx * nx + ny * ny <= 1.0
        }
        "rect" => {
            let (x0, y0, w, h) = (x("x"), y("y"), x("width"), y("height"));
            if w <= 0.0 || h <= 0.0 {
                return false;
            }
            let rx = e.length("rx", width, y("ry")).clamp(0.0, w * 0.5);
            let ry = e.length("ry", height, x("rx")).clamp(0.0, h * 0.5);
            point_in_rounded_rect(ux, uy, x0, y0, w, h, rx, ry)
        }
        "polygon" | "polyline" | "path" => {
            let paths = geometry::shape(e, state);
            if paths.is_empty() {
                return false;
            }
            let [bx, by, bw, bh] = geometry::bounds(&paths);
            if !bx.is_finite()
                || !by.is_finite()
                || ux < bx
                || ux > bx + bw
                || uy < by
                || uy > by + bh
            {
                return false;
            }
            point_in_paths(ux, uy, &paths, even_odd)
        }
        _ => false,
    }
}

fn hit_shape(
    e: &Element,
    state: &SvgStyle,
    px: f32,
    py: f32,
    test_fill: bool,
    test_stroke: bool,
    clip_mode: bool,
) -> bool {
    if test_fill
        && let Some(inv) = state.transform.inverse()
    {
        let (ux, uy) = inv.apply(px, py);
        if hit_shape_fill_local(e, state, ux, uy, clip_mode) {
            return true;
        }
    }
    if test_stroke
        && !clip_mode
        && state.stroke_width > 0.0
        && let Some((paths, _)) = transformed_shape_paths(e, state)
    {
        let half_stroke = transformed_stroke_width(state) * 0.5;
        let pad = if state.stroke_linecap == StrokeLineCap::Square {
            half_stroke * std::f32::consts::SQRT_2
        } else {
            half_stroke
        };
        let [bx, by, bw, bh] = geometry::bounds(&paths);
        if bx.is_finite()
            && by.is_finite()
            && px >= bx - pad
            && px <= bx + bw + pad
            && py >= by - pad
            && py <= by + bh + pad
            && point_near_paths(px, py, &paths, half_stroke, state.stroke_linecap)
        {
            return true;
        }
    }
    false
}

impl Scene {
    fn root_hit_style(&self, content_w: f32, content_h: f32) -> Option<SvgStyle> {
        let root = self.nodes.first()?;
        let vb = geometry::view_box(root);
        let initial = vb.unwrap_or([0.0, 0.0, content_w.max(1.0), content_h.max(1.0)]);
        let w = root.length("width", initial[2], initial[2]).max(1.0);
        let h = root.length("height", initial[3], initial[3]).max(1.0);
        let rect = vb.unwrap_or([0.0, 0.0, w, h]);
        let mut style = SvgStyle::default();
        style.transform = geometry::viewport(root, rect, content_w.max(1.0), content_h.max(1.0));
        style.viewport = (rect[2], rect[3]);
        Some(style)
    }

    pub(super) fn hit_test(
        &self,
        content_w: f32,
        content_h: f32,
        local_x: f32,
        local_y: f32,
    ) -> Option<NodeId> {
        let style = self.root_hit_style(content_w, content_h)?;
        match self.hit_node(
            0,
            &style,
            local_x,
            local_y,
            &mut Budget::new(),
            Mode::Normal,
            None,
        ) {
            Some(SvgHit::Dom(id)) => Some(id),
            _ => None,
        }
    }

    pub(super) fn hit_test_all(
        &self,
        content_w: f32,
        content_h: f32,
        local_x: f32,
        local_y: f32,
    ) -> Vec<NodeId> {
        let mut out = Vec::new();
        if let Some(style) = self.root_hit_style(content_w, content_h) {
            let _ = self.hit_node(
                0,
                &style,
                local_x,
                local_y,
                &mut Budget::new(),
                Mode::Normal,
                Some(&mut out),
            );
        }
        out
    }

    fn check_element_clip(
        &self,
        e: &Element,
        state: &SvgStyle,
        px: f32,
        py: f32,
        b: &mut Budget,
    ) -> bool {
        let Some(clip_id) = self.fragment(e, "clip-path", "clippath") else {
            return true;
        };
        let mut base = SvgStyle {
            transform: state.transform,
            viewport: state.viewport,
            ..Default::default()
        };
        if self.nodes[clip_id].attr("clipPathUnits") == Some("objectBoundingBox") {
            let bounds = geometry::bounds(&geometry::shape(e, state));
            if bounds.iter().all(|v| v.is_finite()) {
                let [bx, by, bw, bh] = bounds;
                base.transform = base.transform.then(Affine2D {
                    m: [bw, 0.0, 0.0, bh, bx, by],
                });
                base.viewport = (1.0, 1.0);
            }
        }
        self.hit_clip_path(clip_id, &base, px, py, b)
    }

    fn hit_clip_path(&self, clip_id: usize, base: &SvgStyle, px: f32, py: f32, b: &mut Budget) -> bool {
        self.hit_clip_node(clip_id, base, px, py, b)
    }

    fn hit_clip_node(&self, id: usize, parent: &SvgStyle, px: f32, py: f32, b: &mut Budget) -> bool {
        let key = (std::ptr::from_ref(self), id);
        let e = &self.nodes[id];
        if b.commands == 0
            || is_display_none(e)
            || e.css.hidden
            || b.active.len() >= 48
            || b.active.contains(&key)
        {
            return false;
        }
        b.commands -= 1;
        let mut state = apply_style_attrs(parent, &e.attrs, &e.css);
        let is_contents = is_display_contents(e);
        if is_contents {
            if !is_contents_unboxable(e, id) {
                return false;
            }
            state.opacity = 1.0;
            state.transform = parent.transform;
        }
        if !state.visible
            || state.opacity <= 0.0
            || state.transform.m.iter().any(|x| !x.is_finite())
        {
            return false;
        }
        let (w, h) = state.viewport;
        if !is_contents && e.name == "svg" && id != 0 {
            state.transform = state
                .transform
                .translated(e.length("x", w, 0.0), e.length("y", h, 0.0));
            let (nw, nh) = (e.length("width", w, w), e.length("height", h, h));
            if nw <= 0.0 || nh <= 0.0 {
                return false;
            }
            if nested_svg_clips_viewport(e)
                && let Some(inv) = state.transform.inverse()
            {
                let (lx, ly) = inv.apply(px, py);
                if lx < 0.0 || lx > nw || ly < 0.0 || ly > nh {
                    return false;
                }
            }
            let vb = geometry::view_box(e).unwrap_or([0.0, 0.0, nw, nh]);
            state.transform = state.transform.then(geometry::viewport(e, vb, nw, nh));
            state.viewport = (vb[2], vb[3]);
        }
        b.active.push(key);
        let matched = if !is_contents && !self.check_element_clip(e, &state, px, py, b) {
            false
        } else {
            match e.name.as_str() {
                "#text" | "defs" | "title" | "desc" | "metadata" | "pattern" | "filter"
                | "style" | "script" | "lineargradient" | "radialgradient" | "mask" | "symbol"
                | "image" | "foreignobject" | "line" => false,
                "use" => {
                    let target = e
                        .href()
                        .and_then(|h| self.ids.get(h).map(|&idx| (self, idx)))
                        .or_else(|| self.external.get(&id).map(|(s, idx)| (s.as_ref(), *idx)));
                    if let Some((scene, next)) = target {
                        let target_el = &scene.nodes[next];
                        let (uw, uh) = state.viewport;
                        let mut ubase = state.clone();
                        ubase.transform = ubase
                            .transform
                            .translated(e.length("x", uw, 0.0), e.length("y", uh, 0.0));
                        let mut valid = true;
                        if (target_el.name == "symbol" || (target_el.name == "svg" && next == 0))
                            && let Some(vb) = geometry::view_box(target_el)
                        {
                            let (width, height) =
                                (e.length("width", uw, uw), e.length("height", uh, uh));
                            if width <= 0.0 || height <= 0.0 {
                                valid = false;
                            } else {
                                ubase.transform = ubase
                                    .transform
                                    .then(geometry::viewport(target_el, vb, width, height));
                                ubase.viewport = (vb[2], vb[3]);
                            }
                        }
                        valid && scene.hit_clip_node(next, &ubase, px, py, b)
                    } else {
                        false
                    }
                }
                "text" => self.hit_test_text(id, &state, px, py, b, true, None).is_some(),
                "path" | "rect" | "circle" | "ellipse" | "polyline" | "polygon" => {
                    hit_shape(e, &state, px, py, true, false, true)
                }
                _ => self
                    .children(id)
                    .any(|child| b.commands > 0 && self.hit_clip_node(child, &state, px, py, b)),
            }
        };
        b.active.pop();
        matched
    }

    #[allow(clippy::too_many_arguments)]
    fn hit_node(
        &self,
        id: usize,
        parent: &SvgStyle,
        px: f32,
        py: f32,
        b: &mut Budget,
        mode: Mode,
        mut out: Option<&mut Vec<NodeId>>,
    ) -> Option<SvgHit> {
        let e = &self.nodes[id];
        if b.commands == 0 {
            return None;
        }
        b.commands -= 1;
        let key = (std::ptr::from_ref(self), id);
        if is_display_none(e) || b.active.len() >= 48 || b.active.contains(&key) {
            return None;
        }
        let mut state = apply_style_attrs(parent, &e.attrs, &e.css);
        let is_contents = is_display_contents(e);
        if is_contents {
            if !is_contents_unboxable(e, id) {
                return None;
            }
            // Boxless `display: contents` containers do not apply box-level effects
            // (`transform`, `clip-path`, or nested `<svg>` viewport) during hit-testing.
            state.opacity = 1.0;
            state.transform = parent.transform;
        }
        if state.transform.m.iter().any(|x| !x.is_finite()) {
            return None;
        }
        let (w, h) = state.viewport;
        if !is_contents && e.name == "svg" && id != 0 {
            state.transform = state
                .transform
                .translated(e.length("x", w, 0.0), e.length("y", h, 0.0));
            let (nw, nh) = (e.length("width", w, w), e.length("height", h, h));
            if nw <= 0.0 || nh <= 0.0 {
                return None;
            }
            if nested_svg_clips_viewport(e)
                && let Some(inv) = state.transform.inverse()
            {
                let (lx, ly) = inv.apply(px, py);
                if lx < 0.0 || lx > nw || ly < 0.0 || ly > nh {
                    return None;
                }
            }
            let vb = geometry::view_box(e).unwrap_or([0.0, 0.0, nw, nh]);
            state.transform = state.transform.then(geometry::viewport(e, vb, nw, nh));
            state.viewport = (vb[2], vb[3]);
        }

        if !is_contents && !self.check_element_clip(e, &state, px, py, b) {
            return None;
        }

        b.active.push(key);
        let result = match e.name.as_str() {
            "#text" | "defs" | "title" | "desc" | "metadata" | "pattern" | "filter" | "style"
            | "script" | "lineargradient" | "radialgradient" | "mask" | "clippath" => None,
            "symbol" if mode != Mode::Reference => None,
            "use" => {
                let target = if let Some(&local) = e.href().and_then(|h| self.ids.get(h)) {
                    Some((self, local))
                } else {
                    self.external.get(&id).map(|(other, idx)| (other.as_ref(), *idx))
                };
                if let Some((scene, next)) = target {
                    let target_el = &scene.nodes[next];
                    let (w, h) = state.viewport;
                    let mut base = state.clone();
                    base.transform = base
                        .transform
                        .translated(e.length("x", w, 0.0), e.length("y", h, 0.0));
                    let mut valid = true;
                    if (target_el.name == "symbol" || (target_el.name == "svg" && next == 0))
                        && let Some(vb) = geometry::view_box(target_el)
                    {
                        let (width, height) = (e.length("width", w, w), e.length("height", h, h));
                        if width <= 0.0 || height <= 0.0 {
                            valid = false;
                        } else {
                            base.transform = base
                                .transform
                                .then(geometry::viewport(target_el, vb, width, height));
                            base.viewport = (vb[2], vb[3]);
                        }
                    }
                    if valid && scene.hit_node(next, &base, px, py, b, Mode::Reference, None).is_some() {
                        if let Some(vec) = out.as_deref_mut()
                            && let Some(dom_id) = e.dom_id
                        {
                            vec.push(dom_id);
                        }
                        hit_element(e)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "text" => self.hit_test_text(id, &state, px, py, b, false, out),
            "image" | "foreignobject" => {
                let can_hit = state.pointer_events != PointerEvents::None
                    && (state.visible
                        || !matches!(
                            state.pointer_events,
                            PointerEvents::VisiblePainted
                                | PointerEvents::VisibleFill
                                | PointerEvents::VisibleStroke
                                | PointerEvents::Visible
                        ));
                if can_hit
                    && let Some(inv) = state.transform.inverse()
                {
                    let (ux, uy) = inv.apply(px, py);
                    let (x0, y0) = (e.length("x", w, 0.0), e.length("y", h, 0.0));
                    let (iw, ih) = (e.length("width", w, 0.0), e.length("height", h, 0.0));
                    if iw > 0.0 && ih > 0.0 && ux >= x0 && ux <= x0 + iw && uy >= y0 && uy <= y0 + ih {
                        if let Some(vec) = out.as_deref_mut()
                            && let Some(dom_id) = e.dom_id
                        {
                            vec.push(dom_id);
                        }
                        hit_element(e)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "path" | "line" | "rect" | "circle" | "ellipse" | "polyline" | "polygon" => {
                let (test_fill, test_stroke) = pointer_test_modes(e, &state);
                if (test_fill || test_stroke)
                    && hit_shape(e, &state, px, py, test_fill, test_stroke, false)
                {
                    if let Some(vec) = out.as_deref_mut()
                        && let Some(dom_id) = e.dom_id
                    {
                        vec.push(dom_id);
                    }
                    hit_element(e)
                } else {
                    None
                }
            }
            _ => {
                let children: Vec<usize> = self.children(id).collect();
                let mut found = None;
                for child in children.into_iter().rev() {
                    if b.commands == 0 {
                        break;
                    }
                    if let Some(vec) = out.as_deref_mut() {
                        let _ = self.hit_node(child, &state, px, py, b, mode, Some(vec));
                    } else if let Some(hit) = self.hit_node(child, &state, px, py, b, mode, None) {
                        found = Some(hit);
                        break;
                    }
                }
                found
            }
        };
        b.active.pop();
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::svg::InlineSvg;
    use ferrum_html::parse_html;
    use std::collections::HashMap;

    #[test]
    fn hit_tests_letterboxed_viewbox_transparent_fill_stroke_and_clip_path() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100" preserveAspectRatio="xMidYMid meet">
                <defs>
                    <clipPath id="clip"><rect x="0" y="0" width="50" height="100"/></clipPath>
                </defs>
                <circle id="hit-ring" cx="50" cy="50" r="20" fill="transparent"/>
                <circle id="hollow" cx="50" cy="50" r="10" fill="none" stroke="#000" stroke-width="4"/>
                <rect id="clipped" x="0" y="0" width="100" height="20" fill="#123456" clip-path="url(#clip)"/>
                <ellipse id="ell" cx="80" cy="80" rx="15" ry="8" fill="#654321"/>
                <line id="ln" x1="10" y1="80" x2="40" y2="80" stroke="#000" stroke-width="6"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);

        // 400x200 box with viewBox 100x100 xMidYMid meet: scale=2, x_offset=100, y_offset=0.
        // SVG (50, 50) -> CSS (200, 100). Inside hollow circle (fill="none"), so falls through to transparent #hit-ring!
        assert_eq!(
            svg.hit_test(root, 400.0, 200.0, 200.0, 100.0),
            doc.get_element_by_id("hit-ring")
        );
        // SVG (60, 50) -> CSS (220, 100). Right on #hollow's stroke ring (r=10, stroke-width=4 -> 8..12)!
        assert_eq!(
            svg.hit_test(root, 400.0, 200.0, 220.0, 100.0),
            doc.get_element_by_id("hollow")
        );
        // SVG (25, 10) -> CSS (150, 20). Inside #clip (x<=50) -> hits #clipped.
        assert_eq!(
            svg.hit_test(root, 400.0, 200.0, 150.0, 20.0),
            doc.get_element_by_id("clipped")
        );
        // SVG (75, 10) -> CSS (250, 20). Outside #clip (x>50) -> misses #clipped!
        assert_eq!(svg.hit_test(root, 400.0, 200.0, 250.0, 20.0), None);
        // SVG (80, 80) -> CSS (260, 160). Hits #ell.
        assert_eq!(
            svg.hit_test(root, 400.0, 200.0, 260.0, 160.0),
            doc.get_element_by_id("ell")
        );
        // SVG (25, 80) -> CSS (150, 160). Hits #ln stroke.
        assert_eq!(
            svg.hit_test(root, 400.0, 200.0, 150.0, 160.0),
            doc.get_element_by_id("ln")
        );
    }

    #[test]
    fn hit_tests_external_sprite_use_and_css_pointer_events_override() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100">
                <use id="ext-use" href="sprite.svg#icon" x="10" y="10" width="40" height="40"/>
                <rect id="behind" x="60" y="10" width="30" height="30" fill="#00ff00"/>
                <rect id="css-off" x="60" y="10" width="30" height="30" fill="#ff0000" pointer-events="all"/>
                <rect id="css-on" x="60" y="60" width="30" height="30" fill="#0000ff" pointer-events="none"/>
            </svg>
            "##,
        );
        let sheet = ferrum_css::parse_stylesheet(
            "#css-off { pointer-events: none; } #css-on { pointer-events: all; }",
        );
        let styles = ferrum_css::compute_styles(
            &doc,
            &[sheet],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let mut sprites = crate::svg::SvgSprites::default();
        sprites.register("sprite.svg", "https://example.test/sprite.svg");
        assert!(sprites.insert(
            "https://example.test/sprite.svg",
            br##"<svg xmlns="http://www.w3.org/2000/svg">
                <symbol id="icon" viewBox="0 0 20 20">
                    <circle cx="10" cy="10" r="8" fill="#111"/>
                </symbol>
            </svg>"##,
        ));

        let root = doc.get_element_by_id("s").unwrap();
        let mut svg = InlineSvg::new(&doc, &styles).with_sprites(Some(&sprites));

        // Center of external sprite <circle> at (30, 30) hits the host <use id="ext-use">.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 30.0, 30.0),
            doc.get_element_by_id("ext-use")
        );
        // Corner (11, 11) inside <use> bbox but outside the circle misses.
        assert_eq!(svg.hit_test(root, 100.0, 100.0, 11.0, 11.0), None);
        // CSS `pointer-events: none` overrides XML `pointer-events="all"`, falling through to #behind.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 75.0, 25.0),
            doc.get_element_by_id("behind")
        );
        // CSS `pointer-events: all` overrides XML `pointer-events="none"`.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 75.0, 75.0),
            doc.get_element_by_id("css-on")
        );
    }

    #[test]
    fn hit_tests_clip_path_own_transform() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="shifted" transform="translate(50 0)">
                        <rect x="0" y="0" width="50" height="100"/>
                    </clipPath>
                </defs>
                <rect id="target" x="0" y="0" width="100" height="100" fill="#2563eb" clip-path="url(#shifted)"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);

        // Left half (25, 50) is clipped away after clipPath translate(50, 0).
        assert_eq!(svg.hit_test(root, 100.0, 100.0, 25.0, 50.0), None);
        // Right half (75, 50) is inside the translated clipPath and hits #target.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 75.0, 50.0),
            doc.get_element_by_id("target")
        );
    }

    #[test]
    fn hit_tests_text_paint_presence_and_text_clip_path() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="txt-clip">
                        <text x="10" y="90" font-size="60">A</text>
                    </clipPath>
                </defs>
                <rect id="under" x="0" y="0" width="100" height="45" fill="#10b981"/>
                <text id="unpainted" x="10" y="35" font-size="24" fill="none" stroke="none">HELLO</text>
                <text id="pe-all" x="10" y="35" font-size="24" fill="none" stroke="none" pointer-events="all" visibility="hidden">X</text>
                <rect id="clipped-rect" x="0" y="45" width="100" height="55" fill="#ef4444" clip-path="url(#txt-clip)"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);

        // Over #unpainted ("HELLO" at x=10..84, y=18..35): fill="none" stroke="none" under
        // default visiblePainted must pass through to #under (away from "X" at x=10..25).
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 50.0, 28.0),
            doc.get_element_by_id("under")
        );
        // Over #pe-all (pointer-events="all", visibility="hidden", fill="none") -> hits #pe-all.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 15.0, 28.0),
            doc.get_element_by_id("pe-all")
        );
        // Inside glyph 'A' crossbar (font-size 60 -> gw=33.6, gh=43.2, base_gy=46.8; row 3 is solid bar
        // around y = 46.8 + 3.5/7 * 43.2 = 68.4, x = 10 + 16.8 = 26.8) -> hits #clipped-rect!
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 26.8, 68.4),
            doc.get_element_by_id("clipped-rect")
        );
        // Far to the right of 'A' (x=80, y=68.4) -> clipped out, returns None!
        assert_eq!(svg.hit_test(root, 100.0, 100.0, 80.0, 68.4), None);
    }

    #[test]
    fn hit_tests_nested_svg_overflow_and_collects_all_overlapping_shapes() {
        let doc = parse_html(
            r##"
            <svg id="root" viewBox="0 0 100 100">
                <rect id="back" x="0" y="0" width="50" height="50" fill="#111"/>
                <rect id="front" x="0" y="0" width="50" height="50" fill="#222"/>
                <svg id="vis" x="20" y="20" width="20" height="20" overflow="visible">
                    <circle id="overflow-hit" cx="40" cy="10" r="8" fill="#ef4444"/>
                </svg>
                <svg id="hid" x="20" y="60" width="20" height="20" overflow="hidden">
                    <circle id="overflow-clipped" cx="40" cy="10" r="8" fill="#3b82f6"/>
                </svg>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("root").unwrap();
        let styles = ferrum_css::compute_styles(
            &doc,
            &[],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let mut svg = InlineSvg::new(&doc, &styles);

        // Nested <svg overflow="visible"> paints and hits #overflow-hit at (60, 30).
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 60.0, 30.0),
            doc.get_element_by_id("overflow-hit")
        );
        // Nested <svg overflow="hidden"> clips #overflow-clipped at (60, 70) in both paint & hit-test.
        assert_eq!(svg.hit_test(root, 100.0, 100.0, 60.0, 70.0), None);
        let img = svg.image(root, 100, 100, [0, 0, 0, 255]).unwrap();
        let vis_px = &img.data[((30 * 100 + 60) * 4) as usize..][..4];
        let hid_px = &img.data[((70 * 100 + 60) * 4) as usize..][..4];
        assert!(vis_px[3] > 200 && vis_px[0] > 200, "visible overflow pixel should be red: {vis_px:?}");
        assert_eq!(hid_px[3], 0, "hidden overflow pixel should be clipped: {hid_px:?}");

        // hit_test_all returns both overlapping shapes in reverse paint order: front then back.
        let hits = svg.hit_test_all(root, 100.0, 100.0, 10.0, 10.0);
        assert_eq!(
            hits,
            vec![
                doc.get_element_by_id("front").unwrap(),
                doc.get_element_by_id("back").unwrap(),
            ]
        );
    }

    #[test]
    fn hit_tests_nested_clip_path_intersection() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100">
                <defs>
                    <clipPath id="left-half"><rect x="0" y="0" width="50" height="100"/></clipPath>
                    <clipPath id="outer" clip-path="url(#left-half)">
                        <rect x="0" y="0" width="100" height="100"/>
                    </clipPath>
                </defs>
                <rect id="under" x="0" y="0" width="100" height="100" fill="#10b981"/>
                <rect id="clipped" x="0" y="0" width="100" height="100" fill="#ef4444" clip-path="url(#outer)"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);

        // Left half (25, 50) lies inside both #outer and #left-half -> hits #clipped.
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 25.0, 50.0),
            doc.get_element_by_id("clipped")
        );
        // Right half (75, 50) is clipped away by #left-half on #outer -> passes through to #under!
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 75.0, 50.0),
            doc.get_element_by_id("under")
        );
    }

    #[test]
    fn hit_tests_clip_path_respects_hidden_child_visibility() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 100 100">
                <defs>
                    <rect id="hid-ref" x="0" y="0" width="100" height="100" visibility="hidden"/>
                    <rect id="vis-ref" x="60" y="0" width="40" height="100"/>
                    <clipPath id="hid-clip">
                        <rect x="0" y="0" width="100" height="100" visibility="hidden"/>
                    </clipPath>
                    <clipPath id="hid-use-clip">
                        <use href="#hid-ref"/>
                    </clipPath>
                    <clipPath id="zero-op-clip">
                        <rect x="0" y="0" width="100" height="100" opacity="0"/>
                    </clipPath>
                    <clipPath id="grouped-clip">
                        <g transform="translate(10, 0)">
                            <use href="#vis-ref"/>
                        </g>
                    </clipPath>
                </defs>
                <rect id="clipped-a" x="0" y="0" width="100" height="100" fill="#ef4444" clip-path="url(#hid-clip)"/>
                <rect id="clipped-b" x="0" y="0" width="100" height="100" fill="#3b82f6" clip-path="url(#hid-use-clip)"/>
                <rect id="clipped-c" x="0" y="0" width="100" height="100" fill="#10b981" clip-path="url(#zero-op-clip)"/>
                <rect id="clipped-d" x="0" y="0" width="100" height="100" fill="#8b5cf6" clip-path="url(#grouped-clip)"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = ferrum_css::compute_styles(
            &doc,
            &[],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let mut svg = InlineSvg::new(&doc, &styles);

        assert_eq!(svg.hit_test(root, 100.0, 100.0, 50.0, 50.0), None);
        assert_eq!(
            svg.hit_test(root, 100.0, 100.0, 80.0, 50.0),
            doc.get_element_by_id("clipped-d")
        );
        let img = svg.image(root, 100, 100, [0, 0, 0, 255]).unwrap();
        assert_eq!(img.data[((50 * 100 + 50) * 4 + 3) as usize], 0);
        assert_eq!(img.data[((50 * 100 + 80) * 4 + 3) as usize], 255);
    }

    #[test]
    fn hit_tests_non_uniformly_scaled_strokes_consistent_with_painting() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 160 100">
                <g transform="scale(4 1)">
                    <line id="stretched" x1="10" y1="50" x2="30" y2="50" stroke="#ff0000" stroke-width="4"/>
                </g>
                <g transform="scale(4 1)">
                    <circle id="ring" cx="20" cy="80" r="5" fill="none" stroke="#0000ff" stroke-width="4"/>
                </g>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);

        let img = svg.image(root, 160, 100, [0, 0, 0, 255]).unwrap();
        // Transformed stroke width = 4 * avg_scale(4, 1) = 10 -> half_w = 5 around y=50.
        assert_eq!(img.data[((54 * 160 + 80) * 4 + 3) as usize], 255);
        assert_eq!(
            svg.hit_test(root, 160.0, 100.0, 80.0, 54.0),
            doc.get_element_by_id("stretched")
        );
        assert_eq!(img.data[((56 * 160 + 80) * 4 + 3) as usize], 0);
        assert_eq!(svg.hit_test(root, 160.0, 100.0, 80.0, 56.0), None);

        // Ring top sits at (80, 75), stretched stroke reaches y=71 (dist=4 <= 5).
        assert_eq!(img.data[((71 * 160 + 80) * 4 + 3) as usize], 255);
        assert_eq!(
            svg.hit_test(root, 160.0, 100.0, 80.0, 71.0),
            doc.get_element_by_id("ring")
        );
        // Interior center (80, 80) is empty (fill="none", y dist 5 from top/bottom at x=80 -> wait:
        // top is y=75, bottom is y=85, distance from (80, 80) is exactly 5.0 == half_w! So check (80, 68) outside).
        assert_eq!(img.data[((68 * 160 + 80) * 4 + 3) as usize], 0);
        assert_eq!(svg.hit_test(root, 160.0, 100.0, 80.0, 68.0), None);
    }

    #[test]
    fn hit_tests_stroke_linecaps_match_painted_butt_round_and_square_caps() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 150 150">
                <line id="butt" x1="20" y1="20" x2="80" y2="20" stroke="#ff0000" stroke-width="10"/>
                <line id="round" x1="20" y1="50" x2="80" y2="50" stroke="#0000ff" stroke-width="10" stroke-linecap="round"/>
                <line id="square" x1="20" y1="80" x2="80" y2="80" stroke="#00aa00" stroke-width="10" stroke-linecap="square"/>
                <line id="diag" x1="50" y1="100" x2="100" y2="150" stroke="#9333ea" stroke-width="40" stroke-linecap="square"/>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = HashMap::new();
        let mut svg = InlineSvg::new(&doc, &styles);
        let img = svg.image(root, 150, 150, [0, 0, 0, 255]).unwrap();
        let alpha = |x: u32, y: u32| img.data[((y * 150 + x) * 4 + 3) as usize];

        // Default butt cap: (17, 20) is outside x=20 and transparent -> must NOT hit.
        assert_eq!(alpha(17, 20), 0);
        assert_eq!(svg.hit_test(root, 150.0, 150.0, 17.0, 20.0), None);
        assert_eq!(
            svg.hit_test(root, 150.0, 150.0, 20.0, 20.0),
            doc.get_element_by_id("butt")
        );

        // Round cap: (17.5, 50.5) has dist=2.55 <= 5 -> hits; (15.5, 46.5) has dist=5.70 > 5 -> misses.
        assert!(alpha(17, 50) > 200);
        assert_eq!(
            svg.hit_test(root, 150.0, 150.0, 17.5, 50.5),
            doc.get_element_by_id("round")
        );
        assert_eq!(alpha(15, 46), 0);
        assert_eq!(svg.hit_test(root, 150.0, 150.0, 15.5, 46.5), None);

        // Square cap: same corner offset (15.5, 76.5) has |dx|=4.5<=5, |dy|=3.5<=5 -> hits; (14.5, 80.5) -> misses.
        assert!(alpha(15, 76) > 200);
        assert_eq!(
            svg.hit_test(root, 150.0, 150.0, 15.5, 76.5),
            doc.get_element_by_id("square")
        );
        assert_eq!(alpha(14, 80), 0);
        assert_eq!(svg.hit_test(root, 150.0, 150.0, 14.5, 80.5), None);

        // Diagonal 45-degree square cap corner at (24, 100) lies beyond half_w=20 (up to 20*sqrt(2)~28.3).
        assert!(alpha(24, 100) > 200);
        assert_eq!(
            svg.hit_test(root, 150.0, 150.0, 24.0, 100.0),
            doc.get_element_by_id("diag")
        );
    }

    #[test]
    fn hit_tests_zero_opacity_and_hidden_pointer_events_all_tspan() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 120 80">
                <rect id="bg" x="0" y="0" width="120" height="80" fill="#f8fafc"/>
                <text id="t1" x="10" y="30" font-size="20" pointer-events="all"><tspan id="zero" opacity="0">AAA</tspan></text>
                <text id="t2" x="10" y="65" font-size="20" pointer-events="all"><tspan id="hid" visibility="hidden">BBB</tspan></text>
            </svg>
            "##,
        );
        let root = doc.get_element_by_id("s").unwrap();
        let styles = ferrum_css::compute_styles(
            &doc,
            &[],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let mut svg = InlineSvg::new(&doc, &styles);

        assert_eq!(
            svg.hit_test(root, 120.0, 80.0, 20.0, 22.0),
            doc.get_element_by_id("zero")
        );
        assert_eq!(
            svg.hit_test(root, 120.0, 80.0, 20.0, 57.0),
            doc.get_element_by_id("hid")
        );
    }

    #[test]
    fn display_contents_suppresses_svg_shape_hits_and_css_overrides_presentation_attr() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 120 60">
                <rect id="below" x="0" y="0" width="40" height="40" fill="#00ff00"/>
                <rect id="ghost" x="0" y="0" width="40" height="40" fill="#ff0000" style="display:contents"/>
                <rect id="overridden" display="contents" x="60" y="0" width="40" height="40" fill="#0000ff"/>
                <text id="tx" x="5" y="55"><tspan id="ts" display="contents" x="30" y="55">ok</tspan></text>
            </svg>
            "##,
        );
        let sheet = ferrum_css::parse_stylesheet("#overridden { display: block; } #ts { display: inline; }");
        let styles = ferrum_css::compute_styles(
            &doc,
            &[sheet],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let root = doc.get_element_by_id("s").unwrap();
        let mut svg = InlineSvg::new(&doc, &styles);
        let img = svg.image(root, 120, 60, [0, 0, 0, 255]).unwrap();
        let px = |x: u32, y: u32| -> [u8; 4] {
            let off = ((y * 120 + x) * 4) as usize;
            [img.data[off], img.data[off + 1], img.data[off + 2], img.data[off + 3]]
        };

        // 1. `<rect style="display:contents">` must neither paint nor intercept hits over `#below`.
        assert_eq!(px(20, 20), [0, 255, 0, 255]);
        assert_eq!(
            svg.hit_test(root, 120.0, 60.0, 20.0, 20.0),
            doc.get_element_by_id("below")
        );
        // 2. Author CSS `#overridden { display: block }` overrides presentation attr `display="contents"`.
        assert_eq!(px(80, 20), [0, 0, 255, 255]);
        assert_eq!(
            svg.hit_test(root, 120.0, 60.0, 80.0, 20.0),
            doc.get_element_by_id("overridden")
        );
        // 3. Author CSS `#ts { display: inline }` overrides presentation attr `display="contents"` in text layout.
        let ts = doc.get_element_by_id("ts").unwrap();
        let pos = svg.text_char_positions(ts, (120.0, 60.0)).unwrap();
        assert_eq!(pos.len(), 2);
        assert!((pos[0].0 - 30.0).abs() < 0.01 && (pos[0].1 - 55.0).abs() < 0.01);
    }

    #[test]
    fn svg_display_none_presentation_attr_cascades_and_excludes_pointer_events_all_hits() {
        let doc = parse_html(
            r##"
            <svg id="s" viewBox="0 0 120 60">
                <rect id="below" x="0" y="0" width="40" height="40" fill="#00ff00"/>
                <rect id="hidden_all" display="none" pointer-events="all" x="0" y="0" width="40" height="40" fill="#ff0000"/>
                <rect id="revealed" display="none" pointer-events="all" x="60" y="0" width="40" height="40" fill="#0000ff"/>
            </svg>
            "##,
        );
        let sheet = ferrum_css::parse_stylesheet("#revealed { display: inline; }");
        let styles = ferrum_css::compute_styles(
            &doc,
            &[sheet],
            ferrum_css::MediaViewport::default(),
            &ferrum_css::InteractionState::default(),
        );
        let hidden_id = doc.get_element_by_id("hidden_all").unwrap();
        let revealed_id = doc.get_element_by_id("revealed").unwrap();
        assert_eq!(styles[&hidden_id].display, ferrum_css::Display::None);
        assert_eq!(styles[&revealed_id].display, ferrum_css::Display::Inline);

        let root = doc.get_element_by_id("s").unwrap();
        let mut svg = InlineSvg::new(&doc, &styles);
        let img = svg.image(root, 120, 60, [0, 0, 0, 255]).unwrap();
        let px = |x: u32, y: u32| -> [u8; 4] {
            let off = ((y * 120 + x) * 4) as usize;
            [img.data[off], img.data[off + 1], img.data[off + 2], img.data[off + 3]]
        };

        // `<rect display="none" pointer-events="all">` must neither paint nor intercept clicks over `#below`.
        assert_eq!(px(20, 20), [0, 255, 0, 255]);
        assert_eq!(
            svg.hit_test(root, 120.0, 60.0, 20.0, 20.0),
            doc.get_element_by_id("below")
        );
        // Author CSS `#revealed { display: inline }` overrides `display="none"` presentation attr.
        assert_eq!(px(80, 20), [0, 0, 255, 255]);
        assert_eq!(
            svg.hit_test(root, 120.0, 60.0, 80.0, 20.0),
            Some(revealed_id)
        );
    }
}
