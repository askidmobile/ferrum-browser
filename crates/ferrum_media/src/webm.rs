//! WebM subset of Matroska, including laced blocks and signed cluster
//! timestamps (RFC 8794, RFC 9559).
use super::*;

const SEGMENT: u64 = 0x18538067;
const INFO: u64 = 0x1549a966;
const TRACKS: u64 = 0x1654ae6b;
const CLUSTER: u64 = 0x1f43b675;
const DEFAULT_SCALE: u64 = 1_000_000; // nanoseconds per tick
const MAX_CLUSTER: usize = 32 * 1024 * 1024;

fn vint(b: &mut &[u8], id: bool) -> Res<(u64, u32)> {
    let byte = take(b, 1)?[0];
    let n = byte.leading_zeros();
    if n >= 8 || id && n >= 4 {
        return Err("Invalid EBML integer".into());
    }
    let mut x = if id { byte } else { byte & (0x7f >> n) } as u64;
    for &v in take(b, n as usize)? {
        x = x * 256 + u64::from(v);
    }
    Ok((x, (n + 1) * 7))
}
fn uint(b: &[u8]) -> Res<u64> {
    if b.len() > 8 {
        return Err(INVALID.into());
    }
    Ok(b.iter().fold(0, |n, &x| n * 256 + u64::from(x)))
}
fn header(mut b: &[u8], bytes: u64) -> Res<(u64, u64, u64)> {
    let len = b.len();
    let id = vint(&mut b, true)?.0;
    let (mut size, bits) = vint(&mut b, false)?;
    let head = (len - b.len()) as u64;
    if head > bytes {
        return Err(INVALID.into());
    }
    if size == (1 << bits) - 1 {
        if !matches!(id, SEGMENT | CLUSTER) {
            return Err("Unexpected unknown EBML size".into());
        }
        size = bytes - head;
    }
    if size > bytes - head {
        return Err("Truncated WebM".into());
    }
    Ok((id, head, size))
}
struct Element<'a> {
    id: u64,
    offset: u64,
    data: &'a [u8],
}
fn next<'a>(b: &mut &'a [u8], pos: &mut u64) -> Res<Element<'a>> {
    let (id, n, size) = header(b, b.len() as u64)?;
    let offset = pos.checked_add(n).ok_or(INVALID)?;
    *pos = offset.checked_add(size).ok_or(INVALID)?;
    take(b, n as usize)?;
    Ok(Element {
        id,
        offset,
        data: take(b, size as usize)?,
    })
}
fn field(mut b: &[u8], id: u64) -> Res<Option<&[u8]>> {
    let mut pos = 0;
    for _ in 0..2048 {
        if b.is_empty() {
            return Ok(None);
        }
        let item = next(&mut b, &mut pos)?;
        if item.id == id {
            return Ok(Some(item.data));
        }
    }
    Err(LIMIT.into())
}
fn number(b: &[u8], id: u64, default: u64) -> Res<u64> {
    field(b, id)?
        .map(uint)
        .transpose()
        .map(|x| x.unwrap_or(default))
}
fn track(b: &[u8]) -> Res<Option<Track>> {
    let id = number(b, 0xd7, 0)?;
    let kind = number(b, 0x83, 0)?;
    if number(b, 0xb9, 1)? == 0 || !matches!(kind, 1 | 2) {
        return Ok(None);
    }
    if field(b, 0x6d80)?.is_some() {
        return Err("Protected or transformed WebM".into());
    }
    let codec = field(b, 0x86)?.ok_or(INVALID)?;
    let default_ns = number(b, 0x23e383, 0)?;
    let mut track = match (kind, codec) {
        (2, b"A_VORBIS") => {
            let info = field(b, 0xe1)?.ok_or(INVALID)?;
            let private = field(b, 0x63a2)?.ok_or(INVALID)?;
            let track = vorbis::from_private(id, private)?;
            if !matches!(track.format(), Encoding::Vorbis {channels,..}
                if u64::from(*channels) == number(info, 0x9f, 1)?)
            {
                return Err("Vorbis channel mismatch".into());
            }
            track
        }
        (1, b"V_VP8" | b"V_VP9" | b"V_AV1") => {
            let info = field(b, 0xe0)?.ok_or(INVALID)?;
            let config = Configuration::Video {
                codec: match codec {
                    b"V_VP8" => Codec::Vp8,
                    b"V_VP9" => Codec::Vp9,
                    _ => Codec::Av1,
                },
                width: number(info, 0xb0, 0)?.try_into().map_err(|_| INVALID)?,
                height: number(info, 0xba, 0)?.try_into().map_err(|_| INVALID)?,
                fps_num: 1_000_000,
                fps_den: if default_ns == 0 {
                    33333
                } else {
                    (default_ns / 1000).try_into().map_err(|_| INVALID)?
                },
            };
            Track::new(id, Encoding::Encoded(config), 1000)?
        }
        (2, b"A_OPUS") => {
            let info = field(b, 0xe1)?.ok_or(INVALID)?;
            let channels = number(info, 0x9f, 1)?.try_into().map_err(|_| INVALID)?;
            let private = field(b, 0x63a2)?.ok_or(INVALID)?;
            if private.len() < 19
                || !private.starts_with(b"OpusHead")
                || private[8] > 15
                || private[9] as u16 != channels
                || private[18] != 0
            {
                return Err("Unsupported Opus mapping".into());
            }
            Track::new(id, Encoding::Encoded(Configuration::Opus { channels }), 1000)?
        }
        _ => return Ok(None),
    };
    // CodecDelay is in nanoseconds irrespective of TimestampScale. Validate
    // the original value before converting to the shared microsecond clock.
    let delay_ns = number(b, 0x56aa, 0)?;
    if delay_ns > 10_000_000_000 {
        return Err(INVALID.into());
    }
    track.delay = -((delay_ns / 1000) as i64);
    track.defaults.duration = (default_ns / 1000).try_into().map_err(|_| INVALID)?;
    Ok(Some(track))
}

