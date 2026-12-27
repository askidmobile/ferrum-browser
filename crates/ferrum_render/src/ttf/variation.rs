//! TrueType OpenType variations. Compute a bounded set of normalized axes
//! for the requested CSS face. Glyph and metric deltas stay in design
//! units until the ordinary TrueType rasterizer applies the pixel scale.

use super::{TableRecord, TrueTypeFont};
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) struct Tables {
    axes: TableRecord,
    mapping: Option<TableRecord>,
    glyphs: TableRecord,
    metrics: Option<TableRecord>,
}

impl Tables {
    pub(super) fn memory(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    pub(super) fn read(t: &HashMap<[u8; 4], TableRecord>) -> Option<Self> {
        Some(Self {
            axes: *t.get(b"fvar")?,
            mapping: t.get(b"avar").copied(),
            glyphs: *t.get(b"gvar")?,
            metrics: t.get(b"HVAR").copied(),
        })
    }
}

#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn at(self, offset: usize) -> Option<Self> {
        Some(Self(self.0.get(offset..)?))
    }
    fn part(&mut self, n: usize) -> Option<Self> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(Self(a))
    }
    fn byte(&mut self) -> Option<usize> {
        Some(self.part(1)?.0[0] as usize)
    }
    fn word(&mut self) -> Option<usize> {
        Some(u16::from_be_bytes(self.part(2)?.0.try_into().ok()?) as usize)
    }
    fn dword(&mut self) -> Option<usize> {
        Some(u32::from_be_bytes(self.part(4)?.0.try_into().ok()?) as usize)
    }
    fn fixed(&mut self) -> Option<f32> {
        Some(self.dword()? as i32 as f32 / 65536.)
    }
    fn normalized(&mut self) -> Option<f32> {
        Some(self.word()? as i16 as f32 / 16384.)
    }
}

pub(super) struct Instance<'a> {
    coords: Vec<f32>,
    gvar: Reader<'a>,
    hvar: Option<Reader<'a>>,
}

impl TrueTypeFont {
    pub(super) fn instance(
        &self,
        weight: u16,
        italic: bool,
        settings: ferrum_css::FontVariations,
    ) -> Option<Instance<'_>> {
        let tables = self.variations?;
        let data = |r: TableRecord| Reader(&self.data[r.offset..r.offset + r.length]);
        let table = data(tables.axes);
        let mut hdr = table.at(4)?;
        let mut axes = table.at(hdr.word()?)?;
        hdr.word()?;
        let n = hdr.word()?;
        let size = hdr.word()?;
        if n == 0 || n > 16 || size < 20 {
            return None;
        }
        let mut coords = Vec::with_capacity(n);
        for _ in 0..n {
            let mut axis = axes.part(size)?;
            let tag = axis.part(4)?.0;
            let min = axis.fixed()?;
            let default = axis.fixed()?;
            let max = axis.fixed()?;
            if min > default || default > max {
                return None;
            }
            let value = settings.get(tag).unwrap_or_else(|| match tag {
                b"wght" => weight as f32,
                b"ital" if italic => 1.,
                b"slnt" if italic => {
                    if min < 0. {
                        -14.
                    } else {
                        14.
                    }
                }
                _ => default,
            })
            .clamp(min, max);
            let mut coord = if value == default {
                0.
            } else if value < default {
                (value - default) / (default - min)
            } else {
                (value - default) / (max - default)
            };
            coord = (coord * 16384.).round() / 16384.;
            coords.push(coord);
        }
        if coords.iter().all(|&v| v == 0.) {
            return None;
        }
        if let Some(r) = tables.mapping {
            let mut map = data(r).at(6)?;
            if map.word()? != n {
                return None;
            }
            for coord in &mut coords {
                let pairs = map.word()?;
                if pairs > 512 {
                    return None;
                }
                let mut previous = (-1., -1.);
                let val = *coord;
                for _ in 0..pairs {
                    let x = map.normalized()?;
                    let y = map.normalized()?;
                    if x < previous.0 {
                        return None;
                    }
                    if val > previous.0 && val <= x {
                        let mapped =
                            previous.1 + (y - previous.1) * (val - previous.0) / (x - previous.0);
                        *coord = (mapped * 16384.).round() / 16384.;
                    }
                    previous = (x, y);
                }
            }
        }
        Some(Instance {
            coords,
            gvar: data(tables.glyphs),
            hvar: tables.metrics.map(data),
        })
    }
}

fn scalar(value: f32, start: f32, peak: f32, end: f32) -> f32 {
    if peak == 0. || start > peak || end < peak || (start < 0. && end > 0.) || value == peak {
        1.
    } else if value <= start || value >= end {
        0.
    } else if value < peak {
        (value - start) / (peak - start)
    } else {
        (end - value) / (end - peak)
    }
}

