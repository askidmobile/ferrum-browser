//! Single logical Ogg audio stream, RFC 3533 and RFC 7845. Keep compressed
//! packets at their original file offsets. Only a packet crossing a page
//! boundary needs a scatter list to remove the intervening page headers.
use super::{
    Bytes, Configuration, Encoding, Frame, INVALID, LIMIT, MAX_ENTRIES, Movie, Res, Track, take,
    us, vorbis, webm,
};
use std::collections::BTreeMap;
use std::sync::Arc;
#[cfg(test)]
mod tests;

const MAX_FILE: u64 = 256 * 1024 * 1024;
const MAX_PAGES: u32 = 65536;
const MAX_PACKET: usize = 1024 * 1024;

pub(super) type Fragments = BTreeMap<u64, Vec<(u64, usize)>>;

pub(super) fn gather(parts: &[(u64, usize)], size: usize, src: &mut dyn Bytes) -> Res<Vec<u8>> {
    let mut data = Vec::with_capacity(size);
    for &(offset, len) in parts {
        data.extend_from_slice(&src.read(offset, len)?);
    }
    if data.len() != size {
        return Err(INVALID.into());
    }
    Ok(data)
}

// Ogg CRC-32 is non-reflected with zero initial value and no final xor.
const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut v = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            v = (v << 1) ^ if v >> 31 != 0 { 0x04c11db7 } else { 0 };
            bit += 1;
        }
        table[i] = v;
        i += 1;
    }
    table
};

fn checksum(mut crc: u32, bytes: &[u8]) -> u32 {
    for &n in bytes {
        crc = (crc << 8) ^ TABLE[((crc >> 24) as u8 ^ n) as usize];
    }
    crc
}

fn le32(data: &[u8]) -> u32 {
    u32::from_le_bytes(data.try_into().unwrap())
}

#[derive(Default)]
struct Partial {
    data: Vec<u8>,
    pieces: Vec<(u64, usize)>,
}
impl Partial {
    fn append(&mut self, offset: u64, data: &[u8]) -> Res<()> {
        if self.data.len() + data.len() > MAX_PACKET {
            return Err(LIMIT.into());
        }
        if !data.is_empty() {
            self.data.extend_from_slice(data);
            self.pieces.push((offset, data.len()));
        }
        Ok(())
    }
}

struct Packet {
    start: i64,
    offset: u64,
    size: u32,
}

#[derive(Default)]
struct Reader {
    headers: Vec<Vec<u8>>,
    track: Option<Track>,
    fragments: Fragments,
    packets: Vec<Packet>,
    previous: Option<usize>,
    pre_skip: i64,
    samples: i64,
    origin: Option<i64>,
    granule: i64,
}

impl Reader {
    fn first(&mut self, id: &[u8]) -> Res<()> {
        if id.starts_with(b"OpusHead") {
            if id.len() != 19 || id[8] != 1 || !matches!(id[9], 1 | 2) || id[16..] != [0, 0, 0] {
                return Err("Unsupported Ogg Opus mapping or gain".into());
            }
            self.pre_skip = i64::from(u16::from_le_bytes([id[10], id[11]]));
        } else if !id.starts_with(b"\x01vorbis") || id.len() != 30 {
            return Err("Unsupported Ogg audio codec".into());
        }
        self.headers.push(id.to_owned());
        Ok(())
    }

    fn packet(&mut self, packet: Partial) -> Res<()> {
        let data = packet.data;
        if self.track.is_none() {
            if self.headers.is_empty() {
                return self.first(&data);
            }
            if self.headers[0].starts_with(b"OpusHead") {
                let mut tags = data.strip_prefix(b"OpusTags").ok_or(INVALID)?;
                vorbis::skip_comment(&mut tags)?;
                let count = le32(take(&mut tags, 4)?);
                if count > 65536 {
                    return Err(LIMIT.into());
                }
                for _ in 0..count {
                    vorbis::skip_comment(&mut tags)?;
                }
                self.track = Some(Track::new(
                    1,
                    Encoding::Encoded(Configuration::Opus {
                        channels: u16::from(self.headers[0][9]),
                    }),
                    48_000,
                )?);
            } else if self.headers.len() == 1 {
                self.headers.push(data);
                return Ok(());
            } else {
                self.track = Some(vorbis::track(1, &self.headers[0], &self.headers[1], &data)?);
            }
            self.headers.clear();
            return Ok(());
        }
        let &(offset, _) = packet.pieces.first().ok_or(INVALID)?;
        if self.packets.len() >= MAX_ENTRIES {
            return Err(LIMIT.into());
        }
        let track = self.track.as_ref().ok_or(INVALID)?;
        let count = if let Some(setup) = &track.initial.vorbis {
            let size = setup.samples(&data)?;
            self.previous
                .replace(size)
                .map_or(0, |prev| ((prev + size) / 4) as i64)
        } else {
            i64::from(webm::opus_duration(&data)?) * 48 / 1000
        };
        if packet.pieces.len() > 1 {
            self.fragments.insert(offset, packet.pieces);
        }
        self.packets.push(Packet {
            start: self.samples,
            offset,
            size: data.len() as u32,
        });
        self.samples += count;
        Ok(())
    }

