//! Bounded flat scene. A node's subtree occupies one contiguous range.
//! Local fragment references work in either direction. External resources
//! and script never participate in image decoding.
use super::*;
use std::collections::HashMap;
mod css;
mod effects;
mod foreign;
mod geometry;
mod hit;
mod image;
pub(super) mod inline;
mod paint;
mod text;
#[cfg(test)]
mod tests;

type Attrs = Vec<(String, String)>;
type Paths = Vec<(Vec<(f32, f32)>, bool)>;

struct Element {
    dom_id: Option<ferrum_html::NodeId>,
    name: String,
    attrs: Attrs,
    text: String,
    end: usize,
    css: Presentation,
    cost: usize,
}
impl Element {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    fn length(&self, key: &str, basis: f32, default: f32) -> f32 {
        self.attr(key)
            .and_then(|s| size(s, basis))
            .unwrap_or(default)
    }
    fn raw_href(&self) -> Option<&str> {
        self.attr("href")
            .or_else(|| self.attr("xlink:href"))
            .map(str::trim)
    }
    fn href(&self) -> Option<&str> {
        self.raw_href()?.strip_prefix('#')
    }
    fn link(&self, key: &str) -> Option<&str> {
        fragment(self.attr(key)?)
    }
}
pub(super) fn size(s: &str, basis: f32) -> Option<f32> {
    let s = s.trim();
    let n = parse_svg_len(s)?;
    let val = if s.ends_with('%') {
        n * 0.01 * basis
    } else {
        n
    };
    val.is_finite().then_some(val)
}
pub(super) fn fragment(s: &str) -> Option<&str> {
    let raw = s.trim().strip_prefix("url(")?.split_once(')')?.0;
    raw.trim().trim_matches(['"', '\'']).strip_prefix('#')
}
fn decode_entities(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn inline_declarations(attrs: &mut Attrs) {
    css::apply_inline_only(attrs);
}

struct Scene {
    nodes: Vec<Element>,
    ids: HashMap<String, usize>,
    // Only installed by the host for a top-level inline tree. A downloaded
    // image is inert and cannot load further documents or access host IDs.
    external: HashMap<usize, (std::rc::Rc<Scene>, usize)>,
}
impl Scene {
    fn parse(text: &str, styles: &[Presentation]) -> Result<Self, String> {
        Self::parse_with_viewport(text, styles, (None, None))
    }
    fn parse_with_viewport(
        text: &str,
        styles: &[Presentation],
        requested_size: (Option<u32>, Option<u32>),
    ) -> Result<Self, String> {
        let mut nodes: Vec<Element> = Vec::new();
        let mut parents: Vec<Option<usize>> = Vec::new();
        let mut prev_sib: Vec<Option<usize>> = Vec::new();
        let mut last_child: Vec<Option<usize>> = Vec::new();
        let mut has_char_data: Vec<bool> = Vec::new();
        let mut style_blocks: Vec<css::StyleBlock> = Vec::new();
        let mut style_budget = css::MAX_STYLE_BYTES;
        let mut stack: Vec<usize> = Vec::new();
        let mut ids = HashMap::new();
        let mut remaining = text;
        let mut attr_count = 0;
        let mut elem_count = 0usize;
        while let Some((before, tail)) = remaining.split_once('<') {
            if !before.is_empty()
                && let Some(&p) = stack.last()
            {
                has_char_data[p] = true;
                if matches!(nodes[p].name.as_str(), "text" | "tspan") {
                    if nodes.len() >= 65536 {
                        return Err("SVG structural limit exceeded".into());
                    }
                    let content = if before.contains('&') {
                        decode_entities(before)
                    } else {
                        before.to_owned()
                    };
                    let index = nodes.len();
                    let cost = before.len();
                    nodes.push(Element {
                        dom_id: None,
                        name: String::from("#text"),
                        attrs: Vec::new(),
                        text: content,
                        end: index + 1,
                        css: Presentation::default(),
                        cost,
                    });
                    parents.push(Some(p));
                    prev_sib.push(None);
                    last_child.push(None);
                    has_char_data.push(false);
                }
            }
            remaining = &remaining[remaining.len() - tail.len() - 1..];
            if remaining.starts_with("<!--") {
                let Some((_, rest)) = remaining.split_once("-->") else {
                    break;
                };
                remaining = rest;
                continue;
            }
            if remaining.starts_with("<![CDATA[") {
                let Some((cdata, rest)) = remaining[9..].split_once("]]>") else {
                    break;
                };
                if !cdata.is_empty()
                    && let Some(&p) = stack.last()
                {
                    has_char_data[p] = true;
                    if matches!(nodes[p].name.as_str(), "text" | "tspan") {
                        if nodes.len() >= 65536 {
                            return Err("SVG structural limit exceeded".into());
                        }
                        let index = nodes.len();
                        nodes.push(Element {
                            dom_id: None,
                            name: String::from("#text"),
                            attrs: Vec::new(),
                            text: cdata.to_owned(),
                            end: index + 1,
                            css: Presentation::default(),
                            cost: cdata.len(),
                        });
                        parents.push(Some(p));
                        prev_sib.push(None);
                        last_child.push(None);
                        has_char_data.push(false);
                    }
                }
                remaining = rest;
                continue;
            }
            let Some(end) = find_tag_close(remaining) else {
                break;
            };
            let tag = remaining[1..end].trim();
            remaining = &remaining[end + 1..];
            if tag.starts_with(['!', '?']) || tag.is_empty() {
                continue;
            }
            if let Some(close) = tag.strip_prefix('/') {
                let name = close.trim().rsplit(':').next().unwrap_or("");
                if let Some(index) = stack
                    .iter()
                    .rposition(|&id| nodes[id].name.eq_ignore_ascii_case(name))
                {
                    let n = nodes.len();
                    for id in stack.drain(index..) {
                        nodes[id].end = n;
                    }
                    if stack.is_empty() {
                        break;
                    }
                }
                continue;
            }
            let single = tag.ends_with('/');
            let clean = tag.trim_end_matches('/').trim();
            let (key, body) = clean.split_once(char::is_whitespace).unwrap_or((clean, ""));
            let name = key.rsplit(':').next().unwrap_or("").to_ascii_lowercase();
            if nodes.is_empty() && name != "svg" {
                continue;
            }
            if stack.len() > 256 || nodes.len() >= 65536 || tag.len() > 4 * 1024 * 1024 {
                return Err("SVG structural limit exceeded".into());
            }
            let mut attrs = parse_xml_attrs(body);
            for (_, v) in &mut attrs {
                if v.contains('&') {
                    *v = decode_entities(v);
                }
            }
            let index = nodes.len();
            if let Some(id) = get_attr(&attrs, "id") {
                ids.entry(id.to_owned()).or_insert(index);
            }
            attr_count += attrs.len();
            if attr_count > 262144 {
                return Err("too many SVG attributes".into());
            }
            let parent = stack.last().copied();
            let prev = parent.and_then(|p| last_child[p]);
            if let Some(p) = parent {
                last_child[p] = Some(index);
            }
            let is_style_elem = name == "style";
            nodes.push(Element {
                dom_id: None,
                name,
                attrs,
                text: String::new(),
                end: index + 1,
                css: styles.get(elem_count).cloned().unwrap_or_default(),
                cost: tag.len(),
            });
            parents.push(parent);
            prev_sib.push(prev);
            last_child.push(None);
            has_char_data.push(false);
            elem_count += 1;
            if is_style_elem && !single {
                let raw_css = css::read_style_block(&mut remaining, &mut style_budget);
                if !raw_css.is_empty() {
                    has_char_data[index] = true;
                }
                let in_foreign = stack.iter().any(|&p| nodes[p].name == "foreignobject");
                if !in_foreign
                    && css::is_css_style_type(&nodes[index].attrs)
                    && !raw_css.trim().is_empty()
                {
                    style_blocks.push(css::StyleBlock {
                        media: get_attr(&nodes[index].attrs, "media").map(str::to_owned),
                        css: raw_css,
                    });
                }
            } else if !single {
                stack.push(index);
            } else if index == 0 {
                break;
            }
        }
        if nodes.is_empty() {
            return Err("Missing SVG root".into());
        }
        let len = nodes.len();
        for id in stack {
            nodes[id].end = len;
        }
        css::apply_stylesheets_and_inline(
            &mut nodes,
            &parents,
            &prev_sib,
            &has_char_data,
            &style_blocks,
            requested_size,
            &mut attr_count,
        )?;
        Ok(Self { nodes, ids, external: HashMap::new() })
    }
    fn children(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        let mut next = id + 1;
        std::iter::from_fn(move || {
            if next >= self.nodes[id].end {
                return None;
            }
            let i = next;
            next = self.nodes[i].end;
            Some(i)
        })
    }
    fn fragment(&self, node: &Element, attr: &str, name: &str) -> Option<usize> {
        let id = *self.ids.get(node.link(attr)?)?;
        (self.nodes[id].name == name).then_some(id)
    }
}

struct Budget {
    commands: usize,
    source: usize,
    samples: usize,
    layers: usize,
    active: Vec<(*const Scene, usize)>,
}
impl Budget {
    fn new() -> Self {
        Self {
            commands: 65536,
            source: 24 << 20,
            samples: 160 << 20,
            layers: 12 << 20,
            active: Vec::new(),
        }
    }
    fn spend(&mut self, amount: usize) -> bool {
        let ok = self.samples >= amount;
        self.samples = self.samples.saturating_sub(amount);
        ok
    }
}

pub(super) fn root_intrinsic_dimensions(bytes: &[u8]) -> Option<(bool, bool)> {
    if bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let scene = Scene::parse(text, &[]).ok()?;
    Some(scene_intrinsic_dimensions(&scene))
}

fn scene_intrinsic_dimensions(scene: &Scene) -> (bool, bool) {
    let Some(root) = scene.nodes.first() else {
        return (true, true);
    };
    if geometry::view_box(root).is_none() {
        return (true, true);
    }
    let is_definite = |val: Option<&str>| -> bool {
        let Some(v) = val.map(str::trim) else {
            return false;
        };
        !v.is_empty()
            && !v.ends_with('%')
            && !v.eq_ignore_ascii_case("auto")
            && parse_svg_len(v).is_some_and(|n| n.is_finite() && n > 0.0)
    };
    (
        is_definite(root.attr("width")),
        is_definite(root.attr("height")),
    )
}

pub(super) fn decode_with_intrinsic(bytes: &[u8]) -> Result<(RgbaImage, (bool, bool)), String> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("SVG input is too large".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "SVG is not valid UTF-8")?;
    let scene = Scene::parse_with_viewport(text, &[], (None, None))?;
    let flags = scene_intrinsic_dimensions(&scene);
    Ok((rasterize(&scene, None, None, [20, 22, 28, 255]), flags))
}