fn point_numbers(data: &mut Reader, limit: usize) -> Option<Vec<usize>> {
    let mut count = data.byte()?;
    if count & 128 != 0 {
        count = (count & 127) * 256 + data.byte()?;
    }
    if count > limit {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    let mut pos = 0;
    while out.len() < count {
        let control = data.byte()?;
        let run = (control & 127) + 1;
        if out.len() + run > count {
            return None;
        }
        for _ in 0..run {
            pos += if control & 128 != 0 {
                data.word()?
            } else {
                data.byte()?
            };
            if pos >= limit {
                return None;
            }
            out.push(pos);
        }
    }
    Some(out)
}

fn deltas(data: &mut Reader, count: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let control = data.byte()?;
        let n = (control & 63) + 1;
        if out.len() + n > count {
            return None;
        }
        for _ in 0..n {
            let value = match control >> 6 {
                0 => data.byte()? as i8 as f32,
                1 => data.word()? as i16 as f32,
                _ => 0.,
            };
            out.push(value);
        }
    }
    Some(out)
}

fn between(v: f32, a: f32, b: f32, da: f32, db: f32) -> f32 {
    if da == db {
        da
    } else if a == b {
        0.
    } else {
        da + (db - da) * ((v - a) / (b - a)).clamp(0., 1.)
    }
}

// Infer missing adjustments independently on each contour, including the
// wraparound segment. Components and phantom points never participate.
fn interpolate(
    base: &[f32],
    ends: &[usize],
    referenced: &[bool],
    values: &mut [f32],
) -> Option<()> {
    let mut start = 0;
    for &end in ends {
        if start > end || end >= base.len() {
            return None;
        }
        if let Some(first) = (start..=end).find(|&i| referenced[i]) {
            let mut current = first;
            loop {
                let next = (current + 1..=end)
                    .find(|&i| referenced[i])
                    .unwrap_or(first);
                let mut j = current;
                loop {
                    j = if j == end { start } else { j + 1 };
                    if j == next {
                        break;
                    }
                    values[j] = between(
                        base[j],
                        base[current],
                        base[next],
                        values[current],
                        values[next],
                    );
                }
                if next == first {
                    break;
                }
                current = next;
            }
        }
        start = end + 1;
    }
    Some(())
}

