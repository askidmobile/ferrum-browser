//! Scratch-built pure-Rust TrueType (`.ttf`) font parser and analytical anti-aliased
//! scanline glyph rasterizer.
//!
//! Supports `cmap` Format 4 & Format 12 (Unicode BMP + Astral, Latin + Cyrillic + symbols),
//! `head`, `hhea`, `maxp`, `hmtx`, `loca` (short & long), `glyf` (simple & recursive compound
//! glyphs with 2x2 affine transforms), and `kern`.

pub(crate) mod opentype;
mod variation;

use std::collections::HashMap;
use std::sync::Arc;

const EDGE_LIMIT: usize = 32_768;
struct Outline<'a> {
    instance: Option<variation::Instance<'a>>,
    components_left: usize,
    points_left: usize,
    advance: f32,
}
impl Outline<'_> {
    fn adjust(&mut self, gid: u16, depth: usize, xs: &mut [f32], ys: &mut [f32], ends: &[usize]) {
        let Some(axes) = self.instance.as_ref() else {
            return;
        };
        let Some(delta) = axes.adjustments(gid, xs, ys, ends) else {
            return;
        };
        if depth == 0 {
            self.advance += delta[xs.len() + 1][0] - delta[xs.len()][0];
        }
        for ((x, y), [dx, dy]) in xs.iter_mut().zip(ys).zip(delta) {
            *x += dx;
            *y += dy;
        }
    }
}

#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    pub width: u32,
    pub height: u32,
    /// Horizontal offset from pen X to left edge of glyph bitmap (can be negative).
    pub xmin: i32,
    /// Vertical offset from baseline Y to top edge of glyph bitmap (negative means above baseline).
    pub ymin: i32,
    pub advance_width: f32,
    pub bitmap: Vec<u8>,
}

#[derive(Clone, Copy)]
struct TableRecord {
    offset: usize,
    length: usize,
}

/// Reason a font buffer was rejected by [`TrueTypeFont::from_sfnt_data`].
/// [`TrueTypeFont::from_bytes`] keeps returning `String` for compatibility
/// with its existing callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtfError(String);

impl TtfError {
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TtfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TtfError {}

impl From<String> for TtfError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for TtfError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

#[derive(Clone)]
pub struct TrueTypeFont {
    /// Immutable sfnt bytes owned by the font. Shared (`Arc`) so a
    /// processed-resource artifact blob can reuse the same allocation instead
    /// of keeping a second copy of a multi-megabyte font.
    data: Arc<[u8]>,
    variations: Option<variation::Tables>,
    layout: opentype::Tables,
    pub units_per_em: u16,
    pub ascent: i16,
    pub descent: i16,
    pub line_gap: i16,
    loca_long: bool,
    num_glyphs: u16,
    num_h_metrics: u16,
    hmtx: TableRecord,
    loca: TableRecord,
    glyf: TableRecord,
    cmap_subtable_off: usize,
    cmap_end: usize,
    cmap_format: u16,
    kern_pairs: HashMap<u32, i16>,
}

impl TrueTypeFont {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        let data = crate::woff::unpack(data)?;
        Self::from_sfnt_bytes(data.into()).map_err(|err| err.message().to_owned())
    }

    /// Parses an already-unpacked sfnt buffer (TrueType `.ttf` / `true`) in
    /// the exact layout `woff::unpack` produces, without WOFF decompression.
    /// `bytes` is stored as one shared allocation (no copy of the font data).
    pub fn from_sfnt_data(bytes: Arc<[u8]>) -> Result<Self, TtfError> {
        if bytes.starts_with(b"wOFF") || bytes.starts_with(b"wOF2") {
            return Err(TtfError::from(
                "Expected unpacked sfnt data, not a WOFF container",
            ));
        }
        Self::from_sfnt_bytes(bytes)
    }

