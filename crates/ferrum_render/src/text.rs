//! Cross-platform `FontSystem`: family/weight/style matching, in-memory system `.ttf` loading,
//! multi-font Unicode glyph fallback, and fast `GlyphCache` measurement & layout.

use crate::fallback_font::rasterize_fallback;
use crate::ttf::{RasterizedGlyph, TrueTypeFont};
use ferrum_platform::SystemFonts;
use std::collections::HashMap;
use std::sync::Arc;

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
struct GlyphCacheKey {
    font_slot: u16,
    glyph_or_char: u32,
    size_q4: u16,
}

pub struct FontSystem {
    fonts: Vec<TrueTypeFont>,
    slot_map: HashMap<FontKey, Option<u16>>,
    named_slot_map: HashMap<(&'static str, bool, bool), Option<u16>>,
    custom_fonts: HashMap<String, u16>,
    symbol_slot: Option<Option<u16>>,
    cjk_slot: Option<Option<u16>>,
    glyph_cache: HashMap<GlyphCacheKey, Arc<RasterizedGlyph>>,
}

impl Default for FontSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl FontSystem {
    pub fn new() -> Self {
        Self {
            fonts: Vec::new(),
            slot_map: HashMap::new(),
            named_slot_map: HashMap::new(),
            custom_fonts: HashMap::new(),
            symbol_slot: None,
            cjk_slot: None,
            glyph_cache: HashMap::with_capacity(2048),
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
        let key = family.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        if key.is_empty() || self.custom_fonts.contains_key(&key) {
            return false;
        }
        if let Ok(ttf) = TrueTypeFont::from_bytes(ttf_bytes) {
            let slot = self.fonts.len() as u16;
            self.fonts.push(ttf);
            self.custom_fonts.insert(key, slot);
            return true;
        }
        false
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
            _ => None,
        }
    }

    fn load_named_slot(&mut self, face: &'static str, bold: bool, italic: bool) -> Option<u16> {
        let key = (face, bold, italic);
        if let Some(&cached) = self.named_slot_map.get(&key) {
            return cached;
        }
        let mut loaded = None;
        if let Some(bytes) = SystemFonts::load_font_ttf(face, bold, italic)
            && let Ok(ttf) = TrueTypeFont::from_bytes(bytes)
        {
            let slot = self.fonts.len() as u16;
            self.fonts.push(ttf);
            loaded = Some(slot);
        }
        self.named_slot_map.insert(key, loaded);
        loaded
    }

