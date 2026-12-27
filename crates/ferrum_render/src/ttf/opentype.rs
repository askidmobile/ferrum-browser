//! Bounded horizontal OpenType features. Read offsets in the original
//! validated sfnt table instead of expanding class pairs into a matrix.
use super::{TableRecord, TrueTypeFont, variation::Instance};
use std::collections::HashMap;

const DEFAULT: u16 = 1;
const SCRIPTS: [&[u8; 4]; 12] = [
    b"DFLT", b"latn", b"cyrl", b"grek", b"armn", b"hebr", b"arab", b"geor", b"thai", b"deva",
    b"hani", b"hang",
];
pub(crate) fn script(ch: char) -> u16 {
    1 << match ch as u32 {
        0x0041..=0x005a | 0x0061..=0x007a | 0x00c0..=0x024f | 0x1e00..=0x1eff => 1,
        0x0400..=0x052f | 0x2de0..=0x2dff | 0xa640..=0xa69f => 2,
        0x0370..=0x03ff | 0x1f00..=0x1fff => 3,
        0x530..=0x58f => 4,
        0x590..=0x5ff => 5,
        0x600..=0x6ff | 0x750..=0x77f | 0x8a0..=0x8ff => 6,
        0x10a0..=0x10ff | 0x1c90..=0x1cbf => 7,
        0xe00..=0xe7f => 8,
        0x900..=0x97f => 9,
        0x3400..=0x9fff | 0x20000..=0x2ffff => 10,
        0xac00..=0xd7af => 11,
        _ => 0,
    }
}

