//! Media pipeline for Ferrum. All container offsets, time bases and
//! compressed byte ranges are interpreted here, before an access unit
//! can be passed to the platform.
#![forbid(unsafe_code)]

mod audio;
mod flac;
mod mp4;
mod ogg;
mod playback;
pub use playback::{Picture, Player, Snapshot, Source};
pub mod remote;
pub mod segments;
mod types;
mod vorbis;
mod webm;
pub use ferrum_platform::media::{Codec, Configuration, Decoder, Format, Sample};
pub use ferrum_platform::Nv12Frame;
use std::sync::Arc;
pub use types::*;

/// Shared monotonic origin for opt-in process-local media diagnostics.
/// Set FERRUM_MEDIA_TRACE=1 before starting the process.
pub fn trace_start() -> Option<std::time::Instant> {
    static START: std::sync::OnceLock<Option<std::time::Instant>> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        (std::env::var_os("FERRUM_MEDIA_TRACE").as_deref() == Some(std::ffi::OsStr::new("1")))
            .then(std::time::Instant::now)
    })
}

/// Only pass fixed event names, numeric counters and short state labels.
/// Do not include source URLs, network payloads, or script-supplied strings.
pub fn trace(fields: std::fmt::Arguments<'_>) {
    use std::io::Write;
    if let Some(start) = trace_start() {
        let _ = writeln!(std::io::stderr().lock(), "MEDIA_TRACE us={} pid={} {fields}",
            start.elapsed().as_micros(), std::process::id());
    }
}

pub type Res<T> = Result<T, String>;
const INVALID: &str = "Malformed media container";
const LIMIT: &str = "Media resource limit exceeded";
const MAX_INDEX: usize = 32 * 1024 * 1024;
const MAX_PACKET: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 750_000;
const MAX_TRACKS: usize = 16;
const MAX_TIME: i64 = 604_800_000_000; // one week in microseconds

