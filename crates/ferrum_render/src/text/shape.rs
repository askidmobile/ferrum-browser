//! A single horizontal run iterator for layout, painting and caret movement.
//! Cache keys include the selected face and its variable instance. Exposing
//! a newly loaded web face invalidates family selection and word widths.
use super::{FontSystem, FxMap, GlyphCacheKey, GlyphStore, arabic};
use crate::ttf::{
    RasterizedGlyph,
    opentype::{self, Offset, Pair},
};
use ferrum_css::FontFeatures;
use std::sync::Arc;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct StyleKey {
    width: u16,
    variations: ferrum_css::FontVariations,
    family: u16,
    size: u32,
    weight: u16,
    italic: bool,
    spacing: u32,
    kern: bool,
    liga: bool,
    rtl: u8,
}
#[derive(Clone, Copy)]
pub(crate) struct Run<'a> {
    pub family: &'a str,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub spacing: f32,
    pub features: FontFeatures,
    pub rtl: Option<bool>,
    /// Text already in visual order (`unicode-bidi: bidi-override`): paint as-is without
    /// running the bidi algorithm or contextual reordering again.
    pub visual: bool,
}
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Face {
    variations: ferrum_css::FontVariations,
    slot: u16,
    weight: u16,
    italic: bool,
}
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct Shape {
    face: Face,
    id: u32,
}

struct Word {
    width: f32,
    places: Option<Box<[Placement]>>,
}