#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn at(self, i: usize) -> Option<Self> {
        Some(Self(self.0.get(i..)?))
    }
    fn u16(self, i: usize) -> Option<usize> {
        Some(u16::from_be_bytes(self.0.get(i..i + 2)?.try_into().ok()?) as usize)
    }
    fn u32(self, i: usize) -> Option<usize> {
        Some(u32::from_be_bytes(self.0.get(i..i + 4)?.try_into().ok()?) as usize)
    }
    fn rel(self, i: usize) -> Option<Self> {
        let off = self.u16(i)?;
        if off == 0 {
            return None;
        }
        self.at(off)
    }
    fn item(self, i: usize, base: usize) -> Option<Self> {
        if i >= self.u16(base)? {
            return None;
        }
        self.rel(base + 2 + 2 * i)
    }
    /// Search records ordered by their first glyph id. All subsequent
    /// reads remain checked, even in a font with unsorted ranges.
    fn find(
        self,
        start: usize,
        count: usize,
        stride: usize,
        gid: usize,
        range: bool,
    ) -> Option<(usize, usize)> {
        let (mut low, mut high) = (0, count);
        while low < high {
            let mid = (low + high) / 2;
            let pos = start + mid * stride;
            if gid < self.u16(pos)? {
                high = mid;
            } else if gid > self.u16(pos + if range { 2 } else { 0 })? {
                low = mid + 1;
            } else {
                return Some((mid, pos));
            }
        }
        None
    }
    fn coverage(self, gid: usize) -> Option<usize> {
        let n = self.u16(2)?;
        match self.u16(0)? {
            1 => Some(self.find(4, n, 2, gid, false)?.0),
            2 => {
                let pos = self.find(4, n, 6, gid, true)?.1;
                Some(self.u16(pos + 4)? + gid.checked_sub(self.u16(pos)?)?)
            }
            _ => None,
        }
    }
    fn class(self, gid: usize) -> Option<usize> {
        match self.u16(0)? {
            1 => {
                let first = self.u16(2)?;
                if gid < first || gid - first >= self.u16(4)? {
                    return Some(0);
                }
                self.u16(6 + 2 * (gid - first))
            }
            2 => {
                let Some((_, pos)) = self.find(4, self.u16(2)?, 6, gid, true) else {
                    return Some(0);
                };
                self.u16(pos + 4)
            }
            _ => None,
        }
    }
}
#[derive(Default, Clone)]
struct Lookup {
    optional: u16,
    required: u16,
    subtables: Vec<usize>,
}
#[derive(Default, Clone)]
struct Plan {
    table: Option<TableRecord>,
    scripts: u16,
    lookups: Vec<Lookup>,
}
impl Plan {
    fn read(data: &[u8], rec: TableRecord, pair: bool) -> Option<Self> {
        let table = Bytes(&data[rec.offset..rec.offset + rec.length]);
        if table.u16(0)? != 1 {
            return None;
        }
        let script_list = table.rel(4)?;
        let features = table.rel(6)?;
        let lookup_list = table.rel(8)?;
        let mut flags = vec![(0u16, 0u16); lookup_list.u16(0)?.min(4096)];
        let mut scripts = 0u16;
        let mut budget = 16384usize;
        for i in 0..script_list.u16(0)?.min(512) {
            let pos = 2 + i * 6;
            let tag = script_list.0.get(pos..pos + 4)?;
            let Some(index) = SCRIPTS.iter().position(|known| *known == tag) else {
                continue;
            };
            let lang_bit = 1u16 << index;
            if scripts & lang_bit != 0 {
                continue;
            }
            let script = script_list.rel(pos + 4)?;
            let Some(lang) = script.rel(0) else {
                continue;
            };
            scripts |= lang_bit;
            let count = lang.u16(4)?.min(1024);
            for j in 0..=count {
                let f = if j == 0 {
                    lang.u16(2)?
                } else {
                    lang.u16(4 + 2 * j)?
                };
                if f == 65535 || f >= features.u16(0)? {
                    continue;
                }
                let pos = 2 + 6 * f;
                let tag = features.0.get(pos..pos + 4)?;
                let required = match (pair, tag) {
                    (true, b"kern") | (false, b"liga" | b"clig") => false,
                    (false, b"rlig") => true,
                    _ => continue,
                };
                let feature = features.rel(pos + 4)?;
                let n = feature.u16(2)?.min(512);
                budget = budget.checked_sub(n)?;
                for k in 0..n {
                    if let Some(flag) = flags.get_mut(feature.u16(4 + 2 * k)?) {
                        if required {
                            flag.1 |= lang_bit;
                        } else {
                            flag.0 |= lang_bit;
                        }
                    }
                }
            }
        }
        let mut lookups = Vec::new();
        let mut total = 0;
        let (normal, extension) = if pair { (2, 9) } else { (4, 7) };
        for (i, (optional, required)) in flags.into_iter().enumerate() {
            if optional | required == 0 {
                continue;
            }
            let lookup = lookup_list.item(i, 0)?;
            let kind = lookup.u16(0)?;
            if kind != normal && kind != extension {
                continue;
            }
            let mut subtables = Vec::new();
            for j in 0..lookup.u16(4)?.min(128) {
                let mut sub = lookup.item(j, 4)?;
                if kind == extension {
                    if sub.u16(0)? != 1 || sub.u16(2)? != normal {
                        continue;
                    }
                    sub = sub.at(sub.u32(4)?)?;
                }
                if !matches!(sub.u16(0)?, 1 | 2) {
                    continue;
                }
                subtables.push(table.0.len() - sub.0.len());
                total += 1;
                if total >= 256 {
                    break;
                }
            }
            if !subtables.is_empty() {
                lookups.push(Lookup {
                    optional,
                    required,
                    subtables,
                });
            }
            if total >= 256 || lookups.len() >= 64 {
                break;
            }
        }
        Some(Self {
            table: Some(rec),
            scripts,
            lookups,
        })
    }
    fn data<'a>(&self, data: &'a [u8]) -> Option<Bytes<'a>> {
        let t = self.table?;
        Some(Bytes(&data[t.offset..t.offset + t.length]))
    }
    fn mask(&self, script: u16) -> u16 {
        if self.scripts & script != 0 {
            script
        } else if self.scripts & DEFAULT != 0 {
            DEFAULT
        } else if script == DEFAULT {
            2
        } else {
            DEFAULT
        }
    }
}
#[derive(Default, Clone)]
pub(super) struct Tables {
    kern: Plan,
    liga: Plan,
    store: Option<TableRecord>,
}
impl Tables {
    pub(super) fn read(data: &[u8], tables: &HashMap<[u8; 4], TableRecord>) -> Self {
        let plan = |tag: &[u8; 4], pair| {
            tables
                .get(tag)
                .and_then(|&t| Plan::read(data, t, pair))
                .unwrap_or_default()
        };
        let store = tables.get(b"GDEF").and_then(|t| {
            let bytes = Bytes(&data[t.offset..t.offset + t.length]);
            if bytes.u16(0)? != 1 || bytes.u16(2)? < 3 {
                return None;
            }
            let pos = bytes.u32(14)?;
            if pos == 0 || pos >= t.length {
                return None;
            }
            Some(TableRecord {
                offset: t.offset + pos,
                length: t.length - pos,
            })
        });
        Self {
            kern: plan(b"GPOS", true),
            liga: plan(b"GSUB", false),
            store,
        }
    }
    pub(super) fn memory(&self) -> usize {
        [&self.kern, &self.liga]
            .iter()
            .map(|plan| {
                plan.lookups.capacity() * std::mem::size_of::<Lookup>()
                    + plan
                        .lookups
                        .iter()
                        .map(|l| l.subtables.capacity() * std::mem::size_of::<usize>())
                        .sum::<usize>()
            })
            .sum()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Offset {
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}
impl Offset {
    fn add(&mut self, offset: Self) {
        self.x += offset.x;
        self.y += offset.y;
        self.advance += offset.advance;
    }
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Pair {
    pub left: Offset,
    pub right: Offset,
    pub skip: u64,
}
struct Variation<'a> {
    settings: ferrum_css::FontVariations,
    font: &'a TrueTypeFont,
    weight: u16,
    italic: bool,
    axes: Option<Option<Instance<'a>>>,
}
impl Variation<'_> {
    fn delta(&mut self, table: Bytes<'_>, pos: usize) -> Option<f32> {
        let store = self.font.layout.store?;
        if self.weight == 0 {
            return None;
        }
        let idx = table.rel(pos)?;
        if idx.u16(4)? != 0x8000 {
            return None;
        }
        let instance = self
            .axes
            .get_or_insert_with(|| self.font.instance(self.weight, self.italic, self.settings))
            .as_ref()?;
        instance.positioning_delta(
            &self.font.data[store.offset..store.offset + store.length],
            idx.u16(0)?,
            idx.u16(2)?,
        )
    }
}
impl Bytes<'_> {
    fn values(
        self,
        mut pos: usize,
        format: usize,
        variation: &mut Variation<'_>,
    ) -> Option<Offset> {
        let mut out = Offset::default();
        for bit in 0..8 {
            if format & (1 << bit) == 0 {
                continue;
            }
            let v = if bit < 4 {
                self.u16(pos)? as i16 as f32
            } else {
                variation.delta(self, pos).unwrap_or(0.)
            };
            match bit % 4 {
                0 => out.x += v,
                1 => out.y += v,
                2 => out.advance += v,
                _ => {}
            }
            pos += 2;
        }
        Some(out)
    }
    fn pair(self, a: usize, b: usize, axes: &mut Variation<'_>) -> Option<(Offset, Offset, bool)> {
        let idx = self.rel(2)?.coverage(a)?;
        let (fa, fb) = (self.u16(4)?, self.u16(6)?);
        if (fa | fb) > 255 {
            return None;
        }
        let first_size = 2 * fa.count_ones() as usize;
        let bytes = first_size + 2 * fb.count_ones() as usize;
        let (table, pos) = match self.u16(0)? {
            1 => {
                let set = self.item(idx, 8)?;
                let pos = set.find(2, set.u16(0)?, 2 + bytes, b, false)?.1;
                (set, pos + 2)
            }
            2 => {
                let (x, y) = (self.rel(8)?.class(a)?, self.rel(10)?.class(b)?);
                let width = self.u16(14)?;
                if x >= self.u16(12)? || y >= width {
                    return None;
                }
                (self, 16 + (x * width + y) * bytes)
            }
            _ => return None,
        };
        let left = table.values(pos, fa, axes)?;
        let right = table.values(pos + first_size, fb, axes)?;
        Some((left, right, fb != 0))
    }
    fn ligature(self, first: usize, tail: &[u16], glyph_count: u16) -> Option<(u16, usize)> {
        if self.u16(0)? != 1 {
            return None;
        }
        let index = self.rel(2)?.coverage(first)?;
        let set = self.item(index, 4)?;
        for i in 0..set.u16(0)?.min(128) {
            let seq = set.item(i, 0)?;
            let gid = seq.u16(0)? as u16;
            let size = seq.u16(2)?;
            if gid == 0 || gid >= glyph_count || size < 2 || size > tail.len() + 1 {
                continue;
            }
            if tail[..size - 1]
                .iter()
                .enumerate()
                .all(|(i, &v)| seq.u16(4 + 2 * i) == Some(v as usize))
            {
                return Some((gid, size - 1));
            }
        }
        None
    }
}