pub(super) fn decode(
    bytes: &[u8],
    width: Option<u32>,
    height: Option<u32>,
    color: [u8; 4],
    styles: &[Presentation],
) -> Result<RgbaImage, String> {
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("SVG input is too large".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "SVG is not valid UTF-8")?;
    let scene = Scene::parse_with_viewport(text, styles, (width, height))?;
    Ok(rasterize(&scene, width, height, color))
}
fn rasterize(scene: &Scene, width: Option<u32>, height: Option<u32>, color: [u8; 4]) -> RgbaImage {
    let root = &scene.nodes[0];
    let vb = geometry::view_box(root);
    let initial = vb.unwrap_or([0., 0., 64., 64.]);
    let w = root.length("width", initial[2], initial[2]).max(1.);
    let h = root.length("height", initial[3], initial[3]).max(1.);
    let vw = width.unwrap_or(w.round() as u32).clamp(1, 2048);
    let vh = height.unwrap_or(h.round() as u32).clamp(1, 2048);
    let rect = vb.unwrap_or([0., 0., w, h]);
    let mut out = RgbaImage::new(vw, vh);
    let mut style = SvgStyle {
        color,
        ..Default::default()
    };
    style.transform = geometry::viewport(root, rect, vw as f32, vh as f32);
    style.viewport = (rect[2], rect[3]);
    scene.render(0, &style, &mut out, &mut Budget::new(), Mode::Normal);
    out
}