#[derive(Default)]
pub(super) struct Cache {
    families: FxMap<String, u16>,
    pub(super) primary_slots: FxMap<(u16, u16, bool), Option<(u16, u16, bool)>>,
    glyphs: FxMap<(u16, u16, bool, u16, char, char), Shape>,
    words: FxMap<StyleKey, FxMap<Box<str>, Word>>,
    positions: usize,
    word_count: usize,
    advances: FxMap<Shape, f32>,
    pairs: FxMap<(Face, u16, u16, u16), Pair>,
}
impl Cache {
    pub(super) fn invalidate(&mut self) {
        self.families.clear();
        self.primary_slots.clear();
        self.glyphs.clear();
        self.clear_words();
    }
    fn clear_words(&mut self) {
        self.words.clear();
        self.word_count = 0;
        self.positions = 0;
    }
    fn store(&mut self, key: StyleKey, text: &str, width: f32, places: Option<Box<[Placement]>>) {
        let n = places.as_ref().map_or(0, |p| p.len());
        if self.word_count >= 32768 || self.words.len() >= 2048 || self.positions + n > 524288 {
            self.clear_words();
        }
        self.positions += n;
        let collection = self.words.entry(key).or_default();
        if let Some(w) = collection.get_mut(text) {
            *w = Word { width, places };
        } else {
            collection.insert(text.into(), Word { width, places });
            self.word_count += 1;
        }
    }
    pub(super) fn family(&mut self, name: &str) -> u16 {
        if let Some(&id) = self.families.get(name) {
            return id;
        }
        if name.len() > 1024 {
            return u16::MAX;
        }
        if self.families.len() >= 512 {
            self.invalidate();
        }
        let id = self.families.len() as u16;
        self.families.insert(name.to_owned(), id);
        id
    }
}
impl Shape {
    fn key(self, size: f32) -> GlyphCacheKey {
        GlyphCacheKey {
            variations: self.face.variations,
            font_slot: self.face.slot,
            glyph_or_char: self.id,
            size_q4: (size.clamp(4., 256.) * 4.).round() as u16,
            weight: self.face.weight,
            italic: self.face.italic,
        }
    }
    fn real(self) -> bool {
        self.face.slot != u16::MAX
    }
}
impl FontSystem {
    fn choose_char_for(&mut self, ch: char, source_ch: char, run: Run<'_>) -> Shape {
        if let Some((slot, weight, italic)) = self.resolve_slot_for(
            run.family,
            run.weight,
            run.italic,
            run.features.width_key(),
            Some(source_ch),
            Some(ch),
        ) {
            let gid = self.store.fonts[slot as usize].glyph_index(ch);
            if gid != 0 || ch == ' ' {
                return Shape {
                    face: Face {
                        variations: run.features.axes(),
                        slot,
                        weight,
                        italic,
                    },
                    id: gid as u32,
                };
            }
        }
        if let Some((slot, gid)) = self.resolve_script_fallback(ch, run.weight) {
            return Shape {
                face: Face {
                    variations: Default::default(),
                    slot,
                    weight: 0,
                    italic: false,
                },
                id: gid as u32,
            };
        }
        if source_ch != ch
            && let Some((slot, weight, italic)) = self.resolve_slot_for(
                run.family,
                run.weight,
                run.italic,
                run.features.width_key(),
                Some(source_ch),
                Some(source_ch),
            )
        {
            let gid = self.store.fonts[slot as usize].glyph_index(source_ch);
            if gid != 0 {
                return Shape {
                    face: Face {
                        variations: run.features.axes(),
                        slot,
                        weight,
                        italic,
                    },
                    id: gid as u32,
                };
            }
        }
        Shape {
            face: Face {
                variations: Default::default(),
                slot: u16::MAX,
                weight: 0,
                italic: false,
            },
            id: ch as u32,
        }
    }
    fn shape_for(&mut self, ch: char, family: u16, run: Run<'_>) -> Shape {
        self.shape_for_source(ch, ch, family, run)
    }
    fn shape_for_source(
        &mut self,
        ch: char,
        source_ch: char,
        family: u16,
        run: Run<'_>,
    ) -> Shape {
        if family == u16::MAX {
            return self.choose_char_for(ch, source_ch, run);
        }
        let k = (
            family,
            run.weight,
            run.italic,
            run.features.width_key(),
            ch,
            source_ch,
        );
        if let Some(mut g) = self.shaping.glyphs.get(&k).copied() {
            // CSS variation settings do not change cmap or font selection,
            // but do change advances, kerning and the rasterized outline.
            if g.face.weight != 0 {
                g.face.variations = run.features.axes();
            }
            return g;
        }
        let shape = self.choose_char_for(ch, source_ch, run);
        if self.shaping.glyphs.len() >= 32768 {
            self.shaping.glyphs.clear();
        }
        self.shaping.glyphs.insert(k, shape);
        shape
    }
    pub fn get_glyph(
        &mut self,
        ch: char,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
    ) -> Arc<RasterizedGlyph> {
        let id = self.shaping.family(family);
        let shape = self.shape_for(
            ch,
            id,
            Run {
                family,
                size: size_px,
                weight,
                italic,
                spacing: 0.,
                features: FontFeatures::default(),
                rtl: None,
                visual: false,
            },
        );
        self.store.raster(shape.key(size_px))
    }
    fn advance(&mut self, shape: Shape, size: f32, scale: f32) -> f32 {
        if shape.real() {
            if let Some(&units) = self.shaping.advances.get(&shape) {
                return units * scale;
            }
            let face = shape.face;
            let font = &self.store.fonts[face.slot as usize];
            if let Some(units) =
                font.advance_units(shape.id as u16, face.weight, face.italic, face.variations)
            {
                if self.shaping.advances.len() >= 32768 {
                    self.shaping.advances.clear();
                }
                self.shaping.advances.insert(shape, units);
                return units * scale;
            }
        }
        self.store.raster(shape.key(size)).advance_width
    }
    fn pair(&mut self, a: Shape, b: Shape, script: u16, skip: u64) -> Pair {
        let f = a.face;
        let k = (f, a.id as u16, b.id as u16, script);
        if skip == 0
            && let Some(&v) = self.shaping.pairs.get(&k)
        {
            return v;
        }
        let v = self.store.fonts[f.slot as usize].positioning_with_axes(
            k.1,
            k.2,
            script,
            f.weight,
            f.italic,
            f.variations,
            skip,
        );
        if skip == 0 {
            if self.shaping.pairs.len() >= 32768 {
                self.shaping.pairs.clear();
            }
            self.shaping.pairs.insert(k, v);
        }
        v
    }
    fn style_key(&mut self, run: Run<'_>) -> StyleKey {
        StyleKey {
            width: run.features.width_key(),
            variations: run.features.axes(),
            family: self.shaping.family(run.family),
            size: run.size.to_bits(),
            weight: run.weight,
            italic: run.italic,
            spacing: run.spacing.to_bits(),
            kern: run.features.kerning_enabled(),
            liga: run.features.ligatures_enabled(run.spacing),
            rtl: match (run.visual, run.rtl) {
                (true, _) => 3,
                (false, None) => 0,
                (false, Some(false)) => 1,
                (false, Some(true)) => 2,
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Cluster {
    glyph: Shape,
    logical_start: usize,
    units: usize,
    rtl: bool,
    scale: f32,
    advance: f32,
    offset: Offset,
    visible: bool,
    script: u16,
}
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub x: f32,
    pub y: f32,
    pub pen: f32,
    pub advance: f32,
    pub logical_start: usize,
    pub count: usize,
    pub rtl: bool,
    pub visible: bool,
    key: GlyphCacheKey,
}
impl Placement {
    #[inline]
    pub fn with_raster<R>(self, store: &mut GlyphStore, f: impl FnOnce(&RasterizedGlyph) -> R) -> R {
        store.raster_with(self.key, f)
    }

    #[inline]
    pub fn raster_arc(self, store: &mut GlyphStore) -> Arc<RasterizedGlyph> {
        store.raster(self.key)
    }
}
#[inline]
fn is_thai_above_mark(ch: char) -> bool {
    matches!(ch, '\u{0E31}' | '\u{0E34}'..='\u{0E37}' | '\u{0E47}' | '\u{0E4D}')
}

#[inline]
fn is_thai_tone_or_top_mark(ch: char) -> bool {
    matches!(ch, '\u{0E48}'..='\u{0E4C}')
}

#[inline]
fn is_thai_below_mark(ch: char) -> bool {
    matches!(ch, '\u{0E38}'..='\u{0E3A}')
}

impl FontSystem {
    fn walk(
        &mut self,
        text: &str,
        run: Run<'_>,
        key: StyleKey,
        output: impl FnMut(&mut GlyphStore, Placement),
    ) -> f32 {
        if run.size <= 0.1 || !run.size.is_finite() || text.is_empty() {
            return 0.;
        }
        if run.visual {
            if arabic::needs_arabic_shaping(text) {
                self.walk_bidi(text, run, key, output)
            } else {
                self.walk_ltr(text, run, key, output)
            }
        } else if arabic::needs_bidi_or_shaping(text, run.rtl) {
            self.walk_bidi(text, run, key, output)
        } else {
            self.walk_ltr(text, run, key, output)
        }
    }

    fn walk_ltr(
        &mut self,
        text: &str,
        run: Run<'_>,
        key: StyleKey,
        mut output: impl FnMut(&mut GlyphStore, Placement),
    ) -> f32 {
        let mut pen = 0.;
        let mut emit = |store: &mut GlyphStore, c: Cluster| {
            let advance = c.advance + c.offset.advance * c.scale;
            output(
                store,
                Placement {
                    key: c.glyph.key(run.size),
                    x: pen + c.offset.x * c.scale,
                    y: -c.offset.y * c.scale,
                    pen,
                    advance,
                    logical_start: c.logical_start,
                    count: c.units,
                    rtl: c.rtl,
                    visible: c.visible,
                },
            );
            pen += advance;
        };
        let mut pending: Option<Cluster> = None;
        let mut skip = 0;
        let mut written_script = 1;
        let mut prev_thai_above = false;
        let mut logical_pos = 0usize;
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            let control = matches!(ch, '\t' | '\r' | '\n');
            let mut g = self.shape_for(if control { ' ' } else { ch }, key.family, run);
            let script = opentype::script(ch);
            if script != 1 {
                written_script = script;
            }
            let mut count = 1;
            let (scale, upem) = if g.real() {
                let slot = g.face.slot as usize;
                if !control
                    && !chars.as_str().is_empty()
                    && self.store.fonts[slot].starts_ligature(g.id as u16, written_script, key.liga)
                {
                    let mut lookahead = [g.id as u16; 16];
                    let mut n = 1;
                    for next in chars.clone().take(lookahead.len() - 1) {
                        if matches!(next, '\r' | '\n' | '\t') {
                            break;
                        }
                        let rhs = self.shape_for(next, key.family, run);
                        if rhs.face != g.face {
                            break;
                        }
                        lookahead[n] = rhs.id as u16;
                        n += 1;
                    }
                    if let Some((gid, consumed)) =
                        self.store.fonts[slot].ligature(&lookahead[..n], written_script, key.liga)
                    {
                        g.id = gid as u32;
                        count = consumed;
                        for _ in 1..consumed {
                            chars.next();
                        }
                    }
                }
                let font = &self.store.fonts[slot];
                (font.scale_for_pixel_height(run.size), font.units_per_em as f32)
            } else {
                (1., 2048.)
            };
            let next_ch = chars.clone().next();
            let thai_lift = if is_thai_tone_or_top_mark(ch)
                && (prev_thai_above || next_ch == Some('\u{0E33}'))
            {
                0.20 * upem
            } else {
                0.0
            };
            if is_thai_above_mark(ch) {
                prev_thai_above = true;
            } else if !is_thai_tone_or_top_mark(ch) && !is_thai_below_mark(ch) {
                prev_thai_above = false;
            }
            let raw_advance = self.advance(g, run.size, scale);
            let advance = match ch {
                '\n' | '\r' => 0.,
                '\t' => raw_advance * 4. + run.spacing,
                _ if raw_advance == 0. && !control && ch != ' ' => 0.,
                _ => raw_advance + run.spacing * count as f32,
            };
            let mut current = Cluster {
                glyph: g,
                logical_start: logical_pos,
                units: count,
                rtl: false,
                scale,
                advance,
                offset: Offset::default(),
                visible: !control,
                script: written_script,
            };
            logical_pos += count;
            if let Some(mut prev) = pending.take() {
                if key.kern && prev.visible && !control && g.real() && prev.glyph.face == g.face {
                    let mask = if prev.script == 1 {
                        written_script
                    } else {
                        prev.script
                    };
                    let pair = self.pair(prev.glyph, g, mask, skip);
                    prev.offset.x += pair.left.x;
                    prev.offset.y += pair.left.y;
                    prev.offset.advance += pair.left.advance;
                    current.offset = pair.right;
                    skip = pair.skip;
                } else {
                    skip = 0;
                }
                emit(&mut self.store, prev);
            }
            current.offset.y += thai_lift;
            pending = Some(current);
        }
        if let Some(c) = pending {
            emit(&mut self.store, c);
        }
        pen.max(0.)
    }

    fn walk_bidi(
        &mut self,
        text: &str,
        run: Run<'_>,
        key: StyleKey,
        mut output: impl FnMut(&mut GlyphStore, Placement),
    ) -> f32 {
        let visual = if run.visual {
            arabic::shape_visual_without_reorder(text)
        } else {
            arabic::shape_and_reorder(text, run.rtl)
        };
        let mut pen = 0.;
        let mut emit = |store: &mut GlyphStore, c: Cluster| {
            let advance = c.advance + c.offset.advance * c.scale;
            output(
                store,
                Placement {
                    key: c.glyph.key(run.size),
                    x: pen + c.offset.x * c.scale,
                    y: -c.offset.y * c.scale,
                    pen,
                    advance,
                    logical_start: c.logical_start,
                    count: c.units,
                    rtl: c.rtl,
                    visible: c.visible,
                },
            );
            pen += advance;
        };
        let mut pending: Option<Cluster> = None;
        let mut skip = 0;
        let mut written_script = 1;
        let mut prev_thai_above = false;
        for idx in 0..visual.len() {
            let vc = visual[idx];
            let ch = vc.ch;
            let control = matches!(ch, '\t' | '\r' | '\n');
            let g = self.shape_for_source(
                if control { ' ' } else { ch },
                if control { ' ' } else { vc.source_ch },
                key.family,
                run,
            );
            let script = opentype::script(ch);
            if script != 1 {
                written_script = script;
            }
            let (scale, upem) = if g.real() {
                let font = &self.store.fonts[g.face.slot as usize];
                (font.scale_for_pixel_height(run.size), font.units_per_em as f32)
            } else {
                (1., 2048.)
            };
            let next_ch = visual.get(idx + 1).map(|v| v.ch);
            let thai_lift = if is_thai_tone_or_top_mark(ch)
                && (prev_thai_above || next_ch == Some('\u{0E33}'))
            {
                0.20 * upem
            } else {
                0.0
            };
            if is_thai_above_mark(ch) {
                prev_thai_above = true;
            } else if !is_thai_tone_or_top_mark(ch) && !is_thai_below_mark(ch) {
                prev_thai_above = false;
            }
            let raw_advance = self.advance(g, run.size, scale);
            let advance = match ch {
                '\n' | '\r' => 0.,
                '\t' => raw_advance * 4. + run.spacing,
                _ if raw_advance == 0. && !control && ch != ' ' => 0.,
                _ => raw_advance + run.spacing * vc.count as f32,
            };
            let mut current = Cluster {
                glyph: g,
                logical_start: vc.logical_start,
                units: vc.count,
                rtl: vc.rtl,
                scale,
                advance,
                offset: Offset::default(),
                visible: !control,
                script: written_script,
            };
            if let Some(mut prev) = pending.take() {
                if key.kern && prev.visible && !control && g.real() && prev.glyph.face == g.face {
                    let mask = if prev.script == 1 {
                        written_script
                    } else {
                        prev.script
                    };
                    let pair = self.pair(prev.glyph, g, mask, skip);
                    prev.offset.x += pair.left.x;
                    prev.offset.y += pair.left.y;
                    prev.offset.advance += pair.left.advance;
                    current.offset = pair.right;
                    skip = pair.skip;
                } else {
                    skip = 0;
                }
                emit(&mut self.store, prev);
            }
            current.offset.y += thai_lift;
            pending = Some(current);
        }
        if let Some(c) = pending {
            emit(&mut self.store, c);
        }
        pen.max(0.)
    }

    /// Iterates shaped glyph placements for `text`, borrowing `shaping.words`
    /// immutably alongside `&mut GlyphStore` on cache hits (zero `Arc` atomic ops).
    pub(crate) fn place(
        &mut self,
        text: &str,
        run: Run<'_>,
        mut output: impl FnMut(&mut GlyphStore, Placement),
    ) -> f32 {
        let key = self.style_key(run);
        if text.len() > 256 || key.family == u16::MAX {
            return self.walk(text, run, key, output);
        }
        if let Some(word) = self
            .shaping
            .words
            .get(&key)
            .and_then(|words| words.get(text))
            && let Some(positions) = word.places.as_deref()
        {
            let width = word.width;
            let store = &mut self.store;
            for &place in positions {
                output(store, place);
            }
            return width;
        }
        let mut positions = Vec::with_capacity(text.len().min(64));
        let width = self.walk(text, run, key, |store, pos| {
            positions.push(pos);
            output(store, pos);
        });
        self.shaping.store(key, text, width, Some(positions.into_boxed_slice()));
        width
    }

    pub(crate) fn measure_run_width(&mut self, text: &str, run: Run<'_>) -> f32 {
        self.measure_run(text, run)
    }

    pub fn measure_text(
        &mut self,
        text: &str,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
    ) -> f32 {
        self.measure_run(
            text,
            Run {
                family,
                size: size_px,
                weight,
                italic,
                spacing: letter_spacing,
                features: Default::default(),
                rtl: None,
                visual: false,
            },
        )
    }
    pub fn measure_style(&mut self, text: &str, style: &ferrum_css::ComputedStyle) -> f32 {
        self.measure_run(
            text,
            Run {
                family: &style.font_family,
                size: style.font_size,
                weight: style.font_weight,
                italic: style.italic,
                spacing: style.letter_spacing,
                features: style.font_features,
                rtl: Some(style.direction_rtl),
                visual: style.unicode_bidi.is_override(),
            },
        )
    }
    fn measure_run(&mut self, text: &str, run: Run<'_>) -> f32 {
        let key = self.style_key(run);
        let cache = text.len() <= 256 && key.family != u16::MAX;
        if cache && let Some(w) = self.shaping.words.get(&key).and_then(|map| map.get(text)) {
            return w.width;
        }
        let width = self.walk(text, run, key, |_, _| {});
        if cache {
            self.shaping.store(key, text, width, None);
        }
        width
    }

    /// One stop per input scalar. Divide a ligature into caret intervals
    /// even though the rasterizer receives a single glyph.
    pub fn char_x_positions(
        &mut self,
        text: &str,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
    ) -> Vec<f32> {
        self.run_positions(
            text,
            Run {
                family,
                size: size_px,
                weight,
                italic,
                spacing: letter_spacing,
                features: Default::default(),
                rtl: None,
                visual: false,
            },
        )
    }
    pub fn styled_positions(
        &mut self,
        text: &str,
        style: &ferrum_css::ComputedStyle,
        zoom: f32,
    ) -> Vec<f32> {
        self.run_positions(
            text,
            Run {
                family: &style.font_family,
                size: style.font_size * zoom,
                weight: style.font_weight,
                italic: style.italic,
                spacing: style.letter_spacing * zoom,
                features: style.font_features,
                rtl: Some(style.direction_rtl),
                visual: style.unicode_bidi.is_override(),
            },
        )
    }
    fn run_positions(&mut self, text: &str, run: Run<'_>) -> Vec<f32> {
        let n = text.chars().count();
        if n == 0 {
            return vec![0.];
        }
        if run.visual || !arabic::needs_bidi_or_shaping(text, run.rtl) {
            let mut stops = Vec::with_capacity(n + 1);
            stops.push(0.);
            self.place(text, run, |_, p| {
                for i in 1..=p.count {
                    stops.push(p.pen + p.advance * (i as f32 / p.count as f32));
                }
            });
            if stops.len() == 1 {
                stops.resize(n + 1, 0.);
            }
            return stops;
        }
        let mut lead = vec![0.0f32; n];
        let mut trail = vec![0.0f32; n];
        let mut seen = vec![false; n];
        let mut last_rtl_trail: Option<f32> = None;
        self.place(text, run, |_, p| {
            if p.count == 0 {
                return;
            }
            if p.rtl {
                if p.advance == 0.0
                    && let Some(base_trail) = last_rtl_trail
                {
                    for i in 0..p.count {
                        let idx = p.logical_start + i;
                        if idx < n {
                            lead[idx] = base_trail;
                            trail[idx] = base_trail;
                            seen[idx] = true;
                        }
                    }
                    return;
                }
                for i in 0..p.count {
                    let idx = p.logical_start + i;
                    if idx < n {
                        lead[idx] = p.pen + p.advance * (1.0 - i as f32 / p.count as f32);
                        trail[idx] = p.pen + p.advance * (1.0 - (i + 1) as f32 / p.count as f32);
                        seen[idx] = true;
                    }
                }
                if p.advance > 0.0 {
                    last_rtl_trail = Some(p.pen);
                }
            } else {
                last_rtl_trail = None;
                for i in 0..p.count {
                    let idx = p.logical_start + i;
                    if idx < n {
                        lead[idx] = p.pen + p.advance * (i as f32 / p.count as f32);
                        trail[idx] = p.pen + p.advance * ((i + 1) as f32 / p.count as f32);
                        seen[idx] = true;
                    }
                }
            }
        });
        let mut stops = Vec::with_capacity(n + 1);
        let mut prev = 0.0f32;
        for i in 0..n {
            if seen[i] {
                prev = lead[i];
            }
            stops.push(prev);
        }
        stops.push(if seen[n - 1] { trail[n - 1] } else { prev });
        stops
    }

    /// Returns merged visual `(left_x, right_x)` highlight spans covering the
    /// logical character index range `range` in `text` (handles LTR, RTL, and
    /// mixed bidi runs such as `abc אבג`).
    #[allow(clippy::too_many_arguments)]
    pub fn selection_spans(
        &mut self,
        text: &str,
        range: std::ops::Range<usize>,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
    ) -> Vec<(f32, f32)> {
        self.run_selection_spans(
            text,
            range,
            Run {
                family,
                size: size_px,
                weight,
                italic,
                spacing: letter_spacing,
                features: Default::default(),
                rtl: None,
                visual: false,
            },
        )
    }

    /// Styled variant of [`Self::selection_spans`] for HTML text controls.
    pub fn styled_selection_spans(
        &mut self,
        text: &str,
        range: std::ops::Range<usize>,
        style: &ferrum_css::ComputedStyle,
        zoom: f32,
    ) -> Vec<(f32, f32)> {
        self.run_selection_spans(
            text,
            range,
            Run {
                family: &style.font_family,
                size: style.font_size * zoom,
                weight: style.font_weight,
                italic: style.italic,
                spacing: style.letter_spacing * zoom,
                features: style.font_features,
                rtl: Some(style.direction_rtl),
                visual: style.unicode_bidi.is_override(),
            },
        )
    }

    fn run_selection_spans(
        &mut self,
        text: &str,
        range: std::ops::Range<usize>,
        run: Run<'_>,
    ) -> Vec<(f32, f32)> {
        if range.start >= range.end || text.is_empty() {
            return Vec::new();
        }
        let mut spans: Vec<(f32, f32)> = Vec::new();
        self.place(text, run, |_, p| {
            if p.count == 0 {
                return;
            }
            let p_end = p.logical_start + p.count;
            let lo = p.logical_start.max(range.start);
            let hi = p_end.min(range.end);
            if lo >= hi {
                return;
            }
            let f0 = (lo - p.logical_start) as f32 / p.count as f32;
            let f1 = (hi - p.logical_start) as f32 / p.count as f32;
            let (x0, x1) = if p.rtl {
                (p.pen + p.advance * (1.0 - f1), p.pen + p.advance * (1.0 - f0))
            } else {
                (p.pen + p.advance * f0, p.pen + p.advance * f1)
            };
            if let Some(last) = spans.last_mut()
                && x0 <= last.1 + 0.5
            {
                last.1 = last.1.max(x1);
            } else {
                spans.push((x0, x1));
            }
        });
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Painter;

    #[test]
    fn paint_width_and_caret_positions_stay_in_sync() {
        let mut fonts = FontSystem::new();
        let mut p = Painter::new(620, 90);
        for value in [
            "AV office",
            "Город Тула",
            "Цена 15 290 ₽",
            "ab\tcd\nF",
            "a😀b",
        ] {
            let w = fonts.measure_text(value, "Arial", 20., 400, false, 0.);
            let positions = fonts.char_x_positions(value, "Arial", 20., 400, false, 0.);
            let drawn = p.draw_text(
                &mut fonts,
                5.5,
                31.,
                value,
                "Arial",
                20.,
                400,
                false,
                0.,
                [28, 133, 90, 234],
            );
            assert_eq!(positions.len(), value.chars().count() + 1);
            assert_eq!(w, *positions.last().unwrap());
            assert_eq!(w, drawn);
        }
    }
    #[cfg(windows)]
    #[test]
    fn measuring_uses_metrics_and_font_switches_drop_cached_plans() {
        let mut fonts = FontSystem::new();
        let mut style = ferrum_css::ComputedStyle::default();
        style.font_family = "Arial".into();
        style.font_size = 32.;
        let w = fonts.measure_style("AVATAR", &style);
        style.font_features.kerning = Some(false);
        let wider = fonts.measure_style("AVATAR", &style);
        assert!(w < wider, "kerned {w} expected less than unkerned {wider}");
        assert!(fonts.store.glyph_cache.is_empty());
        assert!(fonts.shaping.word_count >= 2);
        let web = ferrum_platform::SystemFonts::load_font_ttf("Courier New", false, false).unwrap();
        assert!(fonts.register_web_font("Arial", web));
        assert_eq!(fonts.shaping.word_count, 0);
        let new = fonts.measure_style("AVATAR", &style);
        assert_ne!(wider, new);
        fonts.clear_web_faces();
        assert_eq!(fonts.measure_style("AVATAR", &style), wider);
    }

    #[cfg(windows)]
    #[test]
    fn all_36_languages_resolve_real_non_tofu_glyphs_across_ui_and_mono_stacks() {
        const UI_STACK: &str = "Roboto, Segoe UI, Arial, sans-serif";
        const MONO_STACK: &str = "JetBrains Mono, Consolas, Courier New, monospace";
        let samples = [
            "English",
            "Русский",
            "简体中文 设置 新标签页",
            "繁體中文 設定 書籤",
            "Español",
            "Italiano",
            "Português",
            "Deutsch",
            "Français",
            "العربية الإعدادات بلا",
            "Türkçe ğışİçöü",
            "ไทย การตั้งค่า น้ำ ที่",
            "한국어 설정 새 탭",
            "日本語 設定 新しいタブ ブックマーク",
            "Татарча әөүҗңһ",
            "Тоҷикӣ ғӣқӯҳҷ",
            "Oʻzbekcha gʻ oʻ",
            "ქართული პარამეტრები ᲐᲑᲒ",
            "Қазақша әғқңөұүһі",
            "Беларуская іў",
            "Українська ґєії",
            "Moldovenească ăâîșț",
            "Română ăâîșț",
            "Polski ąćęłńóśźż",
            "Български",
            "Suomi äöå",
            "Svenska åäö",
            "Norsk æøå",
            "Dansk æøå",
            "Nederlands",
            "Čeština čďěňřšťůýž",
            "Ελληνικά αβγδεζηθικλμνξοπρστυφχψω",
            "Tiếng Việt đăâêôơưệểễậẩẫộổỗựửữ",
            "Bahasa Indonesia",
            "Azərbaycanca əğıİöşü",
            "Кыргызча ңөү",
        ];

        let mut fonts = FontSystem::new();
        for family in [UI_STACK, MONO_STACK, "Arial", "sans-serif"] {
            let fid = fonts.shaping.family(family);
            for (weight, italic) in [(400u16, false), (700, false), (400, true)] {
                let run = Run {
                    family,
                    size: 16.0,
                    weight,
                    italic,
                    spacing: 0.0,
                    features: FontFeatures::default(),
                    rtl: None,
                    visual: false,
                };
                for sample in samples {
                    for ch in sample.chars().filter(|c| !c.is_whitespace()) {
                        let shape = fonts.shape_for(ch, fid, run);
                        assert!(
                            shape.real() && shape.id != 0,
                            "tofu/missing glyph for '{ch}' (U+{:04X}) in sample '{sample}' (family={family}, w={weight}, i={italic})",
                            ch as u32
                        );
                        let raster = fonts.store.raster(shape.key(16.0));
                        assert!(
                            raster.width > 0 && raster.height > 0,
                            "empty bitmap for '{ch}' (U+{:04X}) in sample '{sample}' (family={family})",
                            ch as u32
                        );
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn arabic_shaping_bidi_and_caret_positions_stay_in_sync() {
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(400, 80);
        for sample in [
            "العربية",
            "الإعدادات",
            "فتح علامة تبويب جديدة",
            "ذاكرة التخزين المؤقت HTTP",
            "الإصدار 2026 (100%)",
        ] {
            let w = fonts.measure_text(sample, "Segoe UI", 16.0, 400, false, 0.0);
            let pos = fonts.char_x_positions(sample, "Segoe UI", 16.0, 400, false, 0.0);
            let drawn = painter.draw_text(
                &mut fonts,
                8.0,
                40.0,
                sample,
                "Segoe UI",
                16.0,
                400,
                false,
                0.0,
                [20, 20, 20, 255],
            );
            assert!(w > 10.0, "Arabic run should have positive width: {sample}");
            assert_eq!(
                pos.len(),
                sample.chars().count() + 1,
                "caret stops must match scalar count + 1 for {sample}"
            );
            // Logical index 0 of an Arabic-leading string sits at the right edge (w).
            assert!(
                (w - pos[0]).abs() < 1e-3,
                "logical start 0 should be at right edge {w}, got {} for {sample}",
                pos[0]
            );
            let max_stop = pos.iter().copied().fold(0.0f32, f32::max);
            let min_stop = pos.iter().copied().fold(f32::INFINITY, f32::min);
            assert!((w - max_stop).abs() < 1e-3);
            assert!(min_stop.abs() < 1e-3);
            assert!((w - drawn).abs() < 1e-3);
        }

        // Pure RTL word: logical caret positions decrease monotonically from w (right) to 0 (left).
        let ar_pos = fonts.char_x_positions("مرحبا", "Segoe UI", 16.0, 400, false, 0.0);
        assert_eq!(ar_pos.len(), 6);
        assert!(ar_pos[0] > 10.0 && ar_pos[5].abs() < 1e-3, "got {ar_pos:?}");
        for pair in ar_pos.windows(2) {
            assert!(pair[0] > pair[1], "pure RTL caret stops must decrease: {ar_pos:?}");
        }

        // Mixed RTL + LTR ("ذاكرة HTTP"): Arabic chars decrease right-to-left while "HTTP"
        // increases left-to-right at the left side of the visual run.
        let mix = "ذاكرة HTTP";
        let mix_pos = fonts.char_x_positions(mix, "Segoe UI", 16.0, 400, false, 0.0);
        assert_eq!(mix_pos.len(), mix.chars().count() + 1);
        assert!(mix_pos[0] > mix_pos[4] && mix_pos[6] < mix_pos[7] && mix_pos[7] < mix_pos[10], "got {mix_pos:?}");

        // Mixed LTR + RTL ("abc אבג") Ctrl+A selection must cover the full visual width,
        // and partial mixed selection splits into distinct visual spans without covering unselected glyphs.
        let mixed_ltr = "abc אבג";
        let mixed_w = fonts.measure_text(mixed_ltr, "Segoe UI", 16.0, 400, false, 0.0);
        let full_spans =
            fonts.selection_spans(mixed_ltr, 0..mixed_ltr.chars().count(), "Segoe UI", 16.0, 400, false, 0.0);
        assert_eq!(full_spans.len(), 1, "select-all on mixed bidi should merge to 1 full span: {full_spans:?}");
        assert!(full_spans[0].0.abs() < 1e-3 && (full_spans[0].1 - mixed_w).abs() < 1e-2, "got {full_spans:?} vs {mixed_w}");
        let partial = fonts.selection_spans(mixed_ltr, 2..5, "Segoe UI", 16.0, 400, false, 0.0);
        assert_eq!(partial.len(), 2, "selecting 'c א' in 'abc אבג' must produce 2 visual spans: {partial:?}");
        assert!(partial[0].1 < partial[1].0, "unselected 'בג' must remain unhighlighted between spans: {partial:?}");

        // Arabic @font-face restricted to unicode-range: U+0600-06FF must still be selected
        // after contextual shaping converts U+0628 ('ب') to Presentation Form U+FE8F.
        let face_bytes = ferrum_platform::SystemFonts::load_font_ttf("Tahoma", false, false).unwrap();
        let slot = fonts
            .add_font(crate::TrueTypeFont::from_bytes(face_bytes).unwrap())
            .unwrap();
        fonts.expose_face(
            "ArabicWebTest",
            crate::text::WebFace {
                slot,
                widths: (1000, 1000),
                weights: (1, 1000),
                italic: false,
                ranges: vec![(0x0600, 0x06FF)],
            },
        );
        let mut ar_places = Vec::new();
        fonts.place(
            "بلا",
            Run {
                family: "ArabicWebTest, Arial",
                size: 16.0,
                weight: 400,
                italic: false,
                spacing: 0.0,
                features: FontFeatures::default(),
                rtl: Some(true),
                visual: false,
            },
            |_, p| ar_places.push(p),
        );
        assert_eq!(ar_places.len(), 2);
        assert!(
            ar_places.iter().all(|p| p.key.font_slot == slot),
            "Arabic @font-face with unicode-range U+0600-06FF must be chosen for shaped glyphs (expected slot {slot}, got {:?})",
            ar_places.iter().map(|p| p.key.font_slot).collect::<Vec<_>>()
        );

        // Verify Lam-Alef produces a single placement with count == 2 and visual RTL order.
        let mut placements = Vec::new();
        let run = Run {
            family: "Segoe UI",
            size: 16.0,
            weight: 400,
            italic: false,
            spacing: 0.0,
            features: FontFeatures::default(),
            rtl: Some(true),
            visual: false,
        };
        fonts.place("الإعدادات", run, |_, p| placements.push(p));
        assert_eq!(placements.len(), 8, "9 scalars collapse to 8 placements via Lam-Alef");
        assert!(placements.iter().any(|p| p.count == 2));
        assert_eq!(placements.iter().map(|p| p.count).sum::<usize>(), 9);
    }

    #[cfg(windows)]
    #[test]
    fn thai_stacked_tone_marks_lift_vertically_and_skip_letter_spacing() {
        let mut fonts = FontSystem::new();
        let run = Run {
            family: "Roboto, Segoe UI, Arial, sans-serif",
            size: 20.0,
            weight: 400,
            italic: false,
            spacing: 2.0,
            features: FontFeatures::default(),
            rtl: None,
            visual: false,
        };

        // "ตั้ง" = ต (base) + ั (above-vowel) + ้ (tone mark, must lift) + ง
        let mut stacked = Vec::new();
        fonts.place("ตั้ง", run, |_, p| stacked.push(p));
        assert_eq!(stacked.len(), 4);
        assert_eq!(stacked[1].advance, 0.0, "combining above-vowel must not take letter-spacing");
        assert_eq!(stacked[2].advance, 0.0, "combining tone mark must not take letter-spacing");
        assert!(
            stacked[2].y < stacked[1].y - 1.5,
            "stacked tone mark ้ (y={}) must be lifted above vowel ั (y={})",
            stacked[2].y,
            stacked[1].y
        );

        // "ค่า" = ค (base) + ่ (unstacked tone mark, y == 0) + า
        let mut unstacked = Vec::new();
        fonts.place("ค่า", run, |_, p| unstacked.push(p));
        assert_eq!(unstacked.len(), 3);
        assert!(
            unstacked[1].y.abs() < 0.01,
            "unstacked tone mark ่ should stay at base height, got y={}",
            unstacked[1].y
        );

        // "น้ำ" = น (base) + ้ (tone mark before sara am ำ, must lift) + ำ
        let mut sara_am = Vec::new();
        fonts.place("น้ำ", run, |_, p| sara_am.push(p));
        assert_eq!(sara_am.len(), 3);
        assert!(
            sara_am[1].y < -1.5,
            "tone mark ้ before sara am ำ must be lifted above nikhahit, got y={}",
            sara_am[1].y
        );
    }
}