impl Instance<'_> {
    pub(super) fn adjustments(
        &self,
        id: u16,
        x: &[f32],
        y: &[f32],
        ends: &[usize],
    ) -> Option<Vec<[f32; 2]>> {
        let gid = id as usize;
        let n = self.coords.len();
        if x.len() != y.len() {
            return None;
        }
        let points = x.len() + 4;
        let mut hdr = self.gvar.at(4)?;
        if hdr.word()? != n {
            return None;
        }
        let shared_count = hdr.word()?;
        let shared = self.gvar.at(hdr.dword()?)?;
        if gid >= hdr.word()? {
            return None;
        }
        let long = hdr.word()? & 1 != 0;
        let data = self.gvar.at(hdr.dword()?)?;
        let mut offsets = hdr.at(gid * if long { 4 } else { 2 })?;
        let mut offset = || {
            if long {
                offsets.dword()
            } else {
                Some(offsets.word()? * 2)
            }
        };
        let mut headers = Reader(data.0.get(offset()?..offset()?)?);
        let descriptor = headers.word()?;
        let count = descriptor & 4095;
        if count > 512 || count * points > 1_048_576 {
            return None;
        }
        let mut payload = headers.at(0)?;
        let start = headers.word()?.checked_sub(2)?;
        payload = payload.at(start)?;
        if start < 2 {
            return None;
        }
        headers = headers.part(start - 2)?;
        let common = if descriptor & 0x8000 != 0 {
            point_numbers(&mut payload, points)?
        } else {
            Vec::new()
        };
        let mut result = vec![[0.; 2]; points];
        for _ in 0..count {
            let mut chunk = payload.part(headers.word()?)?;
            let flags = headers.word()?;
            let mut peak = if flags & 0x8000 != 0 {
                headers.part(n * 2)?
            } else {
                let index = flags & 4095;
                if index >= shared_count {
                    return None;
                }
                shared.at(index * n * 2)?
            };
            let mut range = if flags & 0x4000 != 0 {
                Some((headers.part(n * 2)?, headers.part(n * 2)?))
            } else {
                None
            };
            let mut factor = 1.;
            for &v in &self.coords {
                let p = peak.normalized()?;
                let (a, b) = if let Some((low, high)) = &mut range {
                    (low.normalized()?, high.normalized()?)
                } else {
                    (p.min(0.), p.max(0.))
                };
                factor *= scalar(v, a, p, b);
            }
            if factor == 0. {
                continue;
            }
            let local;
            let selected = if flags & 0x2000 != 0 {
                local = point_numbers(&mut chunk, points)?;
                &local
            } else {
                &common
            };
            let len = if selected.is_empty() {
                points
            } else {
                selected.len()
            };
            for (axis, base) in [x, y].into_iter().enumerate() {
                let raw = deltas(&mut chunk, len)?;
                let values = if selected.is_empty() {
                    raw
                } else {
                    let mut used = vec![false; points];
                    let mut full = vec![0.; points];
                    for (&i, d) in selected.iter().zip(raw) {
                        used[i] = true;
                        full[i] += d;
                    }
                    interpolate(base, ends, &used, &mut full)?;
                    full
                };
                for (p, d) in result.iter_mut().zip(values) {
                    p[axis] += factor * d;
                }
            }
        }
        Some(result)
    }

    pub(super) fn advance_delta(&self, id: u16) -> Option<f32> {
        let table = self.hvar?;
        let mut hdr = table.at(4)?;
        let store = table.at(hdr.dword()?)?;
        let map = hdr.dword()?;
        let (outer, inner) = if map == 0 {
            (0, id as usize)
        } else {
            let mut src = table.at(map)?;
            let format = src.byte()?;
            let flags = src.byte()?;
            let count = match format {
                0 => src.word()?,
                1 => src.dword()?,
                _ => return None,
            };
            let size = ((flags >> 4) & 3) + 1;
            let width = (flags & 15) + 1;
            let index = (id as usize).min(count.checked_sub(1)?);
            let mut entry = src.at(index * size)?;
            let mut v = 0;
            for _ in 0..size {
                v = (v << 8) + entry.byte()?;
            }
            (v >> width, v & ((1 << width) - 1))
        };
        self.item_delta(store, outer, inner)
    }

    pub(super) fn positioning_delta(
        &self,
        store: &[u8],
        outer: usize,
        inner: usize,
    ) -> Option<f32> {
        self.item_delta(Reader(store), outer, inner)
    }

    fn item_delta(&self, store: Reader<'_>, outer: usize, inner: usize) -> Option<f32> {
        let mut hdr = store;
        if hdr.word()? != 1 {
            return None;
        }
        let mut regions = store.at(hdr.dword()?)?;
        if outer >= hdr.word()? || regions.word()? != self.coords.len() {
            return None;
        }
        let total = regions.word()?;
        let mut items = store.at(hdr.at(outer * 4)?.dword()?)?;
        if inner >= items.word()? {
            return None;
        }
        let word_count = items.word()?;
        let long = word_count & 0x8000 != 0;
        let words = word_count & 0x7fff;
        let n = items.word()?;
        if words > n || n > 1024 {
            return None;
        }
        let mut indices = items.part(2 * n)?;
        let mut row = items.at(inner * (n + words) * if long { 2 } else { 1 })?;
        let mut sum = 0.;
        for i in 0..n {
            let index = indices.word()?;
            if index >= total {
                return None;
            }
            let mut region = regions.at(index * self.coords.len() * 6)?;
            let mut scale = 1.;
            for &v in &self.coords {
                scale *= scalar(
                    v,
                    region.normalized()?,
                    region.normalized()?,
                    region.normalized()?,
                );
            }
            let delta = match (long, i < words) {
                (true, true) => row.dword()? as i32,
                (false, false) => row.byte()? as i8 as i32,
                _ => row.word()? as i16 as i32,
            };
            sum += scale * delta as f32;
        }
        Some(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_contour_wraps_without_changing_phantom_points() {
        let mut values = [0., 2., 0., 12., 0., 13., 0., 0., 0.];
        interpolate(
            &[5., 0., 7., 10., 1.],
            &[4],
            &[false, true, false, true, false],
            &mut values,
        )
        .unwrap();
        assert_eq!(values, [7., 2., 9., 12., 3., 13., 0., 0., 0.]);
        assert_eq!(scalar(0.5, 0., 1., 1.), 0.5);
        assert_eq!(scalar(-0.5, 0., 1., 1.), 0.);
        assert_eq!(scalar(-0.75, -1., -0.5, 0.), 0.5);
    }

    #[test]
    fn mixed_run_formats_and_validation() {
        let packed = [4, 1, 0, 2, 129, 1, 0, 0, 1];
        assert_eq!(
            point_numbers(&mut Reader(&packed), 300).unwrap(),
            [0, 2, 258, 259]
        );
        assert!(point_numbers(&mut Reader(&packed), 259).is_none());
        assert_eq!(
            deltas(&mut Reader(&[1, 0xff, 5, 0x81, 64, 1, 2]), 5).unwrap(),
            [-1., 5., 0., 0., 258.]
        );
        assert!(deltas(&mut Reader(&[0x82]), 2).is_none());
    }
}