    fn from_sfnt_bytes(data: Arc<[u8]>) -> Result<Self, TtfError> {
        if data.len() < 12 {
            return Err(TtfError::from("TTF file too short"));
        }
        let sfnt = read_u32(&data, 0);
        if sfnt != 0x0001_0000 && sfnt != 0x7472_7565
        /* 'true' */
        {
            return Err(format!("Unsupported sfnt version 0x{sfnt:08X}").into());
        }
        let num_tables = read_u16(&data, 4) as usize;
        if num_tables > 512 || data.len() < 12 + num_tables * 16 {
            return Err(TtfError::from("Truncated TTF table directory"));
        }

        let mut tables: HashMap<[u8; 4], TableRecord> = HashMap::with_capacity(num_tables);
        for i in 0..num_tables {
            let base = 12 + i * 16;
            let tag = [data[base], data[base + 1], data[base + 2], data[base + 3]];
            let offset = read_u32(&data, base + 8) as usize;
            let length = read_u32(&data, base + 12) as usize;
            if offset.checked_add(length).is_none_or(|end| end > data.len())
                || tables.insert(tag, TableRecord { offset, length }).is_some()
            {
                return Err("Invalid TTF table directory".into());
            }
        }

        let head = *tables.get(b"head").ok_or("Missing TTF 'head' table")?;
        let hhea = *tables.get(b"hhea").ok_or("Missing TTF 'hhea' table")?;
        let maxp = *tables.get(b"maxp").ok_or("Missing TTF 'maxp' table")?;
        let hmtx = *tables.get(b"hmtx").ok_or("Missing TTF 'hmtx' table")?;
        let cmap = *tables.get(b"cmap").ok_or("Missing TTF 'cmap' table")?;
        let loca = *tables.get(b"loca").ok_or("Missing TTF 'loca' table")?;
        let glyf = *tables.get(b"glyf").ok_or("Missing TTF 'glyf' table")?;

        if head.length < 54 || hhea.length < 36 || maxp.length < 6 {
            return Err(TtfError::from("Truncated required TTF metric tables"));
        }

        let units_per_em = read_u16(&data, head.offset + 18);
        let loca_long = read_i16(&data, head.offset + 50) != 0;
        let ascent = read_i16(&data, hhea.offset + 4);
        let descent = read_i16(&data, hhea.offset + 6);
        let line_gap = read_i16(&data, hhea.offset + 8);
        let num_h_metrics = read_u16(&data, hhea.offset + 34);
        let num_glyphs = read_u16(&data, maxp.offset + 4);
        if !(16..=16384).contains(&units_per_em)
            || num_glyphs == 0
            || !(1..=num_glyphs).contains(&num_h_metrics)
            || read_u16(&data, head.offset + 50) > 1
            || hmtx.length < 2 * (num_h_metrics as usize + num_glyphs as usize)
            || loca.length < (num_glyphs as usize + 1) * if loca_long { 4 } else { 2 }
        {
            return Err("Invalid TrueType metrics or glyph offsets".into());
        }

        let (cmap_subtable_off, cmap_format) = find_unicode_cmap(&data, cmap)?;
        let cmap_end = cmap_subtable_off
            + if cmap_format == 12 {
                read_u32(&data, cmap_subtable_off + 4) as usize
            } else {
                read_u16(&data, cmap_subtable_off + 2) as usize
            };
        if cmap_end > cmap.offset + cmap.length {
            return Err("Invalid cmap size".into());
        }
        let kern_pairs = tables
            .get(b"kern")
            .map(|k| parse_kern_table(&data, *k))
            .unwrap_or_default();

        Ok(Self {
            layout: opentype::Tables::read(&data, &tables),
            data,
            variations: variation::Tables::read(&tables),
            units_per_em,
            ascent,
            descent,
            line_gap,
            loca_long,
            num_glyphs,
            num_h_metrics,
            hmtx,
            loca,
            glyf,
            cmap_subtable_off,
            cmap_end,
            cmap_format,
            kern_pairs,
        })
    }

    pub fn storage_bytes(&self) -> usize {
        self.data.len()
            + 16 * self.kern_pairs.capacity()
            + self.layout.memory()
            + self.variations.as_ref().map_or(0, |variations| variations.memory())
    }

    /// Raw sfnt bytes the font was parsed from (after WOFF/WOFF2 unpacking).
    /// This is the exact buffer [`Self::from_sfnt_data`] accepts, so a font
    /// artifact can be serialized and restored without re-running WOFF
    /// decompression.
    pub fn sfnt_data(&self) -> &[u8] {
        &self.data
    }

    /// Shared handle to the sfnt buffer, so an artifact blob can keep the font
    /// bytes alive without cloning them.
    pub fn sfnt_arc(&self) -> Arc<[u8]> {
        Arc::clone(&self.data)
    }

    #[inline]
    pub fn scale_for_pixel_height(&self, px: f32) -> f32 {
        px / (self.units_per_em as f32)
    }

    pub fn line_metrics(&self, px: f32) -> (f32, f32, f32) {
        let s = self.scale_for_pixel_height(px);
        (
            self.ascent as f32 * s,
            self.descent as f32 * s,
            self.line_gap as f32 * s,
        )
    }