fn tracks(mut data: &[u8]) -> Res<Movie> {
    let mut movie = Movie::default();
    let mut pos = 0;
    let mut entries = 0;
    while !data.is_empty() {
        entries += 1;
        if entries > 1024 || movie.tracks.len() >= MAX_TRACKS {
            return Err(LIMIT.into());
        }
        let e = next(&mut data, &mut pos)?;
        if e.id == 0xae
            && let Some(t) = track(e.data)?
        {
            if movie.tracks.iter().any(|other| other.id == t.id) {
                return Err("Duplicate WebM track number".into());
            }
            movie.tracks.push(t);
        }
    }
    Ok(movie)
}
pub(super) fn opus_duration(packet: &[u8]) -> Res<u32> {
    let toc = *packet.first().ok_or(INVALID)?;
    let n = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1).ok_or(INVALID)? & 63),
    };
    let config = toc >> 3;
    let size = if config < 12 {
        [10000, 20000, 40000, 60000][(config & 3) as usize]
    } else if config < 16 {
        [10000, 20000][(config & 1) as usize]
    } else {
        [2500, 5000, 10000, 20000][(config & 3) as usize]
    };
    let total = n * size;
    if !(2500..=120000).contains(&total) {
        return Err("Invalid Opus packet".into());
    }
    Ok(total)
}

fn lace(b: &mut &[u8], kind: u8) -> Res<Vec<usize>> {
    if kind == 0 {
        return Ok(vec![b.len()]);
    }
    let count = 1 + take(b, 1)?[0] as usize;
    if count < 2 {
        return Err("Invalid single-frame lacing".into());
    }
    if kind == 2 {
        if !b.len().is_multiple_of(count) {
            return Err(INVALID.into());
        }
        return Ok(vec![b.len() / count; count]);
    }
    let mut sizes = Vec::with_capacity(count);
    let mut sum = 0;
    for i in 0..count - 1 {
        let n = if kind == 1 {
            let mut n = 0;
            loop {
                let x = take(b, 1)?[0];
                n += x as usize;
                if x != 255 {
                    break n;
                }
                if n > MAX_PACKET {
                    return Err(LIMIT.into());
                }
            }
        } else {
            let (n, bits) = vint(b, false)?;
            if i == 0 {
                n as usize
            } else {
                let delta = n as i64 - ((1i64 << (bits - 1)) - 1);
                (sizes[i - 1] as i64 + delta)
                    .try_into()
                    .map_err(|_| INVALID)?
            }
        };
        if n == 0 || n > MAX_PACKET {
            return Err("Invalid WebM frame length".into());
        }
        sum += n;
        sizes.push(n);
    }
    sizes.push(b.len().checked_sub(sum).ok_or(INVALID)?);
    Ok(sizes)
}

