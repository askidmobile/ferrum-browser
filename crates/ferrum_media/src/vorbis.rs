//! Native Vorbis I decoding for mono and stereo tracks. Tables are immutable;
//! only one previous block per playback cursor is needed for overlap-add.
//! Format reference: https://xiph.org/vorbis/doc/Vorbis_I_spec.html
use super::{Encoding, INVALID, LIMIT, Res, Track, take};
use std::sync::Arc;
mod book;
mod floor;
mod residue;
#[cfg(test)]
mod tests;
mod transform;
use book::{Bits, Book, ilog};
use floor::Floor;
use residue::Residue;
use transform::Transform;

#[derive(Debug)]
struct Mapping {
    routes: Vec<(usize, usize)>,
    mux: Vec<usize>,
    coupling: Vec<(usize, usize)>,
}

impl Mapping {
    fn parse(b: &mut Bits, channels: usize, floors: usize, residues: usize) -> Res<Self> {
        if b.read(16)? != 0 {
            return Err("Unsupported Vorbis mapping".into());
        }
        let submaps = if b.flag()? { b.read(4)? + 1 } else { 1 };
        let mut coupling = Vec::new();
        if b.flag()? {
            let count = b.read(8)? + 1;
            if channels != 2 || count > 16 {
                return Err("Unsupported Vorbis coupling".into());
            }
            for _ in 0..count {
                let m = b.read(1)?;
                let a = b.read(1)?;
                if m == a {
                    return Err(INVALID.into());
                }
                coupling.push((m, a));
            }
        }
        if b.read(2)? != 0 {
            return Err(INVALID.into());
        }
        let mut mux = vec![0; channels];
        if submaps > 1 {
            for route in &mut mux {
                *route = b.read(4)?;
                if *route >= submaps {
                    return Err(INVALID.into());
                }
            }
        }
        let mut routes = Vec::new();
        for _ in 0..submaps {
            b.read(8)?;
            routes.push((b.index(floors)?, b.index(residues)?));
        }
        Ok(Self {
            routes,
            mux,
            coupling,
        })
    }
}

#[derive(Debug)]
struct Mode {
    long: bool,
    mapping: usize,
}

#[derive(Debug)]
pub(super) struct Setup {
    pub rate: u32,
    pub channels: u16,
    sizes: [usize; 2],
    books: Vec<Book>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
    transforms: [Transform; 2],
    gains: [f32; 256],
}

fn header<'a>(packet: &'a [u8], id: u8) -> Res<&'a [u8]> {
    if packet.first() != Some(&id) || packet.get(1..7) != Some(b"vorbis") {
        return Err("Invalid Vorbis header".into());
    }
    Ok(&packet[7..])
}

pub(super) fn skip_comment(data: &mut &[u8]) -> Res<()> {
    let size = u32::from_le_bytes(take(data, 4)?.try_into().unwrap()) as usize;
    take(data, size)?;
    Ok(())
}