    pub fn glyph_index(&self, ch: char) -> u16 {
        let cp = ch as u32;
        let gid = match self.cmap_format {
            12 => lookup_cmap_format12(&self.data[..self.cmap_end], self.cmap_subtable_off, cp),
            4 if cp <= 0xFFFF => lookup_cmap_format4(
                &self.data[..self.cmap_end],
                self.cmap_subtable_off,
                cp as u16,
            ),
            _ => 0,
        };
        if gid < self.num_glyphs { gid } else { 0 }
    }

    pub fn glyph_h_metrics(&self, glyph_id: u16) -> (u16, i16) {
        let gid = glyph_id.min(self.num_glyphs.saturating_sub(1)) as usize;
        let nh = self.num_h_metrics as usize;
        let base = self.hmtx.offset;
        if gid < nh {
            let off = base + gid * 4;
            if off + 4 <= self.data.len() {
                return (read_u16(&self.data, off), read_i16(&self.data, off + 2));
            }
        } else {
            let last_adv_off = base + (nh - 1) * 4;
            let lsb_off = base + nh * 4 + (gid - nh) * 2;
            if last_adv_off + 2 <= self.data.len() && lsb_off + 2 <= self.data.len() {
                return (
                    read_u16(&self.data, last_adv_off),
                    read_i16(&self.data, lsb_off),
                );
            }
        }
        (self.units_per_em / 2, 0)
    }

    pub fn kern_advance(&self, left_gid: u16, right_gid: u16, scale: f32) -> f32 {
        if self.kern_pairs.is_empty() {
            return 0.0;
        }
        let key = ((left_gid as u32) << 16) | (right_gid as u32);
        self.kern_pairs
            .get(&key)
            .map(|&v| (v as f32) * scale)
            .unwrap_or(0.0)
    }

    fn glyph_data_range(&self, glyph_id: u16) -> Option<(usize, usize)> {
        let gid = glyph_id as usize;
        if gid >= self.num_glyphs as usize {
            return None;
        }
        let (off0, off1) = if self.loca_long {
            let p = self.loca.offset + gid * 4;
            if p + 8 > self.data.len() {
                return None;
            }
            (
                read_u32(&self.data, p) as usize,
                read_u32(&self.data, p + 4) as usize,
            )
        } else {
            let p = self.loca.offset + gid * 2;
            if p + 4 > self.data.len() {
                return None;
            }
            (
                (read_u16(&self.data, p) as usize) * 2,
                (read_u16(&self.data, p + 2) as usize) * 2,
            )
        };
        if off0 >= off1 {
            return None; // Empty outline (e.g. space)
        }
        let abs0 = self.glyf.offset + off0;
        let abs1 = self.glyf.offset + off1;
        if abs1 <= self.glyf.offset + self.glyf.length && abs1 <= self.data.len() {
            Some((abs0, abs1))
        } else {
            None
        }
    }

    /// Extracts flattened screen-oriented (`+Y` downward) contours in font design units.
    fn decode_glyph_contours(
        &self,
        glyph_id: u16,
        depth: usize,
        state: &mut Outline,
        out_edges: &mut Vec<(f32, f32, f32, f32)>,
    ) {
        if depth > 8 || state.components_left == 0 {
            return;
        }
        state.components_left -= 1;
        let Some((g0, g1)) = self.glyph_data_range(glyph_id) else {
            state.adjust(glyph_id, depth, &mut [], &mut [], &[]);
            return;
        };
        if g1 - g0 < 10 {
            return;
        }
        let num_contours = read_i16(&self.data, g0);

        if num_contours > 0 {
            self.decode_simple_glyph(
                glyph_id,
                depth,
                g0,
                g1,
                num_contours as usize,
                state,
                out_edges,
            );
        } else if num_contours < 0 {
            self.decode_compound_glyph(glyph_id, g0 + 10, g1, depth, state, out_edges);
        }
    }