    fn resolve_slot(&mut self, family: &str, weight: u16, italic: bool) -> Option<u16> {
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
            if let Some(&slot) = self.custom_fonts.get(&clean) {
                return Some(slot);
            }
            if let Some(sys_face) = Self::map_known_system_face(&clean) {
                if let Some(slot) = self.load_named_slot(sys_face, bold, italic) {
                    return Some(slot);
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
            return cached;
        }

        let candidates: &[&str] = match generic {
            GenericFamily::SansSerif => &["Segoe UI", "Arial", "Tahoma"],
            GenericFamily::Serif => &["Times New Roman", "Georgia"],
            GenericFamily::Monospace => &["Consolas", "Courier New"],
        };

        let mut loaded_slot = None;
        for &face in candidates {
            if let Some(bytes) = SystemFonts::load_font_ttf(face, bold, italic) {
                if let Ok(ttf) = TrueTypeFont::from_bytes(bytes) {
                    let slot = self.fonts.len() as u16;
                    self.fonts.push(ttf);
                    loaded_slot = Some(slot);
                    break;
                }
            }
        }
        self.slot_map.insert(key, loaded_slot);
        loaded_slot
    }

    fn resolve_symbol_slot(&mut self) -> Option<u16> {
        if let Some(cached) = self.symbol_slot {
            return cached;
        }
        let mut slot = None;
        for face in ["Segoe UI Symbol", "Arial Unicode MS", "Segoe UI"] {
            if let Some(bytes) = SystemFonts::load_font_ttf(face, false, false) {
                if let Ok(ttf) = TrueTypeFont::from_bytes(bytes) {
                    let s = self.fonts.len() as u16;
                    self.fonts.push(ttf);
                    slot = Some(s);
                    break;
                }
            }
        }
        self.symbol_slot = Some(slot);
        slot
    }

    fn resolve_cjk_slot(&mut self) -> Option<u16> {
        if let Some(cached) = self.cjk_slot {
            return cached;
        }
        let mut slot = None;
        for face in ["Microsoft YaHei", "SimSun", "Yu Gothic", "Malgun Gothic", "Meiryo"] {
            if let Some(bytes) = SystemFonts::load_font_ttf(face, false, false) {
                if let Ok(ttf) = TrueTypeFont::from_bytes(bytes) {
                    let s = self.fonts.len() as u16;
                    self.fonts.push(ttf);
                    slot = Some(s);
                    break;
                }
            }
        }
        self.cjk_slot = Some(slot);
        slot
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
        if let Some(slot) = self.resolve_slot(family, weight, italic) {
            let (asc, desc, _) = self.fonts[slot as usize].line_metrics(size_px);
            (asc.max(size_px * 0.78), desc.min(-size_px * 0.2))
        } else {
            (size_px * 0.8, -size_px * 0.2)
        }
    }

    /// Rasterizes (or retrieves from `GlyphCache`) the glyph for `ch`.
    pub fn get_glyph(
        &mut self,
        ch: char,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
    ) -> Arc<RasterizedGlyph> {
        if self.glyph_cache.len() > 8192 {
            self.glyph_cache.clear();
        }
        let size_clamped = size_px.clamp(4.0, 256.0);
        let size_q4 = (size_clamped * 4.0).round() as u16;
        let snapped_px = (size_q4 as f32) * 0.25;

        if let Some(slot) = self.resolve_slot(family, weight, italic) {
            let gid = self.fonts[slot as usize].glyph_index(ch);
            if gid != 0 || ch == ' ' {
                let key = GlyphCacheKey {
                    font_slot: slot,
                    glyph_or_char: gid as u32,
                    size_q4,
                };
                if let Some(g) = self.glyph_cache.get(&key) {
                    return Arc::clone(g);
                }
                let g = Arc::new(self.fonts[slot as usize].rasterize_glyph(gid, snapped_px));
                self.glyph_cache.insert(key, Arc::clone(&g));
                return g;
            }
        }

        // Try symbol fallback font if primary font lacked this Unicode codepoint
        if let Some(sym_slot) = self.resolve_symbol_slot() {
            let gid = self.fonts[sym_slot as usize].glyph_index(ch);
            if gid != 0 {
                let key = GlyphCacheKey {
                    font_slot: sym_slot,
                    glyph_or_char: gid as u32,
                    size_q4,
                };
                if let Some(g) = self.glyph_cache.get(&key) {
                    return Arc::clone(g);
                }
                let g = Arc::new(self.fonts[sym_slot as usize].rasterize_glyph(gid, snapped_px));
                self.glyph_cache.insert(key, Arc::clone(&g));
                return g;
            }
        }

        // Try CJK fallback font (Chinese/Japanese/Korean) if primary & symbol fonts lacked this glyph
        if (ch as u32) >= 0x2E80
            && let Some(cjk_slot) = self.resolve_cjk_slot()
        {
            let gid = self.fonts[cjk_slot as usize].glyph_index(ch);
            if gid != 0 {
                let key = GlyphCacheKey {
                    font_slot: cjk_slot,
                    glyph_or_char: gid as u32,
                    size_q4,
                };
                if let Some(g) = self.glyph_cache.get(&key) {
                    return Arc::clone(g);
                }
                let g = Arc::new(self.fonts[cjk_slot as usize].rasterize_glyph(gid, snapped_px));
                self.glyph_cache.insert(key, Arc::clone(&g));
                return g;
            }
        }

        // Built-in pure-Rust fallback font
        let key = GlyphCacheKey {
            font_slot: u16::MAX,
            glyph_or_char: ch as u32,
            size_q4,
        };
        if let Some(g) = self.glyph_cache.get(&key) {
            return Arc::clone(g);
        }
        let g = Arc::new(rasterize_fallback(ch, snapped_px));
        self.glyph_cache.insert(key, Arc::clone(&g));
        g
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
        if size_px <= 0.1 {
            return 0.0;
        }
        let mut w = 0.0f32;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == '\t' {
                let g = self.get_glyph(' ', family, size_px, weight, italic);
                w += g.advance_width * 4.0 + letter_spacing;
                continue;
            }
            let g = self.get_glyph(ch, family, size_px, weight, italic);
            w += g.advance_width + letter_spacing;
        }
        w.max(0.0)
    }

    /// Computes cumulative X offsets after each character (starting with `0.0` at index 0)
    /// for accurate caret placement and mouse drag text selection.
    pub fn char_x_positions(
        &mut self,
        text: &str,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
    ) -> Vec<f32> {
        if size_px <= 0.1 {
            return vec![0.0; text.chars().count() + 1];
        }
        let mut positions = Vec::with_capacity(text.chars().count() + 1);
        let mut x = 0.0f32;
        positions.push(0.0);
        for ch in text.chars() {
            let g = self.get_glyph(ch, family, size_px, weight, italic);
            x += g.advance_width + letter_spacing;
            positions.push(x);
        }
        positions
    }
}