    // PCM position of the last complete audio packet on this page. Initial
    // offsets and clipping apply to decoded samples, never packet bytes.
    fn position(&mut self, granule: i64, eos: bool) -> Res<()> {
        if granule < self.granule {
            return Err("Invalid Ogg granule order".into());
        }
        let info = self.track.as_ref().ok_or(INVALID)?;
        let offset = if let Some(origin) = self.origin {
            origin
        } else {
            let offset = if eos && granule < self.samples {
                0
            } else {
                granule - self.samples
            };
            if offset < 0 {
                let span = self.packets.get(2).map_or(self.samples, |p| p.start);
                if info.initial.vorbis.is_none() || -offset > span {
                    return Err("Invalid initial Ogg granule".into());
                }
            }
            self.origin = Some(offset);
            offset
        };
        let natural = self.samples.checked_add(offset).ok_or(INVALID)?;
        if granule > natural || (!eos && granule != natural) {
            return Err("Discontinuous Ogg stream".into());
        }
        self.granule = granule;
        Ok(())
    }

    fn finish(self, total: u64) -> Res<Movie> {
        let mut track = self.track.ok_or(INVALID)?;
        let origin = self.origin.ok_or(INVALID)?;
        let shift = origin.min(0) - self.pre_skip;
        let end = self.granule - origin.max(0) - self.pre_skip;
        if end <= 0 {
            return Err("Empty Ogg stream".into());
        }
        let rate = track.scale;
        track.delay = us(shift.into(), rate)?;
        if !self.fragments.is_empty() {
            track.ogg_fragments = Some(Arc::new(self.fragments));
        }
        for (i, p) in self.packets.iter().enumerate() {
            let start = p.start + shift;
            if start >= end {
                break;
            }
            let stop = end.min(self.packets.get(i + 1).map_or(self.samples, |p| p.start) + shift);
            let pts = us(start.into(), rate)?;
            track.push(
                Frame {
                    offset: p.offset,
                    pts,
                    size: p.size,
                    key: true,
                    description: 0,
                    duration: (us(stop.into(), rate)? - pts)
                        .try_into()
                        .map_err(|_| INVALID)?,
                },
                total,
            )?;
        }
        Ok(Movie {
            duration: track.duration,
            tracks: vec![track],
        })
    }
}

pub(super) fn parse(src: &mut dyn Bytes) -> Res<Movie> {
    let total = src.size();
    if total > MAX_FILE {
        return Err(LIMIT.into());
    }
    let mut cursor = 0;
    let mut stream = None;
    let mut reader = Reader::default();
    let mut partial = Partial::default();
    for sequence in 0..MAX_PAGES {
        let mut head = src.read(cursor, 27)?;
        if &head[..5] != b"OggS\0" {
            return Err(INVALID.into());
        }
        let flags = head[5];
        let eos = flags & 4 != 0;
        if flags & !7 != 0
            || (flags & 2 != 0) != (sequence == 0)
            || (flags & 1 != 0) != !partial.data.is_empty()
            || le32(&head[18..22]) != sequence
        {
            return Err("Invalid Ogg page sequence".into());
        }
        let serial = le32(&head[14..18]);
        if stream.replace(serial).is_some_and(|id| id != serial) {
            return Err("Multiplexed Ogg streams are unsupported".into());
        }
        let granule = i64::from_le_bytes(head[6..14].try_into().unwrap());
        let expected = le32(&head[22..26]);
        head[22..26].fill(0);
        cursor += 27;
        let laces = src.read(cursor, head[26] as usize)?;
        cursor += laces.len() as u64;
        let len = laces.iter().map(|&x| usize::from(x)).sum();
        let payload = src.read(cursor, len)?;
        if checksum(checksum(checksum(0, &head), &laces), &payload) != expected {
            return Err("Ogg page checksum mismatch".into());
        }
        let completed = reader.packets.len();
        let mut begin = 0;
        let mut end = 0;
        let mut boundary = false;
        for &len in &laces {
            end += usize::from(len);
            if len < 255 {
                partial.append(cursor + begin as u64, &payload[begin..end])?;
                reader.packet(std::mem::take(&mut partial))?;
                if (sequence == 0 || reader.track.is_some() && reader.packets.is_empty())
                    && end < payload.len()
                {
                    return Err("Ogg headers and audio must be on separate pages".into());
                }
                boundary = true;
                begin = end;
            }
        }
        partial.append(cursor + begin as u64, &payload[begin..])?;
        if sequence == 0 && !boundary {
            return Err("Incomplete Ogg identification".into());
        }
        if reader.packets.len() > completed {
            reader.position(granule, eos)?;
        } else if granule != if boundary { 0 } else { -1 } {
            return Err("Invalid Ogg page position".into());
        }
        cursor += payload.len() as u64;
        if eos {
            if cursor != total || !partial.data.is_empty() {
                return Err("Chained or incomplete Ogg stream".into());
            }
            return reader.finish(total);
        }
        if cursor >= total {
            return Err("Missing Ogg end of stream".into());
        }
    }
    Err(LIMIT.into())
}
