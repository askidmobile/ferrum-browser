//! Cross-platform `FontSystem`: family/weight/style matching, in-memory system `.ttf` loading,
//! multi-font Unicode glyph fallback, and fast `GlyphCache` measurement & layout.

pub(crate) mod arabic;
pub(crate) mod shape;

pub use arabic::{is_rtl_char, resolve_bidi_levels, shape_arabic_logical_str};

/// Unicode UAX #29 extended grapheme cluster byte boundaries (including 0 and `text.len()`).
pub fn grapheme_boundaries(text: &str) -> impl Iterator<Item = usize> + '_ {
    ferrum_net::unicode::breaks::grapheme_boundaries(text)
}

/// Pair scalar offsets used by glyph runs with UTF-8 offsets used by the
/// document. Caret hit testing and soft wraps share the same boundaries.
pub fn caret_stops(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut i = 0;
    let mut previous = 0;
    ferrum_net::unicode::breaks::grapheme_boundaries(text).map(move |at| {
        i += text[previous..at].chars().count();
        previous = at;
        (i, at)
    })
}

use crate::fallback_font::rasterize_fallback;
use crate::ttf::{RasterizedGlyph, TrueTypeFont};
use ferrum_platform::SystemFonts;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

/// Fast non-cryptographic hasher for internal bounded font/glyph lookup caches
/// (replaces SipHash-1-3 on hot per-character and per-word shaping/raster queries).
#[derive(Default)]
pub(crate) struct FxHasher(u64);

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            self.mix(w);
            i += 8;
        }
        if i + 4 <= bytes.len() {
            let w = u32::from_ne_bytes(bytes[i..i + 4].try_into().unwrap()) as u64;
            self.mix(w);
            i += 4;
        }
        while i < bytes.len() {
            self.mix(u64::from(bytes[i]));
            i += 1;
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenericFamily {
    SansSerif,
    Serif,
    Monospace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FontKey {
    generic: GenericFamily,
    bold: bool,
    italic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GlyphCacheKey {
    pub(crate) variations: ferrum_css::FontVariations,
    pub(crate) font_slot: u16,
    pub(crate) glyph_or_char: u32,
    pub(crate) size_q4: u16,
    pub(crate) weight: u16,
    pub(crate) italic: bool,
}

/// Separate font table & rasterized glyph cache store so `shape::Cache` word
/// placements can be borrowed immutably while rasterizing glyphs mutably with
/// zero `Arc::clone` refcount traffic per word.
pub(crate) struct GlyphStore {
    pub(super) fonts: Vec<Arc<TrueTypeFont>>,
    glyph_bytes: usize,
    pub(super) glyph_cache: FxMap<GlyphCacheKey, Arc<RasterizedGlyph>>,
}

impl GlyphStore {
    fn new() -> Self {
        Self {
            fonts: Vec::new(),
            glyph_bytes: 0,
            glyph_cache: FxMap::with_capacity_and_hasher(2048, Default::default()),
        }
    }

    fn remember(&mut self, key: GlyphCacheKey, glyph: &Arc<RasterizedGlyph>) {
        if self.glyph_cache.len() >= 16384
            || self.glyph_bytes + glyph.bitmap.len() > 32 * 1024 * 1024
        {
            self.glyph_cache.clear();
            self.glyph_bytes = 0;
        }
        self.glyph_bytes += glyph.bitmap.len();
        self.glyph_cache.insert(key, Arc::clone(glyph));
    }

    #[inline]
    pub(crate) fn raster_with<R>(
        &mut self,
        key: GlyphCacheKey,
        f: impl FnOnce(&RasterizedGlyph) -> R,
    ) -> R {
        if let Some(g) = self.glyph_cache.get(&key) {
            return f(g);
        }
        let g = self.raster(key);
        f(&g)
    }

    pub(super) fn raster(&mut self, key: GlyphCacheKey) -> Arc<RasterizedGlyph> {
        if let Some(g) = self.glyph_cache.get(&key) {
            return Arc::clone(g);
        }
        let size = key.size_q4 as f32 * 0.25;
        let g = Arc::new(if key.font_slot == u16::MAX {
            rasterize_fallback(
                char::from_u32(key.glyph_or_char).unwrap_or(char::REPLACEMENT_CHARACTER),
                size,
            )
        } else {
            let font = &self.fonts[key.font_slot as usize];
            let id = key.glyph_or_char as u16;
            if key.weight == 0 {
                font.rasterize_glyph(id, size)
            } else {
                font.rasterize_with_axes(id, size, key.weight, key.italic, key.variations)
            }
        });
        self.remember(key, &g);
        g
    }
}

/// A stylesheet may expose a single decoded resource under several names,
/// with different Unicode ranges and weight/style descriptors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebFace {
    pub slot: u16,
    pub widths: (u16, u16),
    pub weights: (u16, u16),
    pub italic: bool,
    pub ranges: Vec<(u32, u32)>,
}

impl WebFace {
    /// Look for widths on the requested side of normal first. The
    /// download planner and glyph resolver must use the same ranking.
    pub fn width_score(width: u16, widths: (u16, u16)) -> (bool, u16) {
        let chosen = width.clamp(widths.0.min(widths.1), widths.0.max(widths.1));
        (
            if width <= 1000 {
                chosen > width
            } else {
                chosen < width
            },
            width.abs_diff(chosen),
        )
    }

    /// CSS Fonts matching order (including the special 400..500 interval).
    pub fn score(weight: u16, italic: bool, weights: (u16, u16), oblique: bool) -> (bool, u8, u16) {
        let chosen = weight.clamp(weights.0.min(weights.1), weights.0.max(weights.1));
        let group = match weight {
            400..=500 if chosen > 500 => 2,
            400..=500 => u8::from(chosen < weight),
            0..=399 => u8::from(chosen > weight),
            _ => u8::from(chosen < weight),
        };
        (italic != oblique, group, chosen.abs_diff(weight))
    }
}

pub struct FontSystem {
    metrics_epoch: u64,
    shaping: shape::Cache,
    store: GlyphStore,
    slot_map: FxMap<FontKey, Option<u16>>,
    named_slot_map: FxMap<(&'static str, bool, bool), Option<u16>>,
    custom_fonts: HashMap<String, Vec<WebFace>>,
}

impl Default for FontSystem {
    fn default() -> Self {
        Self::new()
    }
}

fn next_metrics_epoch() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl FontSystem {
    /// Identifies the current font selection, including the owning font store.
    pub fn metrics_epoch(&self) -> u64 {
        self.metrics_epoch
    }

    /// Approximate memory held by decoded fonts and cached glyph bitmaps.
    pub fn storage_bytes(&self) -> usize {
        self.store
            .fonts
            .iter()
            .fold(0usize, |sum, font| sum.saturating_add(font.storage_bytes()))
            .saturating_add(self.store.glyph_bytes)
            .saturating_add(
                self.custom_fonts
                    .values()
                    .flatten()
                    .count()
                    .saturating_mul(64),
            )
    }

    fn invalidate_selection(&mut self) {
        self.metrics_epoch = next_metrics_epoch();
        self.shaping.invalidate();
    }

    pub fn new() -> Self {
        Self {
            metrics_epoch: next_metrics_epoch(),
            shaping: Default::default(),
            store: GlyphStore::new(),
            slot_map: FxMap::default(),
            named_slot_map: FxMap::default(),
            custom_fonts: HashMap::new(),
        }
    }

    pub fn classify_family(family: &str) -> GenericFamily {
        let low = family.to_ascii_lowercase();
        if low.contains("mono")
            || low.contains("consolas")
            || low.contains("courier")
            || low.contains("code")
            || low.contains("menlo")
        {
            GenericFamily::Monospace
        } else if (low.contains("serif") && !low.contains("sans"))
            || low.contains("times")
            || low.contains("georgia")
            || low.contains("cambria")
        {
            GenericFamily::Serif
        } else {
            GenericFamily::SansSerif
        }
    }

    pub fn register_web_font(&mut self, family: &str, ttf_bytes: Vec<u8>) -> bool {
        let key = family
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        if key.is_empty() || self.custom_fonts.contains_key(&key) {
            return false;
        }
        if let Ok(ttf) = TrueTypeFont::from_bytes(ttf_bytes)
            && let Some(slot) = self.add_font(ttf)
        {
            self.expose_face(
                &key,
                WebFace {
                    slot,
                    widths: (1000, 1000),
                    weights: (1, 1000),
                    italic: false,
                    ranges: Vec::new(),
                },
            );
            return true;
        }
        false
    }

    pub fn add_font(&mut self, font: TrueTypeFont) -> Option<u16> {
        self.add_shared_font(Arc::new(font))
    }

    pub fn add_shared_font(&mut self, font: Arc<TrueTypeFont>) -> Option<u16> {
        if let Some(pos) = self.store.fonts.iter().position(|f| Arc::ptr_eq(f, &font)) {
            return Some(pos as u16);
        }
        if self.store.fonts.len() >= 512 {
            return None;
        }
        let slot = self.store.fonts.len() as u16;
        self.store.fonts.push(font);
        Some(slot)
    }

    pub fn font_at(&self, slot: u16) -> Option<Arc<TrueTypeFont>> {
        self.store.fonts.get(slot as usize).cloned()
    }

    pub fn web_faces(&self) -> &HashMap<String, Vec<WebFace>> {
        &self.custom_fonts
    }

    pub fn swap_web_faces(&mut self, other: &mut HashMap<String, Vec<WebFace>>) {
        if !self.custom_fonts.is_empty() || !other.is_empty() {
            if self.custom_fonts != *other {
                self.invalidate_selection();
            }
            std::mem::swap(&mut self.custom_fonts, other);
        }
    }

    #[inline]
    pub fn has_font_slot(&self, slot: u16) -> bool {
        (slot as usize) < self.store.fonts.len()
    }

    pub fn set_web_faces(&mut self, faces: HashMap<String, Vec<WebFace>>) -> bool {
        if self.custom_fonts == faces {
            return false;
        }
        self.invalidate_selection();
        self.custom_fonts = faces;
        true
    }

    pub fn clear_web_faces(&mut self) {
        if !self.custom_fonts.is_empty() {
            self.invalidate_selection();
        }
        self.custom_fonts.clear();
    }

    pub fn expose_face(&mut self, family: &str, face: WebFace) {
        if (face.slot as usize) < self.store.fonts.len() {
            let key = family.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
            self.invalidate_selection();
            self.custom_fonts.entry(key).or_default().push(face);
        }
    }

    fn map_known_system_face(name_lower: &str) -> Option<&'static str> {
        match name_lower {
            "verdana" => Some("Verdana"),
            "georgia" => Some("Georgia"),
            "times" | "times new roman" => Some("Times New Roman"),
            "arial" | "helvetica" | "helvetica neue" => Some("Arial"),
            "segoe ui" | "-apple-system" | "blinkmacsystemfont" | "sf pro display"
            | "sf pro text" | "inter" | "roboto" => Some("Segoe UI"),
            "tahoma" | "geneva" => Some("Tahoma"),
            "trebuchet ms" => Some("Trebuchet MS"),
            "cambria" => Some("Cambria"),
            "calibri" => Some("Calibri"),
            "consolas" | "menlo" | "monaco" | "sf mono" | "fira code" => Some("Consolas"),
            "courier" | "courier new" => Some("Courier New"),
            "leelawadee ui" => Some("Leelawadee UI"),
            "malgun gothic" => Some("Malgun Gothic"),
            "yu gothic ui" => Some("Yu Gothic UI"),
            "yu gothic" => Some("Yu Gothic"),
            "microsoft yahei" => Some("Microsoft YaHei"),
            "microsoft yahei ui" => Some("Microsoft YaHei UI"),
            "microsoft jhenghei" => Some("Microsoft JhengHei"),
            "microsoft jhenghei ui" => Some("Microsoft JhengHei UI"),
            "simsun" => Some("SimSun"),
            "ms gothic" => Some("MS Gothic"),
            "meiryo" => Some("Meiryo"),
            "sylfaen" => Some("Sylfaen"),
            "microsoft sans serif" => Some("Microsoft Sans Serif"),
            "segoe ui symbol" => Some("Segoe UI Symbol"),
            "arial unicode ms" => Some("Arial Unicode MS"),
            _ => None,
        }
    }

    fn load_named_slot(&mut self, face: &'static str, bold: bool, italic: bool) -> Option<u16> {
        let key = (face, bold, italic);
        if let Some(&cached) = self.named_slot_map.get(&key) {
            return cached;
        }
        let mut loaded = None;
        if self.store.fonts.len() < 512
            && let Some(bytes) = SystemFonts::load_font_ttf(face, bold, italic)
            && let Ok(ttf) = TrueTypeFont::from_bytes(bytes)
        {
            let slot = self.store.fonts.len() as u16;
            self.store.fonts.push(Arc::new(ttf));
            loaded = Some(slot);
        }
        self.named_slot_map.insert(key, loaded);
        loaded
    }

    fn named_slot_with_glyph(
        &mut self,
        face: &'static str,
        bold: bool,
        italic: bool,
        ch: char,
    ) -> Option<u16> {
        if let Some(slot) = self.load_named_slot(face, bold, italic)
            && self.store.fonts[slot as usize].glyph_index(ch) != 0
        {
            return Some(slot);
        }
        // Upright fallback: Windows italic faces (e.g. Segoe UI Italic, Arial Italic)
        // omit Arabic and other scripts that exist in the upright face.
        if italic
            && let Some(slot) = self.load_named_slot(face, bold, false)
            && self.store.fonts[slot as usize].glyph_index(ch) != 0
        {
            return Some(slot);
        }
        if bold
            && let Some(slot) = self.load_named_slot(face, false, false)
            && self.store.fonts[slot as usize].glyph_index(ch) != 0
        {
            return Some(slot);
        }
        None
    }

    fn resolve_slot(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        ch: Option<char>,
    ) -> Option<(u16, u16, bool)> {
        self.resolve_slot_for(family, weight, italic, 1000, ch, ch)
    }

    /// Resolves a font slot using `range_ch` for CSS `@font-face` `unicode-range`
    /// matching and `glyph_ch` for glyph coverage checks (so Arabic contextual
    /// Presentation Forms-B substitutions still honor `unicode-range: U+0600-06FF`).
    fn resolve_slot_for(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        width: u16,
        range_ch: Option<char>,
        glyph_ch: Option<char>,
    ) -> Option<(u16, u16, bool)> {
        let bold = weight >= 600;
        // Walk the CSS `font-family` fallback stack in priority order
        let mut fallback_generic: Option<GenericFamily> = None;
        for raw_part in family.split(',') {
            let clean = raw_part
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            if clean.is_empty() {
                continue;
            }
            if let Some(faces) = self.custom_fonts.get(&clean) {
                let selected = faces
                    .iter()
                    .rev()
                    .filter(|face| {
                        let range_ok = range_ch.is_none_or(|rch| {
                            face.ranges.is_empty()
                                || face
                                    .ranges
                                    .iter()
                                    .any(|&(a, b)| (a..=b).contains(&(rch as u32)))
                        });
                        let glyph_ok = glyph_ch.is_none_or(|gch| {
                            self.store.fonts[face.slot as usize].glyph_index(gch) != 0
                        });
                        range_ok && glyph_ok
                    })
                    .min_by_key(|face| {
                        (
                            WebFace::width_score(width, face.widths),
                            WebFace::score(weight, italic, face.weights, face.italic),
                        )
                    });
                if let Some(face) = selected {
                    let (a, b) = face.weights;
                    return Some((
                        face.slot,
                        weight.clamp(a.min(b), a.max(b)),
                        italic && face.italic,
                    ));
                }
                continue;
            }
            if let Some(sys_face) = Self::map_known_system_face(&clean) {
                let slot = match glyph_ch {
                    Some(c) => self.named_slot_with_glyph(sys_face, bold, italic, c),
                    None => self.load_named_slot(sys_face, bold, italic),
                };
                if let Some(slot) = slot {
                    return Some((slot, 0, false));
                }
            }
            match clean.as_str() {
                "serif" => {
                    fallback_generic = Some(GenericFamily::Serif);
                    break;
                }
                "sans-serif" | "system-ui" | "ui-sans-serif" => {
                    fallback_generic = Some(GenericFamily::SansSerif);
                    break;
                }
                "monospace" | "ui-monospace" => {
                    fallback_generic = Some(GenericFamily::Monospace);
                    break;
                }
                _ => {}
            }
        }
        let generic = fallback_generic.unwrap_or_else(|| Self::classify_family(family));
        let key = FontKey {
            generic,
            bold,
            italic,
        };
        if let Some(&cached) = self.slot_map.get(&key) {
            if let Some(slot) = cached
                && glyph_ch.is_none_or(|c| self.store.fonts[slot as usize].glyph_index(c) != 0)
            {
                return Some((slot, 0, false));
            }
            // If generic italic/bold missed `glyph_ch`, retry upright/regular generic before script fallback.
            if let Some(c) = glyph_ch
                && (italic || bold)
            {
                let candidates: &[&'static str] = match generic {
                    GenericFamily::SansSerif => &["Arial", "Segoe UI", "Tahoma"],
                    GenericFamily::Serif => &["Times New Roman", "Georgia"],
                    GenericFamily::Monospace => &["Consolas", "Courier New"],
                };
                for &face in candidates {
                    if let Some(slot) = self.named_slot_with_glyph(face, bold, false, c) {
                        return Some((slot, 0, false));
                    }
                }
            }
            return cached.map(|slot| (slot, 0, false));
        }

        let candidates: &[&'static str] = match generic {
            // Chrome on Windows resolves generic `sans-serif` to Arial.
            GenericFamily::SansSerif => &["Arial", "Segoe UI", "Tahoma"],
            GenericFamily::Serif => &["Times New Roman", "Georgia"],
            GenericFamily::Monospace => &["Consolas", "Courier New"],
        };

        let mut loaded_slot = None;
        for &face in candidates {
            if let Some(slot) = self.load_named_slot(face, bold, italic) {
                loaded_slot = Some(slot);
                break;
            }
        }
        self.slot_map.insert(key, loaded_slot);
        if let Some(slot) = loaded_slot
            && glyph_ch.is_none_or(|c| self.store.fonts[slot as usize].glyph_index(c) != 0)
        {
            return Some((slot, 0, false));
        }
        if let Some(c) = glyph_ch
            && (italic || bold)
        {
            for &face in candidates {
                if let Some(slot) = self.named_slot_with_glyph(face, bold, false, c) {
                    return Some((slot, 0, false));
                }
            }
        }
        loaded_slot.map(|slot| (slot, 0, false))
    }

    fn script_fallback_faces(ch: char) -> (&'static [&'static str], bool) {
        const GENERAL: &[&str] = &[
            "Segoe UI",
            "Tahoma",
            "Arial",
            "Segoe UI Symbol",
            "Arial Unicode MS",
        ];
        match ch as u32 {
            // Thai
            0x0E00..=0x0E7F => (
                &["Leelawadee UI", "Tahoma", "Microsoft Sans Serif", "Arial Unicode MS"],
                true,
            ),
            // Korean Hangul + Jamo
            0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => {
                (&["Malgun Gothic", "Arial Unicode MS"], true)
            }
            // Japanese Hiragana / Katakana / Halfwidth Kana
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F => (
                &[
                    "Yu Gothic UI",
                    "Yu Gothic",
                    "Microsoft YaHei",
                    "MS Gothic",
                    "Arial Unicode MS",
                ],
                true,
            ),
            // CJK Unified Ideographs, CJK Punctuation, Fullwidth Forms
            0x2E80..=0x303F
            | 0x3100..=0x312F
            | 0x3190..=0x31EF
            | 0x3200..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FFFF => (
                &[
                    "Microsoft YaHei",
                    "Microsoft JhengHei",
                    "Yu Gothic UI",
                    "SimSun",
                    "Malgun Gothic",
                    "Arial Unicode MS",
                ],
                true,
            ),
            // Arabic & Presentation Forms
            0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF => (
                &["Segoe UI", "Tahoma", "Arial", "Microsoft Sans Serif"],
                true,
            ),
            // Georgian (Mkhedruli, Mtavruli, Supplement)
            0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => {
                (&["Segoe UI", "Sylfaen", "Microsoft Sans Serif"], true)
            }
            _ => (GENERAL, false),
        }
    }

    /// Lazily searches script-appropriate system fallback fonts (preserving bold
    /// weight where available) and returns `(slot, gid)` for the first face that
    /// actually defines a non-zero glyph for `ch`.
    pub(super) fn resolve_script_fallback(&mut self, ch: char, weight: u16) -> Option<(u16, u16)> {
        const GENERAL: &[&str] = &[
            "Segoe UI",
            "Tahoma",
            "Arial",
            "Segoe UI Symbol",
            "Arial Unicode MS",
        ];
        let (faces, allow_bold) = Self::script_fallback_faces(ch);
        let want_bold = allow_bold && weight >= 600;
        for &face in faces {
            if let Some(slot) = self.named_slot_with_glyph(face, want_bold, false, ch) {
                let gid = self.store.fonts[slot as usize].glyph_index(ch);
                if gid != 0 {
                    return Some((slot, gid));
                }
            }
        }
        if !std::ptr::eq(faces.as_ptr(), GENERAL.as_ptr()) {
            for &face in GENERAL {
                if let Some(slot) = self.named_slot_with_glyph(face, false, false, ch) {
                    let gid = self.store.fonts[slot as usize].glyph_index(ch);
                    if gid != 0 {
                        return Some((slot, gid));
                    }
                }
            }
        }
        None
    }

    /// Cached primary slot lookup (`ch == None`) avoiding per-call family string
    /// splitting and lowercase heap allocations during layout & metric queries.
    fn resolve_primary_slot(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
    ) -> Option<(u16, u16, bool)> {
        let fid = self.shaping.family(family);
        if fid == u16::MAX {
            return self.resolve_slot(family, weight, italic, None);
        }
        let key = (fid, weight, italic);
        if let Some(&cached) = self.shaping.primary_slots.get(&key) {
            return cached;
        }
        let resolved = self.resolve_slot(family, weight, italic, None);
        if self.shaping.primary_slots.len() >= 4096 {
            self.shaping.primary_slots.clear();
        }
        self.shaping.primary_slots.insert(key, resolved);
        resolved
    }

    /// Use the primary face's ascent, descent and line gap in CSS pixels.
    /// Round the two sides of the baseline independently. Limit pathological
    /// font metrics without imposing a minimum line height on small text.
    pub fn normal_line_height(&mut self, family: &str, size: f32, weight: u16, italic: bool) -> f32 {
        if size <= 0.0 {
            return 0.0;
        }
        if let Some((slot, _, _)) = self.resolve_primary_slot(family, weight, italic) {
            let (ascent, descent, gap) = self.store.fonts[slot as usize].line_metrics(size);
            let height = ascent.round() - descent.round() + gap.max(0.0).round();
            if height > 0.0 && height <= 4.0 * size {
                return height;
            }
        }
        size * 1.2
    }

    /// Returns `(ascent_px, descent_px)` where `ascent_px > 0` and `descent_px < 0`.
    pub fn font_vertical_metrics(
        &mut self,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
    ) -> (f32, f32) {
        if size_px <= 0.1 {
            return (0.0, 0.0);
        }
        if let Some((slot, _, _)) = self.resolve_primary_slot(family, weight, italic) {
            let (asc, desc, _) = self.store.fonts[slot as usize].line_metrics(size_px);
            (asc.max(size_px * 0.78), desc.min(-size_px * 0.2))
        } else {
            (size_px * 0.8, -size_px * 0.2)
        }
    }
}