/// Random access to bytes, independent of a network or a file. A successful
/// read returns exactly the requested byte count.
pub trait Bytes {
    fn size(&self) -> u64;
    fn tainted(&self) -> bool {
        false
    }
    fn read(&mut self, at: u64, len: usize) -> Res<Vec<u8>>;
    fn buffered(&self, from: u64, to: u64) -> bool {
        from <= to && to <= self.size()
    }
}
impl Bytes for Arc<[u8]> {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read(&mut self, at: u64, len: usize) -> Res<Vec<u8>> {
        let at = usize::try_from(at).map_err(|_| INVALID)?;
        if len > MAX_INDEX {
            return Err(LIMIT.into());
        }
        self.get(at..at.checked_add(len).ok_or(INVALID)?)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| INVALID.into())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    pub offset: u64,
    pub pts: i64,
    pub size: u32,
    pub duration: u32,
    pub key: bool,
    // An index into the containing track. Retained when frames are cut
    // or reordered, so a seek still selects the original parameter sets.
    description: u8,
}
impl Frame {
    pub fn end(&self) -> i64 {
        self.pts.saturating_add(self.duration as i64)
    }
    fn validate(&self, total: u64) -> Res<()> {
        if !(1..=MAX_PACKET).contains(&(self.size as usize))
            || self.offset > total
            || self.size as u64 > total - self.offset
            || self.pts.unsigned_abs() > MAX_TIME as u64
        {
            return Err("Invalid sample range or time".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Encoding {
    Encoded(Configuration),
    Vorbis { rate: u32, channels: u16 },
    Pcm {
        rate: u32,
        channels: u16,
        bits: u16,
        float: bool,
    },
}
#[derive(Clone, Debug)]
struct Description {
    format: Encoding,
    nals: Option<Arc<mp4::NalConfig>>,
    flac: Option<flac::Info>,
    vorbis: Option<Arc<vorbis::Setup>>,
    compressed_config: Arc<[u8]>,
}

impl Description {
    // The nominal frame rate is a hint derived from a sample duration.
    // Even adjacent fragments from the same stream can differ by a tick.
    fn compatible(&self, other: &Self) -> bool {
        let same = match (&self.format, &other.format) {
            (
                Encoding::Encoded(Configuration::Video {
                    codec: a,
                    width: w,
                    height: h,
                    ..
                }),
                Encoding::Encoded(Configuration::Video {
                    codec: b,
                    width: x,
                    height: y,
                    ..
                }),
            ) => (a, w, h) == (b, x, y),
            (a, b) => a == b,
        };
        same && self.nals == other.nals && self.flac == other.flac
            && self.compressed_config == other.compressed_config
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u64,
    pub frames: Vec<Frame>,
    initial: Description,
    alternatives: Vec<Description>,
    pub duration: i64,
    pub delay: i64,
    scale: u32,
    defaults: mp4::Defaults,
    vorbis_clock: vorbis::Clock,
    ogg_fragments: Option<Arc<ogg::Fragments>>,
}
impl Track {
    fn new(id: u64, format: Encoding, scale: u32) -> Res<Self> {
        if id == 0 || scale == 0 {
            return Err(INVALID.into());
        }
        if let Encoding::Encoded(ref cfg) = format {
            cfg.validate()?;
        }
        Ok(Self {
            id,
            initial: Description {
                format,
                nals: None,
                flac: None,
                vorbis: None,
                compressed_config: Arc::default(),
            },
            alternatives: Vec::new(),
            scale,
            frames: vec![],
            duration: 0,
            delay: 0,
            defaults: Default::default(),
            vorbis_clock: Default::default(),
            ogg_fragments: None,
        })
    }
    fn description(&self, index: u8) -> Res<&Description> {
        if index == 0 {
            return Ok(&self.initial);
        }
        self.alternatives
            .get(index as usize - 1)
            .ok_or_else(|| INVALID.into())
    }
    fn register(&mut self, desc: Description) -> Res<u8> {
        if desc.compatible(&self.initial) {
            return Ok(0);
        }
        if self.initial.vorbis.is_some() || desc.vorbis.is_some() {
            return Err("Vorbis setup changes require a new source buffer".into());
        }
        if let Some(i) = self.alternatives.iter().position(|v| desc.compatible(v)) {
            return Ok((i + 1) as u8);
        }
        // Bound persistent decoder data independently of the media bytes.
        // A long live stream can reuse slots left behind after eviction.
        const MAX_DESCRIPTIONS: usize = 64;
        if self.alternatives.len() + 1 == MAX_DESCRIPTIONS {
            let mut used = [false; MAX_DESCRIPTIONS];
            for f in &self.frames {
                used[f.description as usize] = true;
            }
            let i = (1..used.len()).find(|&i| !used[i]).ok_or(LIMIT)?;
            self.alternatives[i - 1] = desc;
            return Ok(i as u8);
        }
        self.alternatives.push(desc);
        Ok(self.alternatives.len() as u8)
    }
    pub fn format(&self) -> &Encoding {
        &self.initial.format
    }
    pub fn frame_format(&self, frame: &Frame) -> Res<&Encoding> {
        Ok(&self.description(frame.description)?.format)
    }
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        if let Encoding::Encoded(Configuration::Video { width, height, .. }) = self.initial.format {
            Some((width, height))
        } else {
            None
        }
    }
    pub fn is_video(&self) -> bool {
        self.dimensions().is_some()
    }
    pub fn supported(&self) -> bool {
        match &self.initial.format {
            Encoding::Pcm { .. } | Encoding::Vorbis { .. } => true,
            Encoding::Encoded(cfg) => Decoder::supports(cfg.codec()),
        }
    }
    pub fn packet(&self, frame: &Frame, bytes: &mut dyn Bytes) -> Res<Vec<u8>> {
        frame.validate(bytes.size())?;
        let desc = self.description(frame.description)?;
        let data = if let Some(parts) = self.ogg_fragments.as_ref().and_then(|m| m.get(&frame.offset))
        {
            ogg::gather(parts, frame.size as usize, bytes)?
        } else {
            bytes.read(frame.offset, frame.size as usize)?
        };
        if desc.vorbis.is_some() {
            Ok(data)
        } else if let Some(info) = &desc.flac {
            info.decode(&data)
        } else if let Some(nals) = &desc.nals {
            nals.annex_b(&data, frame.key)
        } else if matches!(desc.format, Encoding::Encoded(Configuration::Ac3 { .. })) {
            mp4::ac3_packet(data, &desc.compressed_config)
        } else if frame.key && !desc.compressed_config.is_empty() {
            if desc.compressed_config.len() + data.len() > MAX_PACKET {
                return Err(LIMIT.into());
            }
            let mut config = desc.compressed_config.to_vec();
            config.extend(data);
            Ok(config)
        } else {
            Ok(data)
        }
    }
    fn push(&mut self, frame: Frame, total: u64) -> Res<()> {
        frame.validate(total)?;
        if self.frames.len() >= MAX_ENTRIES {
            return Err(LIMIT.into());
        }
        self.duration = self.duration.max(frame.end());
        self.frames.push(frame);
        Ok(())
    }
    pub fn seek(&self, time: i64) -> usize {
        // RFC 7845 §4.6 requires at least 80 ms of Opus pre-roll. Four
        // packets can represent only 10 ms for the shortest frame size.
        if self.scale == 48_000
            && matches!(self.format(), Encoding::Encoded(Configuration::Opus { .. }))
        {
            return self.frames.iter()
                .rposition(|f| f.pts <= time.saturating_sub(80_000))
                .unwrap_or(0);
        }
        let n = self
            .frames
            .iter()
            .rposition(|f| f.pts <= time && f.key)
            .unwrap_or(0);
        if self.is_video() {
            n
        } else {
            n.saturating_sub(4)
        }
    }
    fn find_compatible_description(&self, target: &Description) -> Option<u8> {
        if self.initial.compatible(target) {
            return Some(0);
        }
        self.alternatives
            .iter()
            .position(|d| d.compatible(target))
            .map(|i| (i + 1) as u8)
    }
    /// Locate the continuation `(new_index, new_active_description)` in `self`
    /// for a live decoder previously at `(old_index, old_active_description)` in
    /// `old`. Preserves decoders across MSE appends and front `remove()` evictions.
    pub(crate) fn find_continuation(
        &self,
        old: &Track,
        old_index: usize,
        old_desc: u8,
    ) -> Option<(usize, u8)> {
        let active_desc = old.description(old_desc).ok()?;
        let new_desc = self.find_compatible_description(active_desc)?;
        let same_frame = |a: &Frame, b: &Frame| -> bool {
            a.offset == b.offset
                && a.pts == b.pts
                && a.size == b.size
                && a.key == b.key
                && self
                    .description(a.description)
                    .ok()
                    .zip(old.description(b.description).ok())
                    .is_some_and(|(da, db)| da.compatible(db))
        };
        // Fast path: pure append without front eviction.
        if old_index <= self.frames.len()
            && old_index <= old.frames.len()
            && (old_index == 0
                || same_frame(&self.frames[old_index - 1], &old.frames[old_index - 1]))
            && (old_index == old.frames.len()
                || (old_index < self.frames.len()
                    && same_frame(&self.frames[old_index], &old.frames[old_index])))
        {
            if old_index > 0
                && old_index == old.frames.len()
                && let Some(next_f) = self.frames.get(old_index)
                && self.is_video()
                && !next_f.key
                && next_f.pts > self.frames[old_index - 1].end().saturating_add(150_000)
            {
                return None;
            }
            return Some((old_index, new_desc));
        }
        // Check if the last already-submitted frame is still in `self.frames`
        // (covers front eviction and tail appends).
        if old_index > 0
            && let Some(prev) = old.frames.get(old_index - 1)
            && let Some(pos) = self.frames.iter().position(|f| same_frame(f, prev))
        {
            let next_idx = pos + 1;
            if let Some(next_f) = self.frames.get(next_idx)
                && self.is_video()
                && !next_f.key
                && next_f.pts > prev.end().saturating_add(150_000)
            {
                return None;
            }
            return Some((next_idx, new_desc));
        }
        // Check if the exact next unsubmitted frame is still in `self.frames`
        // (covers front eviction right up to the decoder cursor).
        if let Some(next_old) = old.frames.get(old_index)
            && let Some(pos) = self.frames.iter().position(|f| same_frame(f, next_old))
        {
            return Some((pos, new_desc));
        }
        None
    }
}
#[derive(Clone, Debug, Default)]
pub struct Movie {
    pub tracks: Vec<Track>,
    pub duration: i64,
}
impl Movie {
    pub fn open(source: &mut dyn Bytes) -> Res<Self> {
        let header = source.read(0, source.size().min(16) as usize)?;
        let mut movie = if header.starts_with(b"\x1a\x45\xdf\xa3") {
            webm::parse(source)?
        } else if header.starts_with(b"OggS") {
            ogg::parse(source)?
        } else if header.get(4..8).is_some_and(|tag| {
            matches!(
                tag,
                b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"styp"
            )
        }) {
            mp4::parse(source)?
        } else {
            audio::parse(source, &header)?
        };
        movie.tracks.retain(|track| !track.frames.is_empty());
        movie.finish()?;
        Ok(movie)
    }
    fn finish(&mut self) -> Res<()> {
        if self.tracks.is_empty() {
            return Err("No supported media tracks".into());
        }
        if self.tracks.len() > MAX_TRACKS
            || self.tracks.iter().map(|t| t.frames.len()).sum::<usize>() > MAX_ENTRIES
        {
            return Err(LIMIT.into());
        }
        self.duration = self.tracks.iter().map(|t| t.duration).max().unwrap_or(0);
        Ok(())
    }
}
fn us(value: i128, scale: u32) -> Res<i64> {
    if scale == 0 {
        return Err(INVALID.into());
    }
    let n = value.checked_mul(1_000_000).ok_or(INVALID)? / i128::from(scale);
    if n.unsigned_abs() > MAX_TIME as u128 {
        return Err("Invalid media timestamp".into());
    }
    Ok(n as i64)
}
fn take<'a>(buf: &mut &'a [u8], n: usize) -> Res<&'a [u8]> {
    let (head, tail) = buf.split_at_checked(n).ok_or(INVALID)?;
    *buf = tail;
    Ok(head)
}

#[cfg(test)]
mod tests;
