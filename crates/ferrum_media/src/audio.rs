//! RIFF/WAVE PCM, MPEG audio Layer III and AAC/ADTS.
use super::*;
fn le16(b: &[u8], i: usize) -> Res<u16> {
    Ok(u16::from_le_bytes(
        b.get(i..)
            .and_then(|b| b.first_chunk())
            .copied()
            .ok_or(INVALID)?,
    ))
}
fn le32(b: &[u8], i: usize) -> Res<u32> {
    Ok(u32::from_le_bytes(
        b.get(i..)
            .and_then(|b| b.first_chunk())
            .copied()
            .ok_or(INVALID)?,
    ))
}
fn wave(source: &mut dyn Bytes, head: &[u8]) -> Res<Track> {
    if head.get(8..12) != Some(b"WAVE") {
        return Err(INVALID.into());
    }
    let end = le32(head, 4)? as u64 + 8;
    if end > source.size() || end < 36 {
        return Err("Incomplete RIFF".into());
    }
    let mut offset = 12;
    let mut fmt = None;
    let mut range = None;
    for _ in 0..4096 {
        if offset + 8 > end {
            break;
        }
        let h = source.read(offset, 8)?;
        let n = le32(&h, 4)? as u64;
        offset += 8;
        if offset + n > end {
            return Err("Invalid RIFF chunk".into());
        }
        match &h[..4] {
            b"fmt " if n >= 16 => fmt = Some(source.read(offset, n.min(64) as usize)?),
            b"data" => {
                range = Some((offset, n));
                break;
            }
            _ => {}
        }
        offset += n + n % 2;
    }
    let f = fmt.ok_or(INVALID)?;
    let (mut at, bytes) = range.ok_or(INVALID)?;
    let mut tag = le16(&f, 0)?;
    if tag == 0xfffe
        && f.len() >= 40
        && f[26..40] == [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
    {
        tag = le16(&f, 24)?;
    }
    let channels = le16(&f, 2)?;
    let rate = le32(&f, 4)?;
    let block = le16(&f, 12)? as u64;
    let bits = le16(&f, 14)?;
    if !(1..=2).contains(&channels)
        || !(7350..=192000).contains(&rate)
        || !(tag == 1 && matches!(bits, 8 | 16 | 24 | 32) || tag == 3 && bits == 32)
        || block != u64::from(channels * bits / 8)
        || bytes % block != 0
    {
        return Err("Unsupported WAVE format".into());
    }
    let mut track = Track::new(
        1,
        Encoding::Pcm {
            rate,
            channels,
            bits,
            float: tag == 3,
        },
        rate,
    )?;
    let mut n = 0;
    while n < bytes / block {
        let count = (bytes / block - n).min((rate / 50) as u64);
        let pts = us(n as i128, rate)?;
        n += count;
        let duration = (us(n as i128, rate)? - pts) as u32;
        track.push(
            Frame {
                description: 0,
                offset: at,
                pts,
                size: (count * block) as u32,
                duration,
                key: true,
            },
            source.size(),
        )?;
        at += count * block;
    }
    Ok(track)
}
pub fn pcm(bytes: &[u8], bits: u16, float: bool) -> Res<Vec<i16>> {
    let size = usize::from(bits) / 8;
    if !matches!(bits, 8 | 16 | 24 | 32) || !bytes.len().is_multiple_of(size) {
        return Err(INVALID.into());
    }
    Ok(bytes
        .chunks_exact(size)
        .map(|x| match (size, float) {
            (1, _) => ((x[0] as i16) - 128) * 256,
            (4, true) => (f32::from_le_bytes(x.try_into().unwrap()) * 32768.).round() as i16,
            _ => i16::from_le_bytes([x[size - 2], x[size - 1]]),
        })
        .collect())
}

struct Packet {
    config: Configuration,
    rate: u32,
    frames: u32,
    len: u32,
    skip: u32,
}
fn mp3(h: &[u8]) -> Res<Packet> {
    if h[0] != 255 || h[1] & 0xe6 != 0xe2 {
        return Err("Expected MP3 frame".into());
    }
    let ver = (h[1] >> 3) & 3;
    let divisor = match ver {
        3 => 1,
        2 => 2,
        0 => 4,
        _ => return Err(INVALID.into()),
    };
    let index = (h[2] >> 4) as usize;
    let kbps = if ver == 3 {
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
        ][index]
    } else {
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ][index]
    };
    let rate = [44100, 48000, 32000, 0][((h[2] >> 2) & 3) as usize] / divisor;
    if rate == 0 || kbps == 0 {
        return Err("Unknown MP3 rate".into());
    }
    let channels = if h[3] >> 6 == 3 { 1 } else { 2 };
    let pad = ((h[2] >> 1) & 1) as u32;
    let frames = if ver == 3 { 1152 } else { 576 };
    let len = frames * 125 * kbps / rate + pad;
    Ok(Packet {
        config: Configuration::Mp3 {
            rate,
            channels,
            bytes_per_second: kbps * 125,
        },
        rate,
        frames,
        len,
        skip: 0,
    })
}
fn adts(h: &[u8]) -> Res<Packet> {
    if h[0] != 255 || h[1] & 0xf6 != 0xf0 || h[6] & 3 != 0 {
        return Err("Unsupported ADTS header".into());
    }
    let skip = if h[1] & 1 == 0 { 9 } else { 7 };
    let profile = (h[2] >> 6) + 1;
    let idx = (h[2] >> 2) & 15;
    let channels = (((h[2] & 1) << 2) | (h[3] >> 6)) as u16;
    let rate = *[
        96000u32, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ]
    .get(idx as usize)
    .ok_or(INVALID)?;
    let config = vec![
        (profile << 3) | (idx >> 1),
        (idx << 7) | ((channels as u8) << 3),
    ];
    let len = ((h[3] as u32 & 3) << 11) | ((h[4] as u32) << 3) | (h[5] as u32 >> 5);
    if len <= skip {
        return Err(INVALID.into());
    }
    Ok(Packet {
        config: Configuration::Aac {
            rate,
            channels,
            config,
        },
        rate,
        frames: 1024,
        len,
        skip,
    })
}