fn transform_paths(paths: &mut Paths, transform: Affine2D) {
    for (pts, _) in paths.iter_mut() {
        for p in pts.iter_mut() {
            *p = transform.apply(p.0, p.1);
        }
        pts.retain(|p| p.0.is_finite() && p.1.is_finite());
    }
    paths.retain(|(pts, _)| pts.len() >= 2);
}

fn transformed_shape_paths(e: &Element, state: &SvgStyle) -> Option<(Paths, [f32; 4])> {
    let mut paths = geometry::shape(e, state);
    if paths.is_empty() {
        return None;
    }
    let bounds = geometry::bounds(&paths);
    transform_paths(&mut paths, state.transform);
    if paths.is_empty() {
        None
    } else {
        Some((paths, bounds))
    }
}

fn transformed_stroke_width(state: &SvgStyle) -> f32 {
    (state.stroke_width * state.transform.avg_scale()).max(0.75)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Reference,
    Clip,
    Mask,
}
impl Scene {
    fn render(
        &self,
        id: usize,
        parent: &SvgStyle,
        dst: &mut RgbaImage,
        b: &mut Budget,
        mode: Mode,
    ) {
        let e = &self.nodes[id];
        if b.commands == 0 || b.samples == 0 {
            return;
        }
        b.commands -= 1;
        if b.source < e.cost {
            b.source = 0;
            return;
        }
        b.source -= e.cost;
        let key = (std::ptr::from_ref(self), id);
        if e.css.hidden || b.active.len() >= 48 || b.active.contains(&key) {
            return;
        }
        let mut state = apply_style_attrs(parent, &e.attrs, &e.css);
        if hit::is_display_contents(e) {
            // CSS Display 3 Appendix B: only <g>, <use>, <a>, <tspan>, and nested <svg>
            // unbox their contents; all other SVG elements with `display: contents` act as `none`.
            if !hit::is_contents_unboxable(e, id) {
                return;
            }
            // Boxless `display: contents` elements do not apply box-level effects
            // (`opacity`, `transform`, `clip-path`, `mask`, `filter`, or nested `<svg>` viewport).
            state.opacity = 1.0;
            state.transform = parent.transform;
            b.active.push(key);
            self.content(id, &state, dst, b, mode);
            b.active.pop();
            return;
        }
        if state.opacity <= 0. || state.transform.m.iter().any(|x| !x.is_finite()) {
            return;
        }
        let (w, h) = state.viewport;
        let mut vp_clip: Option<(Affine2D, f32, f32)> = None;
        if e.name == "svg" && id != 0 {
            state.transform = state
                .transform
                .translated(e.length("x", w, 0.), e.length("y", h, 0.));
            let (nw, nh) = (e.length("width", w, w), e.length("height", h, h));
            if nw <= 0. || nh <= 0. {
                return;
            }
            if hit::nested_svg_clips_viewport(e) {
                vp_clip = Some((state.transform, nw, nh));
            }
            let vb = geometry::view_box(e).unwrap_or([0., 0., nw, nh]);
            state.transform = state.transform.then(geometry::viewport(e, vb, nw, nh));
            state.viewport = (vb[2], vb[3]);
        }
        let clip = self.fragment(e, "clip-path", "clippath");
        let mask = self.fragment(e, "mask", "mask");
        let blur = self.blur_sigma(e, &state, b);
        let opacity = state.opacity;
        state.opacity = 1.;
        b.active.push(key);
        if clip.is_none() && mask.is_none() && blur.is_none() && vp_clip.is_none() && opacity >= 1. {
            self.content(id, &state, dst, b, mode);
        } else {
            let n = (dst.width * dst.height) as usize;
            let pixels = if clip.is_some() || mask.is_some() || blur.is_some() {
                n * 2
            } else {
                n
            };
            if pixels <= b.layers && b.spend(pixels * 3) {
                b.layers -= pixels;
                let mut layer = RgbaImage::new(dst.width, dst.height);
                self.content(id, &state, &mut layer, b, mode);
                if let Some(sigma) = blur {
                    effects::blur(&mut layer, sigma, b)
                }
                for (reference, stencil) in [(clip, Mode::Clip), (mask, Mode::Mask)] {
                    if let Some(ref_id) = reference {
                        let mut mat = RgbaImage::new(dst.width, dst.height);
                        let mut base = SvgStyle {
                            transform: state.transform,
                            viewport: state.viewport,
                            ..Default::default()
                        };
                        let attr = if stencil == Mode::Clip {
                            "clipPathUnits"
                        } else {
                            "maskContentUnits"
                        };
                        if self.nodes[ref_id].attr(attr) == Some("objectBoundingBox") {
                            let bounds = geometry::bounds(&geometry::shape(e, &state));
                            if bounds.iter().all(|v| v.is_finite()) {
                                let [x, y, width, height] = bounds;
                                base.transform = base.transform.then(Affine2D {
                                    m: [width, 0., 0., height, x, y],
                                });
                                base.viewport = (1., 1.);
                            }
                        }
                        self.render(ref_id, &base, &mut mat, b, stencil);
                        let lum = stencil == Mode::Mask
                            && self.nodes[ref_id].attr("mask-type") != Some("alpha");
                        effects::mask(&mut layer, &mat, lum);
                    }
                }
                if let Some((vp_xf, nw, nh)) = vp_clip
                    && let Some(inv) = vp_xf.inverse()
                {
                    for py in 0..layer.height {
                        for px in 0..layer.width {
                            let (lx, ly) = inv.apply(px as f32 + 0.5, py as f32 + 0.5);
                            if lx < 0.0 || lx > nw || ly < 0.0 || ly > nh {
                                let off = ((py * layer.width + px) * 4) as usize;
                                layer.data[off..off + 4].fill(0);
                            }
                        }
                    }
                }
                effects::composite(dst, &layer, opacity);
                b.layers += pixels;
            }
        }
        b.active.pop();
    }
    fn content(
        &self,
        id: usize,
        state: &SvgStyle,
        dst: &mut RgbaImage,
        b: &mut Budget,
        mode: Mode,
    ) {
        let e = &self.nodes[id];
        let clip = mode == Mode::Clip;
        match e.name.as_str() {
            "#text" | "defs" | "title" | "desc" | "metadata" | "pattern" | "filter" | "style"
            | "script" | "lineargradient" | "radialgradient" => {}
            "mask" if mode != Mode::Mask => {}
            "clippath" if !clip => {}
            "symbol" if mode != Mode::Reference => {}
            "use" => {
                let (scene, next) = if let Some(&local) = e.href().and_then(|h| self.ids.get(h)) {
                    (self, local)
                } else if let Some((other, target)) = self.external.get(&id) {
                    (other.as_ref(), *target)
                } else {
                    return;
                };
                let target = &scene.nodes[next];
                let (w, h) = state.viewport;
                let mut base = state.clone();
                base.transform = base
                    .transform
                    .translated(e.length("x", w, 0.), e.length("y", h, 0.));
                if (target.name == "symbol" || (target.name == "svg" && next == 0))
                    && let Some(vb) = geometry::view_box(target)
                {
                    let (width, height) = (e.length("width", w, w), e.length("height", h, h));
                    if width <= 0. || height <= 0. {
                        return;
                    }
                    base.transform = base
                        .transform
                        .then(geometry::viewport(target, vb, width, height));
                    base.viewport = (vb[2], vb[3]);
                }
                scene.render(
                    next,
                    &base,
                    dst,
                    b,
                    if clip { Mode::Clip } else { Mode::Reference },
                );
            }
            "image" if !clip => self.image(e, state, dst, b),
            "text" => self.text(id, state, dst, b, clip),
            "foreignobject" if !clip => self.foreign(id, state, dst, b),
            "path" | "line" | "rect" | "circle" | "ellipse" | "polyline" | "polygon" => {
                self.shape(e, state, dst, b, clip)
            }
            _ => {
                let next = if clip { Mode::Clip } else { Mode::Normal };
                for child in self.children(id) {
                    if b.commands == 0 || b.samples == 0 || b.source == 0 {
                        break;
                    }
                    self.render(child, state, dst, b, next)
                }
            }
        }
    }
    fn shape(
        &self,
        e: &Element,
        state: &SvgStyle,
        dst: &mut RgbaImage,
        b: &mut Budget,
        clip: bool,
    ) {
        let mut paths = geometry::shape(e, state);
        if paths.is_empty() {
            return;
        }
        let bounds = geometry::bounds(&paths);
        let need_stroke = !clip
            && state.stroke_width > 0.
            && state.stroke_alpha > 0.
            && (state.stroke_link.is_some() || state.stroke.is_some_and(|c| c[3] > 0));
        // Split stroke dashes in the shape's original user coordinate system before
        // applying transforms so nonuniform scales (e.g. `scale(2, 1)`) scale each
        // dash along its actual direction instead of distorting lengths by `avg_scale`.
        let dashed_raw = if need_stroke && !state.stroke_dasharray.is_empty() {
            let mut segs = dash_subpaths(
                &paths,
                &state.stroke_dasharray,
                state.stroke_dashoffset,
                state.stroke_linecap != StrokeLineCap::Butt,
            );
            transform_paths(&mut segs, state.transform);
            Some(segs)
        } else {
            None
        };
        transform_paths(&mut paths, state.transform);
        if paths.is_empty() {
            return;
        }
        let [_, _, dx, dy] = geometry::bounds(&paths);
        let rows = (dy.min(dst.height as f32).ceil() as usize) + 1;
        let points = paths.iter().map(|(p, _)| p.len()).sum::<usize>();
        if !b.spend(rows.saturating_mul(points + dst.width as usize)) {
            return;
        }
        if e.name != "line" {
            let even = if clip {
                e.attr("clip-rule") == Some("evenodd") || state.fill_rule_evenodd
            } else {
                state.fill_rule_evenodd
            };
            if clip {
                rasterize_fill(dst, &paths, |_, _| [255; 4], even);
                return;
            }
            if let Some(fill) = self.gradient(state.fill_link.as_deref(), state, bounds, b) {
                rasterize_fill(
                    dst,
                    &paths,
                    |x, y| apply_alpha(fill.sample(x, y), state.fill_alpha),
                    even,
                );
            } else if let Some(color) = state.fill
                && color[3] > 0
            {
                let c = apply_alpha(color, state.fill_alpha);
                rasterize_fill(dst, &paths, |_, _| c, even);
            }
        }
        if need_stroke {
            let sw = transformed_stroke_width(state);
            let diagonal =
                (dx + sw + 3.).min(dst.width as f32) * (dy + sw + 3.).min(dst.height as f32);
            if !b.spend(diagonal as usize) {
                return;
            }
            let stroke_paths: &[(Vec<(f32, f32)>, bool)] = dashed_raw.as_deref().unwrap_or(&paths);
            if let Some(brush) = self.gradient(state.stroke_link.as_deref(), state, bounds, b) {
                rasterize_stroke(
                    dst,
                    stroke_paths,
                    |x, y| apply_alpha(brush.sample(x, y), state.stroke_alpha),
                    sw,
                    state.stroke_linecap,
                    &mut b.samples,
                );
            } else if let Some(color) = state.stroke {
                let c = apply_alpha(color, state.stroke_alpha);
                rasterize_stroke(
                    dst,
                    stroke_paths,
                    |_, _| c,
                    sw,
                    state.stroke_linecap,
                    &mut b.samples,
                );
            }
        }
    }
}