fn check_comments(data: &[u8]) -> Res<()> {
    let mut data = header(data, 3)?;
    skip_comment(&mut data)?;
    let count = u32::from_le_bytes(take(&mut data, 4)?.try_into().unwrap());
    if count > 65536 {
        return Err(LIMIT.into());
    }
    for _ in 0..count {
        skip_comment(&mut data)?;
    }
    if data.first().is_none_or(|&v| v & 1 == 0) {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(super) fn from_private(id: u64, mut data: &[u8]) -> Res<Track> {
    if take(&mut data, 1)? != [2] {
        return Err("Missing Vorbis headers".into());
    }
    let mut lengths = [0usize; 2];
    for len in &mut lengths {
        loop {
            let n = take(&mut data, 1)?[0];
            *len += usize::from(n);
            if *len > 1024 * 1024 {
                return Err(LIMIT.into());
            }
            if n != 255 {
                break;
            }
        }
    }
    let first = take(&mut data, lengths[0])?;
    let comments = take(&mut data, lengths[1])?;
    track(id, first, comments, data)
}

pub(super) fn track(id: u64, ident: &[u8], comments: &[u8], setup: &[u8]) -> Res<Track> {
    if setup.len() > 1024 * 1024 || comments.len() > 1024 * 1024 {
        return Err(LIMIT.into());
    }
    check_comments(comments)?;
    let info = Setup::parse(ident, setup)?;
    let mut t = Track::new(
        id,
        Encoding::Vorbis {
            rate: info.rate,
            channels: info.channels,
        },
        info.rate,
    )?;
    t.initial.vorbis = Some(Arc::new(info));
    t.initial.compressed_config = Arc::from([ident, setup].concat());
    Ok(t)
}

impl Setup {
    fn parse(ident: &[u8], setup: &[u8]) -> Res<Self> {
        let data = header(ident, 1)?;
        if data.len() != 23 || data[..4] != [0; 4] || data[22] & 1 == 0 {
            return Err(INVALID.into());
        }
        let channels = u16::from(data[4]);
        let rate = u32::from_le_bytes(data[5..9].try_into().unwrap());
        let sizes = [1usize << (data[21] & 15), 1usize << (data[21] >> 4)];
        if !(1..=2).contains(&channels)
            || !(7350..=192000).contains(&rate)
            || sizes[0] < 64
            || sizes[1] > 8192
            || sizes[1] < sizes[0]
        {
            return Err("Unsupported Vorbis sample format".into());
        }
        let mut b = Bits::new(header(setup, 5)?);
        let mut budget = 262_144;
        let mut books = Vec::new();
        for _ in 0..=b.read(8)? {
            books.push(Book::parse(&mut b, &mut budget)?);
        }
        for _ in 0..=b.read(6)? {
            if b.read(16)? != 0 {
                return Err(INVALID.into());
            }
        }
        let mut floors = Vec::new();
        for _ in 0..=b.read(6)? {
            floors.push(Floor::parse(&mut b, books.len())?);
        }
        let mut residues = Vec::new();
        for _ in 0..=b.read(6)? {
            residues.push(Residue::parse(&mut b, &books)?);
        }
        let mut mappings = Vec::new();
        for _ in 0..=b.read(6)? {
            mappings.push(Mapping::parse(
                &mut b,
                channels as usize,
                floors.len(),
                residues.len(),
            )?);
        }
        let mut modes = Vec::new();
        for _ in 0..=b.read(6)? {
            let long = b.flag()?;
            if b.read(32)? != 0 {
                return Err(INVALID.into());
            }
            modes.push(Mode {
                long,
                mapping: b.index(mappings.len())?,
            });
        }
        if !b.flag()? {
            return Err(INVALID.into());
        }
        // Floor 1 maps the 256 steps of a 140 dB range to linear gains.
        let gains = std::array::from_fn(|i| 10f64.powf((i as f64 - 255.) * (7. / 256.)) as f32);
        Ok(Self {
            rate,
            channels,
            sizes,
            books,
            floors,
            residues,
            mappings,
            modes,
            transforms: sizes.map(Transform::new),
            gains,
        })
    }

    fn mode(&self, b: &mut Bits) -> Res<&Mode> {
        if b.flag()? {
            return Err("Unexpected Vorbis control packet".into());
        }
        self.modes
            .get(b.read(ilog(self.modes.len() - 1))?)
            .ok_or_else(|| INVALID.into())
    }

    pub fn samples(&self, packet: &[u8]) -> Res<usize> {
        if packet.len() > 1024 * 1024 {
            return Err(LIMIT.into());
        }
        Ok(self.sizes[self.mode(&mut Bits::new(packet))?.long as usize])
    }

    pub fn decode(&self, packet: &[u8]) -> Res<Block> {
        let mut b = Bits::new(packet);
        let mode = self.mode(&mut b)?;
        let n = self.sizes[mode.long as usize];
        let left = &self.transforms[(mode.long && b.flag()?) as usize].window;
        let right = &self.transforms[(mode.long && b.flag()?) as usize].window;
        let map = &self.mappings[mode.mapping];
        let mut floors = Vec::new();
        for &id in &map.mux {
            floors.push(self.floors[map.routes[id].0].decode(
                &mut b,
                &self.books,
                n / 2,
                &self.gains,
            )?);
        }
        let mut enabled = floors.iter().map(Option::is_some).collect::<Vec<_>>();
        for &(m, a) in &map.coupling {
            if enabled[m] || enabled[a] {
                enabled[m] = true;
                enabled[a] = true;
            }
        }
        let mut spectra = vec![vec![0.; n / 2]; map.mux.len()];
        for (id, &(_, residue)) in map.routes.iter().enumerate() {
            let channels = (0..map.mux.len())
                .filter(|&i| map.mux[i] == id)
                .collect::<Vec<_>>();
            self.residues[residue].decode(
                &mut b,
                &self.books,
                &channels,
                &enabled,
                &mut spectra,
            )?;
        }
        for &(m, a) in map.coupling.iter().rev() {
            for i in 0..n / 2 {
                let (mag, angle) = (spectra[m][i], spectra[a][i]);
                let delta = if mag > 0. { angle } else { -angle };
                (spectra[m][i], spectra[a][i]) = if angle > 0. {
                    (mag, mag - delta)
                } else {
                    (mag + delta, mag)
                };
            }
        }
        for (spectrum, curve) in spectra.iter_mut().zip(floors) {
            let Some(curve) = curve else {
                *spectrum = vec![0.; n];
                continue;
            };
            for (v, gain) in spectrum.iter_mut().zip(curve) {
                *v *= gain;
            }
            let mut block = self.transforms[mode.long as usize].apply(spectrum);
            let start = n / 4 - left.len() / 2;
            let end = n * 3 / 4 + right.len() / 2;
            block[..start].fill(0.);
            block[end..].fill(0.);
            for (v, w) in block[start..].iter_mut().zip(left) {
                *v *= w;
            }
            for (v, w) in block[..end].iter_mut().rev().zip(right) {
                *v *= w;
            }
            if !block.iter().all(|v| v.is_finite()) {
                return Err(INVALID.into());
            }
            *spectrum = block;
        }
        Ok(Block(spectra))
    }
}

// Matroska timestamps are usually rounded to milliseconds. Anchor adjacent
// packets to the exact sample count, without accumulating rounding error.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Clock {
    origin: i64,
    offset: Option<i64>,
    samples: i64,
    previous: usize,
}

impl Clock {
    pub fn advance(&mut self, setup: &Setup, packet: &[u8], stamp: i64) -> Res<(i64, u32)> {
        if stamp.unsigned_abs() > super::MAX_TIME as u64 {
            return Err(INVALID.into());
        }
        let size = setup.samples(packet)?;
        if self.previous == 0 {
            self.origin = stamp;
            self.previous = size;
            return Ok((stamp, 0));
        }
        let step = (self.previous + size) / 4;
        let offset = *self.offset.get_or_insert_with(|| {
            let delta = stamp - self.origin;
            if delta.unsigned_abs()
                <= (self.previous as u64 * 500_000 / u64::from(setup.rate)) + 1500
            {
                delta
            } else {
                0
            }
        });
        self.previous = size;
        let mut pts = self.origin + super::us(self.samples.into(), setup.rate)?;
        if (pts + offset - stamp).unsigned_abs() > 2000 {
            pts = stamp - offset;
            self.origin = pts;
            self.samples = 0;
        }
        self.samples += step as i64;
        let end = self.origin + super::us(self.samples.into(), setup.rate)?;
        Ok((pts, (end - pts) as u32))
    }
}

pub(super) struct Block(Vec<Vec<f32>>);
impl Block {
    pub fn join(&self, next: &Self) -> Res<Vec<f32>> {
        if self.0.len() != next.0.len() {
            return Err(INVALID.into());
        }
        let a = self.0[0].len() / 2;
        let b = next.0[0].len() / 2;
        let frames = (a + b) / 2;
        let mut pcm = Vec::with_capacity(frames * self.0.len());
        for i in 0..frames {
            for (prev, cur) in self.0.iter().zip(&next.0) {
                let x = prev.get(a + i).copied().unwrap_or(0.);
                let y = (b + i)
                    .checked_sub(frames)
                    .and_then(|k| cur.get(k))
                    .copied()
                    .unwrap_or(0.);
                let value = x + y;
                if !value.is_finite() {
                    return Err(INVALID.into());
                }
                pcm.push(value);
            }
        }
        Ok(pcm)
    }
}