    fn decode_simple_glyph(
        &self,
        glyph_id: u16,
        depth: usize,
        g0: usize,
        g1: usize,
        num_contours: usize,
        state: &mut Outline,
        out_edges: &mut Vec<(f32, f32, f32, f32)>,
    ) {
        let mut pos = g0 + 10;
        if pos + num_contours * 2 + 2 > g1 {
            return;
        }
        let mut end_pts = Vec::with_capacity(num_contours);
        for _ in 0..num_contours {
            end_pts.push(read_u16(&self.data, pos) as usize);
            pos += 2;
        }
        let Some(&last_pt) = end_pts.last() else {
            return;
        };
        let num_pts = last_pt + 1;
        if num_pts > 8192 || num_pts > state.points_left || end_pts.windows(2).any(|e| e[0] >= e[1])
        {
            return;
        }

        state.points_left -= num_pts;
        let instr_len = read_u16(&self.data, pos) as usize;
        pos += 2 + instr_len;
        if pos > g1 {
            return;
        }

        let mut flags = Vec::with_capacity(num_pts);
        while flags.len() < num_pts && pos < g1 {
            let f = self.data[pos];
            pos += 1;
            flags.push(f);
            if (f & 0x08) != 0 {
                if pos >= g1 {
                    return;
                }
                let repeat = self.data[pos] as usize;
                pos += 1;
                if flags.len() + repeat > num_pts {
                    return;
                }
                flags.resize(flags.len() + repeat, f);
            }
        }
        if flags.len() < num_pts {
            return;
        }

        let mut xs = Vec::with_capacity(num_pts);
        let mut cur_x = 0i32;
        for &f in &flags {
            if (f & 0x02) != 0 {
                if pos >= g1 {
                    return;
                }
                let dx = self.data[pos] as i32;
                pos += 1;
                cur_x += if (f & 0x10) != 0 { dx } else { -dx };
            } else if (f & 0x10) == 0 {
                if pos + 2 > g1 {
                    return;
                }
                cur_x += read_i16(&self.data, pos) as i32;
                pos += 2;
            }
            xs.push(cur_x as f32);
        }

        let mut ys = Vec::with_capacity(num_pts);
        let mut cur_y = 0i32;
        for &f in &flags {
            if (f & 0x04) != 0 {
                if pos >= g1 {
                    return;
                }
                let dy = self.data[pos] as i32;
                pos += 1;
                cur_y += if (f & 0x20) != 0 { dy } else { -dy };
            } else if (f & 0x20) == 0 {
                if pos + 2 > g1 {
                    return;
                }
                cur_y += read_i16(&self.data, pos) as i32;
                pos += 2;
            }
            ys.push(cur_y as f32);
        }

        state.adjust(glyph_id, depth, &mut xs, &mut ys, &end_pts);
        let mut start_idx = 0usize;
        for &end_idx in &end_pts {
            if end_idx >= num_pts || end_idx < start_idx || out_edges.len() >= EDGE_LIMIT {
                break;
            }
            let count = end_idx - start_idx + 1;
            if count >= 2 {
                let mut c_pts: Vec<((f32, f32), bool)> = Vec::with_capacity(count);
                for idx in start_idx..=end_idx {
                    c_pts.push(((xs[idx], -ys[idx]), (flags[idx] & 0x01) != 0));
                }
                flatten_truetype_contour(&c_pts, out_edges);
            }
            start_idx = end_idx + 1;
        }
    }

