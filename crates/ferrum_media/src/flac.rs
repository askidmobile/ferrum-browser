//! Native FLAC (RFC 9639). Index whole frames and expand one packet at
//! a time to signed interleaved PCM. Never allocate from total_samples.
use super::*;

mod decode;
#[cfg(test)]
mod tests;

const MAX_HEADER: usize = 16;
pub(super) const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 7350..=192000;
const RATES: [u32; 12] = [
    0, 88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000,
];

fn u16_be(data: &mut &[u8]) -> Res<u16> {
    Ok(u16::from_be_bytes(take(data, 2)?.try_into().unwrap()))
}

fn u24_be(data: &[u8]) -> u32 {
    u32::from_be_bytes([0, data[0], data[1], data[2]])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Info {
    min_block: u16,
    max_block: u16,
    min_bytes: u32,
    max_bytes: u32,
    rate: u32,
    channels: u16,
    total_samples: u64,
}

impl Info {
    fn parse(mut data: &[u8]) -> Res<Self> {
        let min_block = u16_be(&mut data)?;
        let max_block = u16_be(&mut data)?;
        let min_bytes = u24_be(take(&mut data, 3)?);
        let max_bytes = u24_be(take(&mut data, 3)?);
        let fields = u64::from_be_bytes(take(&mut data, 8)?.try_into().unwrap());
        let rate = (fields >> 44) as u32;
        let channels = ((fields >> 41) & 7) as u16 + 1;
        let depth = ((fields >> 36) & 31) + 1;
        let total_samples = fields & ((1 << 36) - 1);
        if depth != 16 || channels > 2 || !SAMPLE_RATES.contains(&rate) {
            return Err("Unsupported FLAC sample format".into());
        }
        if min_block < 16 || min_block > max_block || (max_bytes != 0 && min_bytes > max_bytes) {
            return Err("Invalid FLAC stream information".into());
        }
        Ok(Self {
            min_block,
            max_block,
            min_bytes,
            max_bytes,
            rate,
            channels,
            total_samples,
        })
    }

    // RFC 9639 §9.1. A frame number is at most 31 bits, a sample number
    // at most 36 bits. The coding resembles UTF-8 but allows up to 7 bytes.
    fn number(data: &mut &[u8]) -> Res<u64> {
        let first = take(data, 1)?[0];
        let n = first.leading_ones();
        match n {
            0 => return Ok(u64::from(first)),
            2..=7 => {}
            _ => return Err(INVALID.into()),
        }
        let mut value = u64::from(first & (0x7f >> n));
        for &byte in take(data, n as usize - 1)? {
            if byte & 0xc0 != 0x80 {
                return Err(INVALID.into());
            }
            value = (value << 6) | u64::from(byte & 63);
        }
        if value < 1 << (5 * n - 4).max(7) {
            return Err("Overlong FLAC frame number".into());
        }
        Ok(value)
    }

    fn header(&self, bytes: &[u8]) -> Res<Header> {
        let mut data = bytes;
        let h = take(&mut data, 4)?;
        let variable = h[1] & 1 != 0;
        let channels = match h[3] >> 4 {
            0 => 1,
            1 | 8..=10 => 2,
            _ => return Err(INVALID.into()),
        };
        // Bit depth inherited from STREAMINFO or explicitly 16 bits,
        // followed by a zero reserved bit.
        if h[0] != 0xff
            || h[1] & 0xfe != 0xf8
            || channels != self.channels
            || !matches!(h[3] & 15, 0 | 8)
        {
            return Err(INVALID.into());
        }
        let index = Self::number(&mut data)?;
        let block = match h[2] >> 4 {
            0 => return Err(INVALID.into()),
            1 => 192,
            n @ 2..=5 => 576 << (n - 2),
            6 => u16::from(take(&mut data, 1)?[0]) + 1,
            7 => u16_be(&mut data)?.checked_add(1).ok_or(INVALID)?,
            n => 256 << (n - 8),
        };
        let rate = match h[2] & 15 {
            0 => self.rate,
            n @ 1..=11 => RATES[n as usize],
            12 => u32::from(take(&mut data, 1)?[0]) * 1000,
            13 => u32::from(u16_be(&mut data)?),
            14 => u32::from(u16_be(&mut data)?) * 10,
            _ => return Err(INVALID.into()),
        };
        let len = bytes.len() - data.len();
        if rate != self.rate
            || block > self.max_block
            || crc8(&bytes[..len]) != take(&mut data, 1)?[0]
        {
            return Err("Invalid FLAC frame header".into());
        }
        Ok(Header {
            variable,
            index,
            block,
            len: len + 1,
        })
    }
}

struct Header {
    variable: bool,
    index: u64,
    block: u16,
    len: usize,
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x80 != 0 { 7 } else { 0 };
        }
    }
    crc
}