impl TrueTypeFont {
    /// The second glyph starts the following pair except when an explicit
    /// second ValueRecord advances this lookup past both glyphs.
    #[cfg(test)]
    fn positioning(
        &self,
        left: u16,
        right: u16,
        script: u16,
        weight: u16,
        italic: bool,
        skip: u64,
    ) -> Pair {
        self.positioning_with_axes(
            left,
            right,
            script,
            weight,
            italic,
            Default::default(),
            skip,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn positioning_with_axes(
        &self,
        left: u16,
        right: u16,
        script: u16,
        weight: u16,
        italic: bool,
        settings: ferrum_css::FontVariations,
        skip: u64,
    ) -> Pair {
        let mut result = Pair::default();
        let plan = &self.layout.kern;
        if plan.lookups.is_empty() {
            result.left.advance = self.kern_advance(left, right, 1.);
            return result;
        }
        let Some(data) = plan.data(&self.data) else {
            return result;
        };
        let mask = plan.mask(script);
        let mut variation = Variation {
            settings,
            font: self,
            weight,
            italic,
            axes: None,
        };
        for (idx, lookup) in plan.lookups.iter().enumerate() {
            if lookup.optional & mask == 0 || skip & (1 << idx) != 0 {
                continue;
            }
            for &off in &lookup.subtables {
                if let Some((l, r, done)) = data
                    .at(off)
                    .and_then(|s| s.pair(left as usize, right as usize, &mut variation))
                {
                    result.left.add(l);
                    result.right.add(r);
                    if done {
                        result.skip |= 1 << idx;
                    }
                    break;
                }
            }
        }
        result
    }
    pub(crate) fn starts_ligature(&self, id: u16, script: u16, optional: bool) -> bool {
        let plan = &self.layout.liga;
        if plan.lookups.is_empty() {
            return false;
        }
        let Some(data) = plan.data(&self.data) else {
            return false;
        };
        let mask = plan.mask(script);
        plan.lookups.iter().any(|lookup| {
            (lookup.required & mask != 0 || optional && lookup.optional & mask != 0)
                && lookup.subtables.iter().any(|off| {
                    data.at(*off)
                        .and_then(|s| s.rel(2)?.coverage(id as usize))
                        .is_some()
                })
        })
    }
    pub(crate) fn ligature(
        &self,
        glyphs: &[u16],
        script: u16,
        optional: bool,
    ) -> Option<(u16, usize)> {
        let plan = &self.layout.liga;
        let data = plan.data(&self.data)?;
        let mask = plan.mask(script);
        let mut id = *glyphs.first()?;
        let mut consumed = 1;
        for lookup in &plan.lookups {
            if consumed == glyphs.len() {
                break;
            }
            if (lookup.required & mask) == 0 && (!optional || lookup.optional & mask == 0) {
                continue;
            }
            for &off in &lookup.subtables {
                if let Some((new, extra)) = data
                    .at(off)
                    .and_then(|s| s.ligature(id as usize, &glyphs[consumed..], self.num_glyphs))
                {
                    consumed += extra;
                    id = new;
                    break;
                }
            }
        }
        (consumed > 1).then_some((id, consumed))
    }
    /// When HVAR is absent, variable advances can still be determined by
    /// gvar's phantom points. Let the caller reuse the outline in that case.
    pub(crate) fn advance_units(
        &self,
        id: u16,
        weight: u16,
        italic: bool,
        settings: ferrum_css::FontVariations,
    ) -> Option<f32> {
        let base = self.glyph_h_metrics(id).0 as f32;
        if weight != 0
            && let Some(instance) = self.instance(weight, italic, settings)
        {
            return Some((base + instance.advance_delta(id)?).clamp(0., 65535.));
        }
        Some(base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(out: &mut Vec<u8>, xs: &[u16]) {
        for x in xs {
            out.extend(x.to_be_bytes());
        }
    }
    fn table(tag: &[u8; 4], kind: u16, sub: &[u16]) -> Vec<u8> {
        let mut v = Vec::new();
        words(&mut v, &[1, 0, 10, 30, 44, 1]);
        v.extend(b"latn");
        words(&mut v, &[8, 4, 0, 0, 0xffff, 1, 0, 1]);
        v.extend(tag);
        words(&mut v, &[8, 0, 1, 0, 1, 4, kind, 0, 1, 8]);
        words(&mut v, sub);
        v
    }
    fn font(data: Vec<u8>, tag: [u8; 4]) -> TrueTypeFont {
        let r = TableRecord {
            offset: 0,
            length: data.len(),
        };
        let data: std::sync::Arc<[u8]> = data.into();
        TrueTypeFont {
            layout: Tables::read(&data, &HashMap::from([(tag, r)])),
            data,
            variations: None,
            units_per_em: 1000,
            ascent: 800,
            descent: -200,
            line_gap: 0,
            loca_long: false,
            num_glyphs: 100,
            num_h_metrics: 5,
            hmtx: r,
            loca: r,
            glyf: r,
            cmap_subtable_off: 0,
            cmap_end: 0,
            cmap_format: 0,
            kern_pairs: Default::default(),
        }
    }
    #[test]
    fn sorted_pairs_include_second_value_and_follow_the_script() {
        let data = table(
            b"kern",
            2,
            &[
                1,
                12,
                4,
                1,
                1,
                18,
                1,
                1,
                7,
                2,
                8,
                (-40i16) as u16,
                2,
                9,
                (-80i16) as u16,
                5,
            ],
        );
        let f = font(data.clone(), *b"GPOS");
        let p = f.positioning(7, 9, script('A'), 0, false, 0);
        assert_eq!((p.left.advance, p.right.x, p.skip), (-80., 5., 1));
        assert_eq!(
            f.positioning(7, 8, script('A'), 0, false, p.skip)
                .left
                .advance,
            0.
        );
        assert_eq!(
            f.positioning(7, 8, script('Ж'), 0, false, 0).left.advance,
            0.
        );
        assert_eq!(
            f.positioning(7, 8, script('T'), 0, false, 0).left.advance,
            -40.
        );
        for len in 0..data.len() {
            let f = font(data[..len].to_vec(), *b"GPOS");
            assert_eq!(
                f.positioning(7, 9, script('A'), 0, false, 0).left.advance,
                0.
            );
        }
    }
    #[test]
    fn extended_lookup_and_coverage_class_ranges() {
        let data = table(
            b"kern",
            9,
            &[
                1,
                2,
                0,
                8,
                2,
                24,
                4,
                0,
                34,
                42,
                2,
                2,
                0,
                0,
                0,
                (-67i16) as u16,
                2,
                1,
                7,
                7,
                0,
                1,
                7,
                1,
                1,
                2,
                1,
                8,
                9,
                1,
            ],
        );
        let f = font(data, *b"GPOS");
        for id in 8..=9 {
            let pair = f.positioning(7, id, script('A'), 0, false, 0);
            assert_eq!((pair.left.advance, pair.skip), (-67., 0));
        }
        assert_eq!(
            f.positioning(7, 10, script('A'), 0, false, 0).left.advance,
            0.
        );
    }
    #[test]
    fn ligatures_match_all_components_in_order_and_respect_css() {
        let data = table(b"liga", 4, &[1, 8, 1, 14, 1, 1, 7, 1, 4, 15, 3, 8, 9]);
        let f = font(data, *b"GSUB");
        assert!(f.starts_ligature(7, script('f'), true));
        assert!(!f.starts_ligature(7, script('f'), false));
        assert_eq!(f.ligature(&[7, 8, 9], script('f'), true), Some((15, 3)));
        assert_eq!(f.ligature(&[7, 9, 8], script('f'), true), None);
        assert_eq!(f.ligature(&[7, 8, 9], script('f'), false), None);
    }
}