    fn decode_compound_glyph(
        &self,
        glyph_id: u16,
        mut pos: usize,
        g1: usize,
        depth: usize,
        state: &mut Outline,
        out_edges: &mut Vec<(f32, f32, f32, f32)>,
    ) {
        const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
        const ARGS_ARE_XY_VALUES: u16 = 0x0002;
        const WE_HAVE_A_SCALE: u16 = 0x0008;
        const MORE_COMPONENTS: u16 = 0x0020;
        const WE_HAVE_AN_XY_SCALE: u16 = 0x0040;
        const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;

        let mut components = Vec::new();
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        loop {
            if components.len() >= state.components_left {
                return;
            }
            if pos + 4 > g1 {
                break;
            }
            let flags = read_u16(&self.data, pos);
            let comp_gid = read_u16(&self.data, pos + 2);
            pos += 4;

            let (dx, dy) = if (flags & ARG_1_AND_2_ARE_WORDS) != 0 {
                if pos + 4 > g1 {
                    break;
                }
                let a1 = read_i16(&self.data, pos) as f32;
                let a2 = read_i16(&self.data, pos + 2) as f32;
                pos += 4;
                if (flags & ARGS_ARE_XY_VALUES) != 0 {
                    (a1, a2)
                } else {
                    (0.0, 0.0)
                }
            } else {
                if pos + 2 > g1 {
                    break;
                }
                let a1 = (self.data[pos] as i8) as f32;
                let a2 = (self.data[pos + 1] as i8) as f32;
                pos += 2;
                if (flags & ARGS_ARE_XY_VALUES) != 0 {
                    (a1, a2)
                } else {
                    (0.0, 0.0)
                }
            };

            let mut m00 = 1.0f32;
            let mut m01 = 0.0f32;
            let mut m10 = 0.0f32;
            let mut m11 = 1.0f32;

            if (flags & WE_HAVE_A_SCALE) != 0 {
                if pos + 2 > g1 {
                    break;
                }
                let s = read_i16(&self.data, pos) as f32 / 16384.0;
                pos += 2;
                m00 = s;
                m11 = s;
            } else if (flags & WE_HAVE_AN_XY_SCALE) != 0 {
                if pos + 4 > g1 {
                    break;
                }
                m00 = read_i16(&self.data, pos) as f32 / 16384.0;
                m11 = read_i16(&self.data, pos + 2) as f32 / 16384.0;
                pos += 4;
            } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
                if pos + 8 > g1 {
                    break;
                }
                m00 = read_i16(&self.data, pos) as f32 / 16384.0;
                m01 = read_i16(&self.data, pos + 2) as f32 / 16384.0;
                m10 = read_i16(&self.data, pos + 4) as f32 / 16384.0;
                m11 = read_i16(&self.data, pos + 6) as f32 / 16384.0;
                pos += 8;
            }

            xs.push(dx);
            ys.push(dy);
            components.push((comp_gid, flags, m00, m01, m10, m11));
            if flags & MORE_COMPONENTS == 0 {
                break;
            }
        }
        state.adjust(glyph_id, depth, &mut xs, &mut ys, &[]);
        for (index, (comp_gid, flags, m00, m01, m10, m11)) in components.into_iter().enumerate() {
            if state.components_left == 0 || out_edges.len() >= EDGE_LIMIT {
                return;
            }
            let (dx, dy) = if flags & ARGS_ARE_XY_VALUES != 0 {
                (xs[index], ys[index])
            } else {
                (0., 0.)
            };
            let mut sub_edges = Vec::new();
            self.decode_glyph_contours(comp_gid, depth + 1, state, &mut sub_edges);
            if out_edges.len() + sub_edges.len() > EDGE_LIMIT {
                return;
            }
            for (x0, y0, x1, y1) in sub_edges {
                // Note sub_edges already had `-y` applied, so invert back to font-Y, transform, re-invert!
                let fy0 = -y0;
                let fy1 = -y1;
                let nx0 = m00 * x0 + m10 * fy0 + dx;
                let ny0 = -(m01 * x0 + m11 * fy0 + dy);
                let nx1 = m00 * x1 + m10 * fy1 + dx;
                let ny1 = -(m01 * x1 + m11 * fy1 + dy);
                out_edges.push((nx0, ny0, nx1, ny1));
            }
        }
    }

    /// Rasterizes `glyph_id` at `px_size` into an 8-bit anti-aliased alpha coverage mask.
    pub fn rasterize_glyph(&self, glyph_id: u16, px_size: f32) -> RasterizedGlyph {
        self.rasterize_instance(glyph_id, px_size, None)
    }

    /// Rasterize a CSS-selected instance of a variable TrueType face.
    pub fn rasterize_style(
        &self,
        glyph_id: u16,
        px_size: f32,
        weight: u16,
        italic: bool,
    ) -> RasterizedGlyph {
        self.rasterize_with_axes(glyph_id, px_size, weight, italic, Default::default())
    }

    pub(crate) fn rasterize_with_axes(
        &self,
        glyph_id: u16,
        px_size: f32,
        weight: u16,
        italic: bool,
        variations: ferrum_css::FontVariations,
    ) -> RasterizedGlyph {
        self.rasterize_instance(glyph_id, px_size, self.instance(weight, italic, variations))
    }

    fn rasterize_instance(
        &self,
        glyph_id: u16,
        px_size: f32,
        instance: Option<variation::Instance>,
    ) -> RasterizedGlyph {
        let scale = self.scale_for_pixel_height(px_size);
        let (adv_units, _) = self.glyph_h_metrics(glyph_id);
        let mut state = Outline {
            instance,
            components_left: 128,
            points_left: 16384,
            advance: 0.0,
        };
        let mut raw_edges = Vec::new();
        self.decode_glyph_contours(glyph_id, 0, &mut state, &mut raw_edges);
        let delta = state
            .instance
            .as_ref()
            .and_then(|axes| axes.advance_delta(glyph_id))
            .unwrap_or(state.advance);
        let advance_width = (adv_units as f32 + delta).clamp(0., 65535.) * scale;
        if raw_edges.is_empty() {
            return RasterizedGlyph {
                width: 0,
                height: 0,
                xmin: 0,
                ymin: 0,
                advance_width,
                bitmap: Vec::new(),
            };
        }

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let mut edges = Vec::with_capacity(raw_edges.len());
        for (x0, y0, x1, y1) in raw_edges {
            let sx0 = x0 * scale;
            let sy0 = y0 * scale;
            let sx1 = x1 * scale;
            let sy1 = y1 * scale;
            if (sy0 - sy1).abs() > 1e-5 {
                min_x = min_x.min(sx0.min(sx1));
                min_y = min_y.min(sy0.min(sy1));
                max_x = max_x.max(sx0.max(sx1));
                max_y = max_y.max(sy0.max(sy1));
                edges.push((sx0, sy0, sx1, sy1));
            }
        }

        if edges.is_empty()
            || [min_x, min_y, max_x, max_y]
                .iter()
                .any(|v| !v.is_finite() || v.abs() > 16384.0)
            || max_x - min_x > 1024.0
            || max_y - min_y > 1024.0
        {
            return RasterizedGlyph {
                width: 0,
                height: 0,
                xmin: 0,
                ymin: 0,
                advance_width,
                bitmap: Vec::new(),
            };
        }

        let ix0 = min_x.floor() as i32;
        let iy0 = min_y.floor() as i32;
        let ix1 = max_x.ceil() as i32;
        let iy1 = max_y.ceil() as i32;
        let w = (ix1 - ix0).clamp(1, 512) as usize;
        let h = (iy1 - iy0).clamp(1, 512) as usize;

        // Shift edges to bitmap-local coordinates `(0..w, 0..h)`
        for e in &mut edges {
            e.0 -= ix0 as f32;
            e.1 -= iy0 as f32;
            e.2 -= ix0 as f32;
            e.3 -= iy0 as f32;
        }

        // Analytical signed trapezoid coverage scanline integrator
        let mut bitmap = vec![0u8; w * h];
        let mut accum = vec![0.0f32; w + 1];

        let mut spans_left = 4_194_304usize;
        for py in 0..h {
            accum.fill(0.0);
            let row_top = py as f32;
            let row_bot = (py + 1) as f32;

            for &(x0, y0, x1, y1) in &edges {
                let (ey0, ex0, ey1, ex1, dir) = if y0 < y1 {
                    (y0, x0, y1, x1, 1.0f32)
                } else {
                    (y1, x1, y0, x0, -1.0f32)
                };

                if ey1 <= row_top || ey0 >= row_bot {
                    continue;
                }

                let cy0 = ey0.max(row_top);
                let cy1 = ey1.min(row_bot);
                let dy = cy1 - cy0;
                if dy <= 1e-6 {
                    continue;
                }

                let inv_edy = 1.0 / (ey1 - ey0);
                let cx0 = (ex0 + (cy0 - ey0) * inv_edy * (ex1 - ex0)).clamp(0.0, w as f32);
                let cx1 = (ex0 + (cy1 - ey0) * inv_edy * (ex1 - ex0)).clamp(0.0, w as f32);

                let (lx, rx) = if cx0 <= cx1 { (cx0, cx1) } else { (cx1, cx0) };
                let signed_dy = dir * dy;

                let first_px = (lx.floor() as usize).min(w);
                let last_px = (rx.floor() as usize).min(w);

                let Some(left) = spans_left.checked_sub(last_px - first_px + 1) else {
                    return RasterizedGlyph {
                        width: 0,
                        height: 0,
                        xmin: 0,
                        ymin: 0,
                        advance_width,
                        bitmap: Vec::new(),
                    };
                };
                spans_left = left;
                if first_px == last_px {
                    let mid = (lx + rx) * 0.5 - (first_px as f32);
                    accum[first_px] += signed_dy * (1.0 - mid);
                    if first_px + 1 <= w {
                        accum[first_px + 1] += signed_dy * mid;
                    }
                } else {
                    let dx_inv = 1.0 / (rx - lx);
                    // First partial pixel
                    let x_next = (first_px + 1) as f32;
                    let h0 = (x_next - lx) * dx_inv * signed_dy;
                    let area0 = h0 * (x_next - lx) * 0.5;
                    accum[first_px] += area0;
                    let mut prev_h = h0;
                    let mut running = area0;

                    for px in (first_px + 1)..last_px {
                        let x_edge = (px + 1) as f32;
                        let h_cur = (x_edge - lx) * dx_inv * signed_dy;
                        let trap = (h_cur + prev_h) * 0.5;
                        accum[px] += trap - running;
                        running = trap;
                        prev_h = h_cur;
                    }

                    // Last partial pixel + full remainder to right
                    // Integral over the last cell is the full height minus
                    // just the unfilled triangle at its leading edge.
                    let last_width = rx - last_px as f32;
                    let total_trap = signed_dy * (1.0 - 0.5 * last_width * last_width * dx_inv);
                    if last_px < w {
                        accum[last_px] += total_trap - running;
                    }
                    if last_px + 1 <= w {
                        accum[last_px + 1] += signed_dy - total_trap;
                    }
                }
            }

            let mut coverage = 0.0f32;
            let row_slice = &mut bitmap[py * w..(py + 1) * w];
            for px in 0..w {
                coverage += accum[px];
                let alpha = (coverage.abs().clamp(0.0, 1.0) * 255.0).round() as u8;
                row_slice[px] = alpha;
            }
        }

        RasterizedGlyph {
            width: w as u32,
            height: h as u32,
            xmin: ix0,
            ymin: iy0,
            advance_width,
            bitmap,
        }
    }
}