const CRC16: [u16; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut rem = (i as u16) << 8;
        let mut n = 8;
        while n != 0 {
            rem = (rem << 1) ^ if rem & 0x8000 != 0 { 0x8005 } else { 0 };
            n -= 1;
        }
        table[i] = rem;
        i += 1;
    }
    table
};

fn update(crc: u16, byte: u8) -> u16 {
    (crc << 8) ^ CRC16[usize::from((crc >> 8) as u8 ^ byte)]
}

fn metadata(source: &mut dyn Bytes) -> Res<(Info, u64)> {
    let mut pos = 4; // fLaC
    let mut info = None;
    for i in 0..1024 {
        let h = source.read(pos, 4)?;
        let size = u24_be(&h[1..]);
        pos += 4;
        match (i, h[0] & 127) {
            (0, 0) if size == 34 => info = Some(Info::parse(&source.read(pos, 34)?)?),
            (0, _) | (_, 0 | 127) => return Err("Invalid FLAC metadata".into()),
            _ => {}
        }
        pos += u64::from(size);
        if pos >= source.size() {
            return Err(INVALID.into());
        }
        if h[0] & 128 != 0 {
            return Ok((info.ok_or(INVALID)?, pos));
        }
    }
    Err(LIMIT.into())
}

pub(super) fn parse(source: &mut dyn Bytes) -> Res<Track> {
    let total = source.size();
    if total > 256 * 1024 * 1024 {
        return Err(LIMIT.into());
    }
    let (info, mut pos) = metadata(source)?;
    let pcm = Encoding::Pcm {
        rate: info.rate,
        channels: info.channels,
        bits: 16,
        float: false,
    };
    let mut track = Track::new(1, pcm, info.rate)?;
    let mut stamp = 0u64;
    let mut start = pos;
    let mut head =
        info.header(&source.read(pos, (total - pos).min(MAX_HEADER as u64) as usize)?)?;
    if head.index != 0 {
        return Err("Missing first FLAC frame".into());
    }
    // Sync codes can also occur inside a subframe. A boundary requires
    // a valid footer CRC, a new header CRC and consecutive numbering.
    // Scan once, with a short lookahead across chunk boundaries.
    let mut crc = 0u16;
    while pos < total {
        let left = (total - pos) as usize;
        let n = left.min(256 * 1024);
        let data = source.read(pos, left.min(n + MAX_HEADER))?;
        for (i, &byte) in data[..n].iter().enumerate() {
            crc = update(crc, byte);
            let end = pos + i as u64 + 1;
            let size = (end - start) as usize;
            if size > MAX_PACKET || (info.max_bytes != 0 && size > info.max_bytes as usize) {
                return Err("Oversized FLAC frame".into());
            }
            let valid_size = size >= head.len + 3 && size >= info.min_bytes as usize;
            let next = if end == total {
                if !valid_size || crc != 0 {
                    return Err("Invalid FLAC frame".into());
                }
                None
            } else {
                if !valid_size
                    || crc != 0
                    || !matches!(data.get(i + 1..i + 3), Some([255, 248 | 249]))
                {
                    continue;
                }
                // Zero CRC at an interior byte is possible, especially in
                // verbatim data. Do not commit a frame until its successor
                // has a valid header and the expected sample/frame number.
                let Ok(next) = info.header(&data[i + 1..]) else {
                    continue;
                };
                let index = if head.variable {
                    stamp + u64::from(head.block)
                } else {
                    track.frames.len() as u64 + 1
                };
                if next.variable != head.variable
                    || next.index != index
                    || (info.total_samples != 0
                        && stamp + u64::from(head.block) + u64::from(next.block)
                            > info.total_samples)
                {
                    continue;
                }
                if head.block < info.min_block || (!head.variable && head.block != info.max_block) {
                    return Err("Discontinuous FLAC stream".into());
                }
                Some(next)
            };
            let pts = us(stamp.into(), info.rate)?;
            stamp += u64::from(head.block);
            let duration = (us(stamp.into(), info.rate)? - pts) as u32;
            track.push(
                Frame {
                    offset: start,
                    size: size as u32,
                    duration,
                    pts,
                    key: true,
                    description: 0,
                },
                total,
            )?;
            if let Some(next) = next {
                start = end;
                head = next;
            }
        }
        pos += n as u64;
    }
    if info.total_samples != 0 && stamp != info.total_samples {
        return Err("FLAC sample count mismatch".into());
    }
    track.initial.flac = Some(info);
    Ok(track)
}