fn block(
    movie: &mut Movie,
    item: Element<'_>,
    stamp: i128,
    scale: u64,
    group: Option<&[u8]>,
    total: u64,
) -> Res<()> {
    let mut b = item.data;
    let id = vint(&mut b, false)?.0;
    let Some(track) = movie.tracks.iter_mut().find(|t| t.id == id) else {
        return Ok(());
    };
    let delta = i16::from_be_bytes(take(&mut b, 2)?.try_into().unwrap());
    let mut pts = (stamp + delta as i128) * scale as i128 / 1000 + i128::from(track.delay);
    let flags = take(&mut b, 1)?[0];
    let mut sync = flags & 128 != 0;
    let mut duration = u64::from(track.defaults.duration);
    let mut discard = 0;
    let sizes = lace(&mut b, (flags >> 1) & 3)?;
    if let Some(group) = group {
        sync = field(group, 0xfb)?.is_none();
        if let Some(span) = field(group, 0x9b)? {
            duration = uint(span)?.checked_mul(scale).ok_or(INVALID)? / 1000 / sizes.len() as u64;
        }
        if let Some(pad) = field(group, 0x75a2)?
            && pad.first().is_some_and(|v| v & 128 == 0)
        {
            discard = uint(pad)? / 1000;
        }
    }
    for len in sizes {
        let offset = item.offset + (item.data.len() - b.len()) as u64;
        let packet = take(&mut b, len)?;
        if let Some(setup) = &track.initial.vorbis {
            let (time, len_us) = track.vorbis_clock.advance(setup, packet, pts.try_into().map_err(|_| INVALID)?)?;
            let pad = if b.is_empty() { discard } else { 0 };
            track.push(Frame {
                description: 0, offset, size: len.try_into().map_err(|_| INVALID)?,
                pts: time, duration: u64::from(len_us).saturating_sub(pad) as u32, key: true,
            }, total)?;
            pts += i128::from(len_us);
            continue;
        }
        let span = if !track.is_video() {
            opus_duration(packet)? as u64
        } else if duration == 0 {
            33333
        } else {
            duration
        };
        let end = if b.is_empty() {
            span.saturating_sub(discard)
        } else {
            span
        };
        let frame = Frame {
            description: 0,
            offset,
            size: len.try_into().map_err(|_| INVALID)?,
            pts: pts.try_into().map_err(|_| INVALID)?,
            duration: end.try_into().map_err(|_| INVALID)?,
            key: sync || !track.is_video(),
        };
        track.push(frame, total)?;
        pts += span as i128;
    }
    Ok(())
}
fn cluster(movie: &mut Movie, mut data: &[u8], mut pos: u64, scale: u64, total: u64) -> Res<()> {
    let mut stamp = None;
    let mut n = 0;
    while !data.is_empty() {
        let item = next(&mut data, &mut pos)?;
        n += 1;
        if n > MAX_ENTRIES {
            return Err(LIMIT.into());
        }
        match item.id {
            0xe7 => stamp = Some(uint(item.data)? as i128),
            0xa3 => block(movie, item, stamp.ok_or(INVALID)?, scale, None, total)?,
            0xa0 => {
                let mut b = item.data;
                let mut p = item.offset;
                for _ in 0..1024 {
                    if b.is_empty() {
                        break;
                    }
                    let sub = next(&mut b, &mut p)?;
                    if sub.id == 0xa1 {
                        block(
                            movie,
                            sub,
                            stamp.ok_or(INVALID)?,
                            scale,
                            Some(item.data),
                            total,
                        )?;
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
pub(super) fn parse(source: &mut dyn Bytes) -> Res<Movie> {
    let total = source.size();
    if total > 512 * 1024 * 1024 {
        return Err(LIMIT.into());
    }
    let mut end = total;
    let mut pos = 0;
    let mut movie = Movie::default();
    let mut segment = false;
    let mut scale = DEFAULT_SCALE;
    let mut n = 0;
    while pos < end {
        let h = source.read(pos, (end - pos).min(12) as usize)?;
        let (id, len, size) = header(&h, end - pos)?;
        pos += len;
        n += 1;
        if n > 65536 {
            return Err(LIMIT.into());
        }
        match id {
            0x1a45dfa3 if n == 1 && size < 65536 => {
                let header = source.read(pos, size as usize)?;
                if field(&header, 0x4282)? != Some(&b"webm"[..]) {
                    return Err("Not a WebM document".into());
                }
            }
            SEGMENT if !segment => {
                segment = true;
                end = pos + size;
                continue;
            }
            INFO if segment && size <= 1_048_576 => {
                scale = number(&source.read(pos, size as usize)?, 0x2ad7b1, DEFAULT_SCALE)?;
                if !(1..=1_000_000_000).contains(&scale) {
                    return Err(INVALID.into());
                }
            }
            TRACKS if segment && movie.tracks.is_empty() && size <= MAX_INDEX as u64 => {
                movie = tracks(&source.read(pos, size as usize)?)?;
            }
            CLUSTER if segment => {
                if size > MAX_CLUSTER as u64 {
                    return Err(LIMIT.into());
                }
                cluster(
                    &mut movie,
                    &source.read(pos, size as usize)?,
                    pos,
                    scale,
                    total,
                )?;
                movie.finish()?;
            }
            _ => {}
        }
        pos += size;
    }
    Ok(movie)
}

#[test]
fn reject_invalid_webm_codec_delay_before_converting_to_microseconds() {
    let entry = |delay: &[u8]| {
        let mut data = b"\xd7\x81\x01\x83\x81\x01\x86\x85V_VP8\xe0\x86\xb0\x81\x10\xba\x81\x10\x56\xaa".to_vec();
        data.push(0x80 | delay.len() as u8);
        data.extend(delay);
        track(&data)
    };
    assert_eq!(entry(&10_000_000_000u64.to_be_bytes()).unwrap().unwrap().delay, -10_000_000);
    assert!(entry(&10_000_000_001u64.to_be_bytes()).is_err());
    assert!(entry(&[0; 9]).is_err());
}

#[test]
fn lacing_sizes_and_missing_bytes() {
    assert_eq!(lace(&mut &[1, 3, 0, 1, 2, 3, 4][..], 1).unwrap(), [3, 2]);
    assert_eq!(
        lace(&mut &[2, 0x82, 0xbe, 1, 2, 3, 4, 5][..], 3).unwrap(),
        [2, 1, 2]
    );
    assert!(lace(&mut &[3, 0, 0, 0][..], 2).is_err());
    assert!(lace(&mut &[1, 255][..], 1).is_err());
    assert!(vint(&mut &[0, 0][..], false).is_err());
}

/// WebM source buffers allow an open-ended Segment and Cluster. For
/// such clusters accept individual completed block elements immediately.
pub(crate) struct Incremental {
    bytes: Vec<u8>,
    scale: u64,
    pub(super) init: Option<Movie>,
    duration: i64,
    inside: bool,
    cluster: bool,
    released_block: bool,
    stamp: Option<i128>,
}
impl Default for Incremental {
    fn default() -> Self {
        Self {
            bytes: vec![],
            scale: DEFAULT_SCALE,
            init: None,
            duration: 0,
            inside: false,
            cluster: false,
            released_block: false,
            stamp: None,
        }
    }
}
impl Incremental {
    pub fn pending(&self) -> usize {
        self.bytes.len()
    }
    pub fn abort(&mut self) {
        self.bytes.clear();
        self.cluster = false;
        self.stamp = None;
    }
    pub fn append(
        &mut self,
        bytes: &[u8],
        schema: &mut crate::segments::Schema,
        kind: &MediaType,
    ) -> Res<Vec<crate::segments::Unit>> {
        self.bytes.extend_from_slice(bytes);
        let mut pos = 0;
        let mut units = Vec::new();
        let mut count = 0;
        let mut samples = 0;
        while pos < self.bytes.len() {
            let tail = &self.bytes[pos..];
            let mut head = tail;
            if head[0] == 0 || head[0].leading_zeros() >= 4 {
                return Err(INVALID.into());
            }
            let Ok((id, _)) = vint(&mut head, true) else {
                break;
            };
            if head.first() == Some(&0) {
                return Err(INVALID.into());
            }
            let Ok((size, bits)) = vint(&mut head, false) else {
                break;
            };
            let unknown = size == (1 << bits) - 1;
            let header = tail.len() - head.len();
            count += 1;
            if count > 65536 {
                return Err(LIMIT.into());
            }
            if id == SEGMENT {
                self.inside = true;
                self.cluster = false;
                pos += header;
                continue;
            }
            if !self.inside && id != 0x1a45dfa3 {
                return Err(INVALID.into());
            }
            if id == CLUSTER && unknown {
                self.cluster = true;
                self.released_block = false;
                self.stamp = None;
                pos += header;
                continue;
            }
            if unknown || size > MAX_CLUSTER as u64 {
                return Err("Unsupported WebM element".into());
            }
            if head.len() < size as usize {
                break;
            }
            let payload = &head[..size as usize];
            match id {
                0x1a45dfa3 => {
                    if field(payload, 0x4282)? != Some(&b"webm"[..]) {
                        return Err(INVALID.into());
                    }
                    self.cluster = false;
                    self.inside = false;
                }
                INFO => {
                    self.scale = number(payload, 0x2ad7b1, DEFAULT_SCALE)?;
                    self.duration = 0;
                    if let Some(data) = field(payload, 0x4489)? {
                        let ticks = match data.len() {
                            4 => f32::from_be_bytes(data.try_into().unwrap()) as f64,
                            8 => f64::from_be_bytes(data.try_into().unwrap()),
                            _ => return Err(INVALID.into()),
                        };
                        let us = (ticks * self.scale as f64 / 1000.).round();
                        if (0.0..=MAX_TIME as f64).contains(&us) {
                            self.duration = us as i64;
                        }
                    }
                    if !(1..=1_000_000_000).contains(&self.scale) {
                        return Err(INVALID.into());
                    }
                }
                TRACKS => {
                    let mut init = tracks(payload)?;
                    init.duration = self.duration;
                    schema.check(&init, kind)?;
                    self.init = Some(init);
                    self.cluster = false;
                }
                0xe7 if self.cluster => self.stamp = Some(uint(payload)? as i128),
                CLUSTER | 0xa3 | 0xa0 => {
                    let mut movie = self.init.clone().ok_or("Missing WebM initialization")?;
                    if id == CLUSTER {
                        self.cluster = false;
                        cluster(&mut movie, payload, 0, self.scale, size)?;
                    } else {
                        if !self.cluster {
                            return Err(INVALID.into());
                        }
                        let stamp = self.stamp.ok_or("Missing cluster timestamp")?;
                        if id == 0xa3 {
                            block(
                                &mut movie,
                                Element {
                                    id,
                                    data: payload,
                                    offset: 0,
                                },
                                stamp,
                                self.scale,
                                None,
                                size,
                            )?;
                        } else {
                            let mut b = payload;
                            let mut at = 0;
                            while !b.is_empty() {
                                let child = next(&mut b, &mut at)?;
                                if child.id == 0xa1 {
                                    block(
                                        &mut movie,
                                        child,
                                        stamp,
                                        self.scale,
                                        Some(payload),
                                        size,
                                    )?;
                                    break;
                                }
                            }
                        }
                    }
                    movie.finish()?;
                    if let Some(init) = &mut self.init {
                        for (base, part) in init.tracks.iter_mut().zip(&movie.tracks) {
                            base.vorbis_clock = part.vorbis_clock;
                        }
                    }
                    samples += movie.tracks.iter().map(|t| t.frames.len()).sum::<usize>();
                    if samples > MAX_ENTRIES || units.len() >= 8192 {
                        return Err(LIMIT.into());
                    }
                    let continues_cluster = self.cluster && self.released_block;
                    self.released_block |= movie.tracks.iter().any(|t| !t.frames.is_empty());
                    units.push(crate::segments::Unit {
                        new_init: schema.take_init(),
                        continues_cluster,
                        movie,
                        bytes: Arc::from(payload),
                    });
                }
                _ => {}
            }
            pos += header + size as usize;
        }
        self.bytes.drain(..pos);
        if self.bytes.len() > MAX_INDEX {
            return Err(LIMIT.into());
        }
        Ok(units)
    }
}