fn flatten_truetype_contour(pts: &[((f32, f32), bool)], out_edges: &mut Vec<(f32, f32, f32, f32)>) {
    let n = pts.len();
    if n < 2 {
        return;
    }

    let start_pos = if pts[0].1 {
        pts[0].0
    } else if pts[n - 1].1 {
        pts[n - 1].0
    } else {
        (
            (pts[0].0.0 + pts[n - 1].0.0) * 0.5,
            (pts[0].0.1 + pts[n - 1].0.1) * 0.5,
        )
    };

    let mut cur = start_pos;
    let mut i = if pts[0].1 { 1 } else { 0 };

    while i < n && out_edges.len() < EDGE_LIMIT {
        let (p, on_curve) = pts[i];
        if on_curve {
            out_edges.push((cur.0, cur.1, p.0, p.1));
            cur = p;
            i += 1;
        } else {
            let next_idx = (i + 1) % n;
            let (p_next, next_on) = pts[next_idx];
            let end = if next_on {
                if i + 1 < n {
                    i += 2;
                } else {
                    i += 1;
                }
                p_next
            } else {
                i += 1;
                ((p.0 + p_next.0) * 0.5, (p.1 + p_next.1) * 0.5)
            };
            subdivide_quad(cur, p, end, 0, out_edges);
            cur = end;
        }
    }

    if (cur.0 - start_pos.0).abs() > 1e-4 || (cur.1 - start_pos.1).abs() > 1e-4 {
        out_edges.push((cur.0, cur.1, start_pos.0, start_pos.1));
    }
}