fn mpeg(source: &mut dyn Bytes) -> Res<Track> {
    let total = source.size();
    // Elementary streams without a seek table require a header scan.
    if total > 256 * 1024 * 1024 {
        return Err(LIMIT.into());
    }
    let mut pos = 0;
    let mut ticks = 0;
    let mut track: Option<Track> = None;
    let mut tags = 0;
    while pos + 7 <= total {
        let h = source.read(pos, (total - pos).min(10) as usize)?;
        if h.starts_with(b"ID3") && h.len() == 10 {
            tags += 1;
            if tags > 1024 || h[6..10].iter().any(|x| x & 128 != 0) {
                return Err("Invalid ID3 tag".into());
            }
            let size = h[6..10].iter().fold(0u64, |v, &n| v * 128 + n as u64);
            pos += if h[3] == 4 && h[5] & 16 != 0 {
                size + 20
            } else {
                size + 10
            };
            continue;
        }
        if h.starts_with(b"TAG") && total - pos == 128 || h.starts_with(b"APETAGEX") {
            break;
        }
        let packet = if h[1] & 6 == 0 { adts(&h)? } else { mp3(&h)? };
        if track.is_none() {
            track = Some(Track::new(
                1,
                Encoding::Encoded(packet.config.clone()),
                packet.rate,
            )?);
        }
        let track = track.as_mut().ok_or(INVALID)?;
        if packet.rate != track.scale
            || !matches!(track.format(),Encoding::Encoded(c) if c.codec()==packet.config.codec())
        {
            return Err("Audio format changed".into());
        }
        let pts = us(ticks, packet.rate)?;
        ticks += packet.frames as i128;
        let duration = (us(ticks, packet.rate)? - pts) as u32;
        track.push(
            Frame {
                description: 0,
                offset: pos + packet.skip as u64,
                size: packet.len - packet.skip,
                duration,
                pts,
                key: true,
            },
            total,
        )?;
        pos += u64::from(packet.len);
    }
    track.ok_or_else(|| "No audio frames".into())
}

pub(super) fn parse(source: &mut dyn Bytes, head: &[u8]) -> Res<Movie> {
    let track = if head.starts_with(b"RIFF") {
        wave(source, head)?
    } else if head.starts_with(b"fLaC") {
        crate::flac::parse(source)?
    } else {
        mpeg(source)?
    };
    Ok(Movie {
        duration: track.duration,
        tracks: vec![track],
    })
}

#[test]
fn wave_signed_little_endian_clip() {
    let mut data=b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x08\0\0\0\0\x80\xff\xff\0\0\xff\x7f".to_vec();
    let t = Movie::open(&mut Arc::<[u8]>::from(data.clone()))
        .unwrap()
        .tracks
        .remove(0);
    assert_eq!(t.duration, 500);
    assert_eq!(pcm(&data[44..], 16, false).unwrap(), [-32768, -1, 0, 32767]);
    data[32] = 0;
    assert!(Movie::open(&mut Arc::<[u8]>::from(data)).is_err());
    assert_eq!(pcm(&[0, 128, 255], 8, false).unwrap(), [-32768, 0, 32512]);
}