fn subdivide_quad(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    depth: u8,
    out: &mut Vec<(f32, f32, f32, f32)>,
) {
    let mx = (p0.0 + 2.0 * p1.0 + p2.0) * 0.25;
    let my = (p0.1 + 2.0 * p1.1 + p2.1) * 0.25;
    let lx = (p0.0 + p2.0) * 0.5;
    let ly = (p0.1 + p2.1) * 0.5;
    let err2 = (mx - lx) * (mx - lx) + (my - ly) * (my - ly);

    if depth >= 5 || err2 <= 0.35 {
        out.push((p0.0, p0.1, p2.0, p2.1));
        return;
    }

    let q0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let q1 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let mid = ((q0.0 + q1.0) * 0.5, (q0.1 + q1.1) * 0.5);
    subdivide_quad(p0, q0, mid, depth + 1, out);
    subdivide_quad(mid, q1, p2, depth + 1, out);
}

fn find_unicode_cmap(data: &[u8], cmap: TableRecord) -> Result<(usize, u16), String> {
    if cmap.length < 4 {
        return Err(String::from("Truncated cmap header"));
    }
    let num_sub = read_u16(data, cmap.offset + 2) as usize;
    let mut best_f12: Option<usize> = None;
    let mut best_f4: Option<usize> = None;

    for i in 0..num_sub {
        let rec = cmap.offset + 4 + i * 8;
        if rec + 8 > cmap.offset + cmap.length {
            break;
        }
        let platform = read_u16(data, rec);
        let encoding = read_u16(data, rec + 2);
        let sub_off = cmap.offset + read_u32(data, rec + 4) as usize;
        if sub_off + 4 > cmap.offset + cmap.length {
            continue;
        }
        let is_unicode = platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10));
        if !is_unicode {
            continue;
        }
        let fmt = read_u16(data, sub_off);
        if fmt == 12 && sub_off + 16 <= cmap.offset + cmap.length {
            best_f12 = Some(sub_off);
        } else if fmt == 4 {
            best_f4 = Some(sub_off);
        }
    }

    if let Some(off) = best_f12 {
        Ok((off, 12))
    } else if let Some(off) = best_f4 {
        Ok((off, 4))
    } else {
        Err(String::from("No Unicode format 4 or 12 cmap found"))
    }
}

fn lookup_cmap_format12(data: &[u8], off: usize, cp: u32) -> u16 {
    if off + 16 > data.len() {
        return 0;
    }
    let num_groups = read_u32(data, off + 12) as usize;
    let groups_start = off + 16;
    if groups_start + num_groups * 12 > data.len() {
        return 0;
    }

    let mut lo = 0usize;
    let mut hi = num_groups;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let g = groups_start + mid * 12;
        let start_char = read_u32(data, g);
        let end_char = read_u32(data, g + 4);
        if cp < start_char {
            hi = mid;
        } else if cp > end_char {
            lo = mid + 1;
        } else {
            let start_gid = read_u32(data, g + 8);
            return u16::try_from(start_gid.saturating_add(cp - start_char)).unwrap_or(0);
        }
    }
    0
}

fn lookup_cmap_format4(data: &[u8], off: usize, cp: u16) -> u16 {
    if off + 14 > data.len() {
        return 0;
    }
    let seg_count_x2 = read_u16(data, off + 6) as usize;
    let seg_count = seg_count_x2 / 2;
    let end_codes = off + 14;
    let start_codes = end_codes + seg_count_x2 + 2;
    let id_deltas = start_codes + seg_count_x2;
    let id_range_offsets = id_deltas + seg_count_x2;

    if id_range_offsets + seg_count_x2 > data.len() {
        return 0;
    }

    let mut lo = 0usize;
    let mut hi = seg_count;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let end_c = read_u16(data, end_codes + mid * 2);
        if cp > end_c {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return 0;
    }
    let start_c = read_u16(data, start_codes + lo * 2);
    if cp < start_c {
        return 0;
    }
    let delta = read_i16(data, id_deltas + lo * 2);
    let range_off_pos = id_range_offsets + lo * 2;
    let range_off = read_u16(data, range_off_pos) as usize;

    if range_off == 0 {
        (cp as i32 + delta as i32).rem_euclid(65536) as u16
    } else {
        let glyph_addr = range_off_pos + range_off + ((cp - start_c) as usize) * 2;
        if glyph_addr + 2 > data.len() {
            return 0;
        }
        let g = read_u16(data, glyph_addr);
        if g == 0 {
            0
        } else {
            (g as i32 + delta as i32).rem_euclid(65536) as u16
        }
    }
}

fn parse_kern_table(data: &[u8], kern: TableRecord) -> HashMap<u32, i16> {
    let mut map = HashMap::new();
    if kern.length < 4 || kern.offset + 4 > data.len() {
        return map;
    }
    let version = read_u16(data, kern.offset);
    if version != 0 {
        return map;
    }
    let n_tables = read_u16(data, kern.offset + 2) as usize;
    let mut pos = kern.offset + 4;

    for _ in 0..n_tables {
        if pos + 6 > kern.offset + kern.length {
            break;
        }
        let sub_len = read_u16(data, pos + 2) as usize;
        let coverage = read_u16(data, pos + 4);
        let format = coverage >> 8;
        let horizontal = (coverage & 0x01) != 0 && (coverage & 0x04) == 0;
        if sub_len < 6 || pos + sub_len > kern.offset + kern.length {
            break;
        }
        if format == 0 && horizontal && sub_len >= 14 {
            let n_pairs = read_u16(data, pos + 6) as usize;
            let mut p = pos + 14;
            for _ in 0..n_pairs {
                if p + 6 > pos + sub_len || map.len() >= 131072 {
                    break;
                }
                let left = read_u16(data, p) as u32;
                let right = read_u16(data, p + 2) as u32;
                let val = read_i16(data, p + 4);
                map.insert((left << 16) | right, val);
                p += 6;
            }
        }
        pos += sub_len;
    }
    map
}

#[inline]
fn read_u16(d: &[u8], o: usize) -> u16 {
    if o + 2 <= d.len() {
        u16::from_be_bytes([d[o], d[o + 1]])
    } else {
        0
    }
}

#[inline]
fn read_i16(d: &[u8], o: usize) -> i16 {
    if o + 2 <= d.len() {
        i16::from_be_bytes([d[o], d[o + 1]])
    } else {
        0
    }
}

#[inline]
fn read_u32(d: &[u8], o: usize) -> u32 {
    if o + 4 <= d.len() {
        u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
    } else {
        0
    }
}
