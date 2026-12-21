//! Bounded Media Source Extensions data model. Segments are immutable
//! after parsing. The script thread publishes a new index, while an
//! in-progress decode retains the previous view until its next poll.
use crate::*;
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock, atomic::{AtomicU64, Ordering}},
    thread::Thread,
};
const ADDRESS_SPACE: u64 = 1 << 48;
pub const MAX_BUFFER_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_APPEND: usize = 32 * 1024 * 1024;
/// Safety margin behind `HTMLMediaElement.currentTime` (2.0s in microseconds)
/// preserved during W3C MSE §3.5.4 automatic coded frame eviction.
pub const EVICTION_SAFETY_MARGIN_US: i64 = 2_000_000;
pub type Ranges = Vec<(i64, i64)>;

/// Bounded range display for diagnostics. Include both the first and last
/// intervals on highly fragmented timelines. Units are microseconds.
pub struct TraceRanges<'a>(pub &'a [(i64, i64)]);
impl std::fmt::Display for TraceRanges<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            return f.write_str("empty");
        }
        for (i, &(a, b)) in self.0.iter().take(4).enumerate() {
            if i != 0 { f.write_str(",")?; }
            write!(f, "{a}:{b}")?;
        }
        if self.0.len() > 4 && let Some(&(a, b)) = self.0.last() {
            write!(f, ",..,{a}:{b}")?;
        }
        Ok(())
    }
}

/// Forward distance to the first playable sample, or -1 for an empty tail.
pub fn gap_at(ranges: &[(i64, i64)], position: i64) -> i64 {
    let index = ranges.partition_point(|&(_, end)| end <= position);
    ranges.get(index).map_or(-1, |&(start, _)| (start - position).max(0))
}

pub(crate) struct Unit {
    pub movie: Movie,
    pub bytes: Arc<[u8]>,
    pub new_init: bool,
    // An open WebM cluster releases one block per unit. They still share
    // the presentation time mapping of the same media segment.
    pub continues_cluster: bool,
}

/// There is one active track buffer per kind. A new initialization
/// segment may change its track IDs, codec settings or dimensions. It
/// may not silently add or remove a track (MSE, initialization segment
/// received). Validate even an init that has no media in this append.
#[derive(Clone, Default)]
pub(crate) struct Schema {
    tracks: Option<(usize, usize)>,
    new_init: bool,
}
impl Schema {
    pub fn check(&mut self, movie: &Movie, kind: &MediaType) -> Res<()> {
        let video = movie.tracks.iter().filter(|t| t.is_video()).count();
        let audio = movie.tracks.len() - video;
        if movie.tracks.is_empty()
            || video > 1
            || audio > 1
            || self.tracks.is_some_and(|v| v != (video, audio))
        {
            return Err("Unsupported source buffer track layout".into());
        }
        for track in &movie.tracks {
            if track.is_video() && !kind.video
                || (kind.vorbis || !kind.codecs.is_empty())
                    && match track.format() {
                        Encoding::Vorbis { .. } => !kind.vorbis,
                        Encoding::Encoded(c) => !kind.codecs.contains(&c.codec()),
                        Encoding::Pcm { .. } => true,
                    }
            {
                return Err("Undeclared source buffer codec".into());
            }
        }
        self.tracks = Some((video, audio));
        self.new_init = true;
        Ok(())
    }
    pub fn take_init(&mut self) -> bool {
        std::mem::take(&mut self.new_init)
    }
}
enum Parser {
    Mp4(mp4::Incremental),
    Webm(webm::Incremental),
}
impl Parser {
    fn for_type(kind: &MediaType) -> Res<Self> {
        match kind.container {
            Container::Mp4 => Ok(Self::Mp4(Default::default())),
            Container::Webm => Ok(Self::Webm(Default::default())),
            _ => Err("Unsupported source buffer type".into()),
        }
    }
}
impl MediaType {
    pub fn mse_enabled(&self) -> bool {
        matches!(self.container, Container::Mp4 | Container::Webm) && self.supported()
    }
}

fn track_ranges(track: &Track) -> Ranges {
    let mut ranges = Vec::new();
    for f in &track.frames {
        // Frames are stored in decode order. Merge their presentation
        // intervals separately, including reordered H.264 B frames.
        let start = f.pts.max(0);
        let end = f.end();
        if end > start {
            ranges.push((start, end));
        }
    }
    ranges.sort_unstable();
    let mut out: Ranges = Vec::new();
    for (a, b) in ranges {
        // Vorbis packet boundaries come from an exact sample clock. A
        // small gap can be an explicitly removed block, not rounding.
        let tolerance = if track.initial.vorbis.is_some() {
            0
        } else {
            (b - a).saturating_mul(2).clamp(50_000, 120_000)
        };
        if let Some(last) = out.last_mut()
            && a <= last.1 + tolerance
        {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b));
        }
    }
    out
}
fn intersect(a: &[(i64, i64)], b: &[(i64, i64)]) -> Ranges {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if lo < hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}
fn ranges(movie: &Movie, ended: bool) -> Ranges {
    movie
        .tracks
        .iter()
        .map(|track| {
            let mut r = track_ranges(track);
            if ended && let Some(p) = r.last_mut() {
                p.1 = movie.duration;
            }
            r
        })
        .reduce(|a, b| intersect(&a, &b))
        .unwrap_or_default()
}

#[derive(Default, Clone)]
struct Storage {
    bytes: BTreeMap<u64, Arc<[u8]>>,
    movie: Movie,
    // A WebM packet can arrive in an earlier append than its overlap partner.
    // Keep its compressed bytes charged to the buffer until the pair is complete.
    vorbis_primer: Option<Frame>,
}
impl Storage {
    fn save_primer(&mut self, mut packet: Frame, offset: i64) -> Res<()> {
        // Keep the source time while the packet is private. A subsequent
        // timestampOffset or mode change can move the whole overlap pair.
        packet.pts = packet.pts.checked_sub(offset).ok_or(INVALID)?;
        self.vorbis_primer = Some(packet);
        Ok(())
    }

    fn discard_primer(&mut self) {
        if self.vorbis_primer.take().is_some() {
            self.trim();
        }
    }

    fn len(&self) -> usize {
        self.bytes.values().map(|b| b.len()).sum()
    }
    fn trim(&mut self) {
        let mut keep = std::collections::HashSet::new();
        let mut primers = BTreeMap::new();
        let mut mark_primer = |f: &Frame| {
            if let Some((&base, _)) = self.bytes.range(..=f.offset).next_back() {
                let end = f.offset + u64::from(f.size);
                let range = primers.entry(base).or_insert(f.offset..end);
                range.start = range.start.min(f.offset);
                range.end = range.end.max(end);
            }
        };
        if let Some(primer) = &self.vorbis_primer {
            mark_primer(primer);
        }
        self.movie.duration = 0;
        for t in &mut self.movie.tracks {
            t.duration = t.frames.iter().map(Frame::end).max().unwrap_or(0);
            self.movie.duration = self.movie.duration.max(t.duration);
            let mut span = 0..0;
            for f in &t.frames {
                if t.initial.vorbis.is_some() && f.duration == 0 {
                    mark_primer(f);
                    continue;
                }
                if !span.contains(&f.offset)
                    && let Some((&base, bytes)) = self.bytes.range(..=f.offset).next_back()
                {
                    span = base..base + bytes.len() as u64;
                    keep.insert(base);
                }
            }
        }
        // A single overlap packet must not pin an entire evicted cluster.
        // Preserve the original virtual offsets and older immutable views.
        for (base, span) in primers {
            if keep.contains(&base) {
                continue;
            }
            let data = &self.bytes[&base];
            let bounds = (span.start - base) as usize..(span.end - base) as usize;
            if bounds.len() < data.len() && let Some(bytes) = data.get(bounds) {
                self.bytes.insert(span.start, Arc::from(bytes));
                keep.insert(span.start);
            } else {
                keep.insert(base);
            }
        }
        self.bytes.retain(|start, _| keep.contains(start));
    }
}
// An open WebM cluster can be delivered one packet at a time. Keep its
// tentative mapping private until the first visible interval is committed.
#[derive(Clone, Copy, Default)]
struct VorbisSequence {
    offset: Option<i64>,
    end: i64,
    rate: u32,
    remainder: u64,
}

impl VorbisSequence {
    fn align(&mut self, frames: &mut [Frame], rate: u32) {
        // Recover the integral PCM count from each packet duration. Carry
        // fractions of a microsecond across adjacent groups (e.g. 44.1 kHz)
        // instead of truncating a fraction on every append. Native PTS and
        // the cumulative clock can differ by one tick due to rounding.
        let hz = u64::from(rate);
        for f in frames {
            if self.rate == rate && f.pts.abs_diff(self.end) <= 1 {
                f.pts = self.end;
            } else {
                self.remainder = 0;
                self.rate = rate;
            }
            let samples = (u64::from(f.duration) * hz + 500_000) / 1_000_000;
            let elapsed = samples * 1_000_000 + self.remainder;
            f.duration = (elapsed / hz) as u32;
            self.remainder = elapsed % hz;
            self.end = f.end();
        }
    }
}

pub struct Buffer {
    parser: Parser,
    schema: Schema,
    need_key: bool,
    kind: MediaType,
    storage: Storage,
    revision: u64,
    cached_ranges: OnceLock<Ranges>,
    next: u64,
    pub timestamp_offset: i64,
    pub window: (i64, i64),
    pub sequence: bool,
    sequence_start: Option<i64>,
    vorbis_sequence: VorbisSequence,
    pub updating: bool,
}
// Unique across buffers: removeSourceBuffer + a new buffer can reuse a list
// index, timestamps and offsets, but not the previously published timeline.
fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
fn remove_frames(t: &mut Track, start: i64, end: i64, dependencies: bool) -> bool {
    let video = t.is_video();
    let in_cut = |f: &Frame| (start == 0 || start <= f.pts) && f.pts < end;
    let mut changed = false;
    if t.initial.vorbis.is_some() {
        // Overlap-add needs exactly the preceding packet. A zero-duration
        // primer moves together with its dependent block on subsequent cuts.
        for i in 1..t.frames.len() {
            let (before, after) = t.frames.split_at_mut(i);
            let prev = &mut before[i - 1];
            let next = &after[0];
            if prev.duration != 0 && next.duration != 0 && in_cut(prev) && !in_cut(next) {
                prev.duration = 0;
                prev.pts = next.pts;
                changed = true;
            }
        }
    }
    let before = t.frames.len();
    let mut key_required = false;
    t.frames.retain(|f| {
        if in_cut(f) {
            key_required = dependencies && video;
            false
        } else {
            if f.key {
                key_required = false;
            }
            !key_required
        }
    });
    changed || before != t.frames.len()
}

/// A retry may cover a GOP the decoder is currently reading. Preserve its
/// packet offsets only when both the coded data and the timeline are equal.
/// Comparing the full unit also distinguishes equal-length ABR replacements.
fn identical_samples(
    existing: &[Frame],
    incoming: &[Frame],
    packets: &BTreeMap<u64, Arc<[u8]>>,
    base: u64,
    data: &[u8],
) -> bool {
    let Some(old) = existing.get(..incoming.len()) else {
        return false;
    };
    let Some((a, b)) = old.first().zip(incoming.first()) else {
        return false;
    };
    // A prefix taken from a previous unit cannot be verified against data.
    let Some(origin) = b
        .offset
        .checked_sub(base)
        .and_then(|at| a.offset.checked_sub(at))
    else {
        return false;
    };
    old.iter().zip(incoming).all(|(a, b)| {
        b.offset.checked_sub(base).is_some_and(|at| a.offset.checked_sub(origin) == Some(at))
            && a.pts == b.pts
            && a.duration == b.duration
            && a.description == b.description
            && a.size == b.size
            && a.key == b.key
    }) && packets.get(&origin).is_some_and(|old| old.as_ref() == data)
}

/// A refill can supply the original predecessor as an audible packet.
/// Drop the saved copy only when the compressed bytes actually match.
fn replaces_primer(
    saved: &Frame,
    last: &Frame,
    packets: &BTreeMap<u64, Arc<[u8]>>,
    base: u64,
    data: &[u8],
) -> bool {
    if saved.duration != 0 || saved.pts != last.end() || saved.size != last.size {
        return false;
    }
    let Some((&origin, old)) = packets.range(..=saved.offset).next_back() else {
        return false;
    };
    let Some(at) = last.offset.checked_sub(base) else { return false; };
    let begin = (saved.offset - origin) as usize;
    let len = saved.size as usize;
    old.get(begin..begin + len)
        .is_some_and(|bytes| data.get(at as usize..at as usize + len) == Some(bytes))
}

impl Buffer {
    pub fn new(kind: &MediaType) -> Res<Self> {
        Ok(Self {
            parser: Parser::for_type(kind)?,
            schema: Schema::default(),
            need_key: true,
            kind: kind.clone(),
            storage: Storage::default(),
            revision: next_revision(),
            cached_ranges: OnceLock::new(),
            next: 0,
            timestamp_offset: 0,
            window: (0, i64::MAX),
            sequence: false,
            sequence_start: None,
            vorbis_sequence: VorbisSequence::default(),
            updating: false,
        })
    }
    pub fn change_type(&mut self, kind: &MediaType) -> Res<()> {
        self.parser = Parser::for_type(kind)?;
        self.storage.discard_primer();
        self.vorbis_sequence = VorbisSequence::default();
        self.need_key = true;
        self.kind = kind.clone();
        Ok(())
    }
    pub fn initialization(&self) -> Option<&Movie> {
        match &self.parser {
            Parser::Mp4(p) => p.init.as_ref(),
            Parser::Webm(p) => p.init.as_ref(),
        }
    }
    pub fn highest_pts(&self) -> i64 {
        self.storage
            .movie
            .tracks
            .iter()
            .flat_map(|t| t.frames.iter().map(|f| f.pts))
            .max()
            .unwrap_or(0)
    }
    pub fn pending(&self) -> usize {
        match &self.parser {
            Parser::Mp4(p) => p.pending(),
            Parser::Webm(p) => p.pending(),
        }
    }
    pub fn bytes(&self) -> usize {
        self.pending() + self.storage.len()
    }
    pub fn ranges(&self) -> Ranges {
        self.ranges_for_state(false)
    }
    /// Log only byte counts and presentation intervals, never media bytes.
    pub fn trace_tracks(&self, context: std::fmt::Arguments<'_>, position: i64) {
        let tracks = &self.storage.movie.tracks;
        for track in tracks {
            let ranges = if tracks.len() == 1 { self.ranges() } else { track_ranges(track) };
            let largest = ranges.windows(2).map(|w| w[1].0 - w[0].1).max().unwrap_or(0);
            trace(format_args!(
                "event=mse_track {context} kind={} rev={} frames={} ranges={} count={} gap_us={} largest_gap_us={} end_us={}",
                if track.is_video() { "video" } else { "audio" }, self.revision,
                track.frames.len(), TraceRanges(&ranges), ranges.len(), gap_at(&ranges, position),
                largest, track.duration,
            ));
        }
    }
    pub fn ranges_for_state(&self, ended: bool) -> Ranges {
        // An initialized track with no samples participates in the intersection.
        if self.schema.tracks.is_some_and(|(v, a)| self.storage.movie.tracks.len() < v + a) {
            return Vec::new();
        }
        if ended {
            return ranges(&self.storage.movie, true);
        }
        self.cached_ranges
            .get_or_init(|| ranges(&self.storage.movie, false))
            .clone()
    }
    fn timeline_changed(&mut self) {
        self.revision = next_revision();
        self.cached_ranges.take();
    }
    pub fn duration(&self) -> i64 {
        self.storage.movie.duration
    }
    pub fn abort(&mut self) {
        self.storage.discard_primer();
        self.vorbis_sequence = VorbisSequence::default();
        match &mut self.parser {
            Parser::Mp4(p) => p.abort(),
            Parser::Webm(p) => p.abort(),
        }
        self.window = (0, i64::MAX);
        self.need_key = true;
        self.updating = false;
    }
    pub fn set_sequence_start(&mut self, us: i64) {
        self.timestamp_offset = us;
        self.sequence_start = Some(us);
        self.vorbis_sequence = VorbisSequence::default();
    }
    pub fn set_sequence_mode(&mut self, enabled: bool) {
        self.sequence = enabled;
        self.vorbis_sequence = VorbisSequence::default();
        // Setting mode establishes a group start. The public offset
        // changes only when the first coded frames give it a timestamp.
        self.sequence_start = enabled.then_some(self.duration());
    }
    pub fn remove(&mut self, start: i64, end: i64) {
        let mut removed = false;
        for t in &mut self.storage.movie.tracks {
            removed |= remove_frames(t, start, end, true);
        }
        if removed {
            self.storage.trim();
            self.timeline_changed();
        }
    }
    /// W3C MSE §3.5.4 Coded Frame Eviction Algorithm: evicts already-played
    /// GOPs / coded frames safely behind `current_time_us - EVICTION_SAFETY_MARGIN_US`
    /// in chronological order until `self.bytes() + incoming_bytes <= limit_bytes`,
    /// preserving the active GOP's keyframe and updating buffered ranges cleanly.
    /// Returns the number of encoded bytes freed.
    ///
    /// Video is cut by decode-order keyframe index, so leading B-frames of an
    /// open GOP (decoded after, but presented before, their keyframe) can never
    /// re-arm dependency removal and wipe the retained GOP. Audio-only buffers
    /// are cut only at whole segment boundaries. If no candidate releases any
    /// bytes the buffer is left untouched.
    pub fn evict_played(
        &mut self,
        current_time_us: i64,
        incoming_bytes: usize,
        limit_bytes: usize,
    ) -> usize {
        let before = self.bytes();
        if before.saturating_add(incoming_bytes) <= limit_bytes {
            return 0;
        }
        let safe_limit = current_time_us.saturating_sub(EVICTION_SAFETY_MARGIN_US);
        if safe_limit <= 0 {
            return 0;
        }
        let snapshot = self.storage.clone();
        let video = self.storage.movie.tracks.iter().position(Track::is_video);
        let mut changed = false;
        if let Some(v) = video {
            // Keyframes in decode order that advance to a newer storage `Unit`,
            // so every eviction step releases at least one `Arc<[u8]>` chunk.
            let segment = |offset: u64| {
                self.storage.bytes.range(..=offset).next_back().map(|(&b, _)| b)
            };
            let vframes = &self.storage.movie.tracks[v].frames;
            let mut prev = vframes.first().and_then(|f| segment(f.offset));
            let mut keys: Vec<(u64, i64)> = Vec::new();
            for f in vframes.iter().skip(1) {
                if f.key && f.pts <= safe_limit {
                    let seg = segment(f.offset);
                    if seg != prev {
                        prev = seg;
                        keys.push((f.offset, f.pts));
                    }
                }
            }
            for (offset, pts) in keys {
                let frames = &mut self.storage.movie.tracks[v].frames;
                let Some(cut) = frames
                    .iter()
                    .position(|f| f.key && f.offset == offset && f.pts == pts)
                    .filter(|&i| i > 0)
                else {
                    continue;
                };
                frames.drain(..cut);
                let retained_min = frames.iter().map(|f| f.pts).min().unwrap_or(pts);
                for (i, t) in self.storage.movie.tracks.iter_mut().enumerate() {
                    if i != v {
                        remove_frames(t, 0, retained_min, false);
                    }
                }
                self.storage.trim();
                changed = true;
                if self.storage.len() + self.pending() + incoming_bytes <= limit_bytes {
                    break;
                }
            }
        } else {
            // Audio-only: cut at segment boundaries. Vorbis can retain a
            // single compressed primer from the last removed segment.
            let mut cuts: Vec<i64> = Vec::new();
            for track in &self.storage.movie.tracks {
                let segment = |offset: u64| {
                    self.storage.bytes.range(..=offset).next_back().map(|(&b, _)| b)
                };
                let mut prev = track.frames.first().and_then(|f| segment(f.offset));
                for f in track.frames.iter().skip(1) {
                    let seg = segment(f.offset);
                    if seg != prev {
                        prev = seg;
                        if f.pts <= safe_limit {
                            cuts.push(f.pts);
                        }
                    }
                }
            }
            cuts.sort_unstable();
            cuts.dedup();
            for cut in cuts {
                for t in &mut self.storage.movie.tracks {
                    remove_frames(t, 0, cut, false);
                }
                self.storage.trim();
                changed = true;
                if self.storage.len() + self.pending() + incoming_bytes <= limit_bytes {
                    break;
                }
            }
        }
        if !changed {
            return 0;
        }
        let freed = before.saturating_sub(self.bytes());
        if freed == 0 {
            // Never discard playable media without releasing memory.
            self.storage = snapshot;
            return 0;
        }
        self.timeline_changed();
        freed
    }

    pub fn append(&mut self, data: &[u8]) -> Res<()> {
        self.append_at(data, None)
    }

    pub fn append_at(&mut self, data: &[u8], current_time_us: Option<i64>) -> Res<()> {
        if data.len() > MAX_APPEND {
            return Err(LIMIT.into());
        }
        if self.bytes() + data.len() > MAX_BUFFER_BYTES {
            if let Some(pos_us) = current_time_us {
                self.evict_played(pos_us, data.len(), MAX_BUFFER_BYTES);
            }
            if self.bytes() + data.len() > MAX_BUFFER_BYTES {
                return Err(LIMIT.into());
            }
        }
        let mut schema = self.schema.clone();
        let units = match &mut self.parser {
            Parser::Mp4(p) => p.append(data, &mut schema, &self.kind)?,
            Parser::Webm(p) => p.append(data, &mut schema, &self.kind)?,
        };
        if units.is_empty() {
            if schema.new_init {
                self.storage.discard_primer();
            }
            if self.schema.tracks != schema.tracks {
                self.timeline_changed();
            }
            self.schema = schema;
            return Ok(());
        }
        let mut need_key = self.need_key;
        let mut changed = self.schema.tracks != schema.tracks;
        let mut result = self.storage.clone();
        let mut next = self.next;
        let mut offset = self.timestamp_offset;
        let mut count = result
            .movie
            .tracks
            .iter()
            .map(|t| t.frames.len())
            .sum::<usize>();
        let mut sequence_start = self.sequence_start;
        let mut vorbis_sequence = self.vorbis_sequence;
        for unit in units {
            need_key |= unit.new_init;
            if unit.new_init && result.vorbis_primer.take().is_some() {
                changed = true;
            }
            let base = next;
            let mut retained = false;
            let mut committed = false;
            let previous_offset = offset;
            let vorbis_group = self.sequence
                && unit.movie.tracks.iter().any(|t| t.initial.vorbis.is_some());
            next = base
                .checked_add(unit.bytes.len() as u64)
                .filter(|&p| p < ADDRESS_SPACE)
                .ok_or(LIMIT)?;
            if self.sequence {
                let first = unit
                    .movie
                    .tracks
                    .iter()
                    .flat_map(|t| t.frames.iter())
                    .map(|f| f.pts)
                    .min()
                    .unwrap_or(0);
                // Do not re-anchor every packet to movie.duration. A primer
                // and any pre-window blocks advance the input timeline but
                // do not create a buffered interval.
                if !vorbis_group || unit.new_init || !(unit.continues_cluster
                    || result.vorbis_primer.as_ref().is_some_and(|p| p.end() == first))
                {
                    vorbis_sequence.offset = None;
                }
                offset = match vorbis_sequence.offset {
                    Some(shift) => shift,
                    None => sequence_start.unwrap_or(result.movie.duration)
                        .checked_sub(first).ok_or(INVALID)?,
                };
                if vorbis_group {
                    vorbis_sequence.offset = Some(offset);
                } else {
                    sequence_start = None;
                }
            }
            for mut part in unit.movie.tracks {
                if part.frames.is_empty() {
                    continue;
                }
                let video = part.is_video();
                let mut frames = std::mem::take(&mut part.frames);
                for f in &mut frames {
                    f.offset = f.offset.checked_add(base).ok_or(INVALID)?;
                    f.pts = f
                        .pts
                        .checked_add(offset)
                        .filter(|p| p.unsigned_abs() <= MAX_TIME as u64)
                        .ok_or(INVALID)?;
                }
                let vorbis = part.initial.vorbis.is_some();
                if self.sequence && let Encoding::Vorbis { rate, .. } = *part.format() {
                    // Excluded blocks still advance the native sample clock.
                    vorbis_sequence.align(&mut frames, rate);
                }
                // At zero a block crossing the boundary is itself audible.
                // At a positive append-window start it is discarded by MSE
                // but still needed to overlap with the next Vorbis block.
                let before_window = |f: &Frame| {
                    (vorbis && f.duration == 0)
                        || f.pts < self.window.0 && (self.window.0 != 0 || f.end() <= 0 || video)
                };
                if vorbis
                    && let Some(prev) = frames.iter().take_while(|f| before_window(f)).last()
                {
                    result.save_primer(prev.clone(), offset)?;
                    retained = true;
                }
                frames.retain(|f| {
                    let keep = !before_window(f) && f.end() <= self.window.1;
                    if !video {
                        return keep;
                    }
                    if !keep {
                        need_key = true;
                        return false;
                    }
                    if f.key {
                        need_key = false;
                    }
                    !need_key
                });
                if frames.is_empty() {
                    continue;
                }
                if vorbis
                    && let Some(mut primer) = result.vorbis_primer.take()
                    && primer.end().checked_add(offset)
                        .is_some_and(|p| p.abs_diff(frames[0].pts) <= 1)
                    && frames[0].duration != 0
                {
                    // Co-locate the decode-only primer with its dependent
                    // packet. Removing or replacing an earlier interval must
                    // not erase this dependency, or vice versa.
                    primer.pts = frames[0].pts;
                    primer.duration = 0;
                    frames.insert(0, primer);
                }
                let (t, description) = if let Some(i) = result
                    .movie
                    .tracks
                    .iter()
                    .position(|t| t.is_video() == video)
                {
                    let t = &mut result.movie.tracks[i];
                    let desc = t.register(part.initial)?;
                    (t, desc)
                } else {
                    part.duration = 0;
                    result.movie.tracks.push(part);
                    (result.movie.tracks.last_mut().unwrap(), 0)
                };
                let mut lo = frames.iter().map(|f| f.pts).min().unwrap();
                let overlap_limit = if vorbis { t.duration } else { t.duration - 2000 };
                let mut i = if lo >= overlap_limit {
                    t.frames.len()
                } else {
                    t.frames
                        .iter()
                        .position(|f| f.pts >= lo)
                        .unwrap_or(t.frames.len())
                };
                if vorbis && frames[0].duration != 0
                    && (i == 0 || t.frames[i - 1].end() < lo)
                {
                    if let Some(primer) = t.frames.get(i).filter(|f| f.duration == 0 && f.pts == lo) {
                        frames.insert(0, primer.clone());
                    } else if frames.len() == 1 {
                        // remove() may have emptied the entire track between
                        // appends. Without a predecessor this packet cannot
                        // produce samples, but it can prime the next one.
                        result.save_primer(frames.remove(0), offset)?;
                        retained = true;
                        continue;
                    } else {
                        lo = frames[1].pts;
                        frames[0].pts = lo;
                        frames[0].duration = 0;
                    }
                }
                if video
                    && !frames[0].key
                    && (i == 0
                        || t.frames[i - 1].description != description
                        || t.frames[i - 1].end() + 100_000 < lo)
                {
                    let Some(first) = frames.iter().position(|f| f.key) else {
                        need_key = true;
                        continue;
                    };
                    frames.drain(..first);
                    lo = frames.iter().map(|f| f.pts).min().unwrap();
                }
                for f in &mut frames {
                    f.description = description;
                }
                let hi = frames.iter().map(Frame::end).max().unwrap();
                if lo < overlap_limit {
                    if identical_samples(&t.frames[i..], &frames, &result.bytes, base, &unit.bytes) {
                        committed = true;
                        continue;
                    }
                    let before = t.frames.len();
                    remove_frames(t, lo, hi, true);
                    count -= before - t.frames.len();
                    i = t
                        .frames
                        .iter()
                        .position(|f| f.pts >= lo)
                        .unwrap_or(t.frames.len());
                } else {
                    i = t.frames.len();
                }
                if vorbis
                    && let (Some(saved), Some(last)) = (t.frames.get(i), frames.last())
                    && replaces_primer(saved, last, &result.bytes, base, &unit.bytes)
                {
                    t.frames.remove(i);
                    count -= 1;
                }
                count += frames.len();
                if count > MAX_ENTRIES {
                    return Err(LIMIT.into());
                }
                t.frames.splice(i..i, frames);
                retained = true;
                committed = true;
                t.duration = t.duration.max(hi);
                result.movie.duration = result.movie.duration.max(hi);
            }
            if vorbis_group {
                if committed {
                    sequence_start = None;
                } else {
                    // Preserve the requested group start and the public
                    // timestampOffset until a coded interval is published.
                    offset = previous_offset;
                }
            }
            if !retained {
                next = base;
                continue;
            }
            if result.bytes.len() >= 32768 {
                return Err(LIMIT.into());
            }
            result.bytes.insert(base, unit.bytes);
            changed = true;
        }
        // An init can also follow a media block in the same append.
        if schema.new_init && result.vorbis_primer.take().is_some() {
            changed = true;
        }
        self.schema = schema;
        self.need_key = need_key;
        if changed {
            result.trim();
            self.storage = result;
            self.timeline_changed();
        }
        self.next = next;
        self.timestamp_offset = offset;
        self.sequence_start = sequence_start;
        self.vorbis_sequence = vorbis_sequence;
        Ok(())
    }
}

/// A single media element may be attached to a feed at a time. Each
/// publish replaces the immutable view, even if the consumer has not
/// seen an earlier update. Holding an old view keeps the old bytes and
/// frame index consistent until the decoder can switch both at once.
#[derive(Default, Clone)]
pub struct Feed(Arc<Mutex<Head>>);
#[derive(Default)]
struct Head {
    revision: u64,
    published: Vec<u64>,
    view: View,
    consumer: Option<Thread>,
    wakers: Vec<ferrum_platform::media::WakeSignal>,
}
#[derive(Default, Clone)]
pub(crate) struct View {
    storage: Arc<Storage>,
    pub(crate) initialized: bool,
    pub(crate) audio_revision: Option<(usize, u64)>,
    pub(crate) video_revision: Option<(usize, u64)>,
    pub(crate) ended: bool,
    pub(crate) ranges: Arc<[(i64, i64)]>,
    pub(crate) duration: i64,
}
impl View {
    pub fn movie(&self) -> &Movie {
        &self.storage.movie
    }
}
impl Bytes for View {
    fn size(&self) -> u64 {
        self.storage
            .bytes
            .last_key_value()
            .map_or(0, |(&at, data)| at + data.len() as u64)
    }
    fn read(&mut self, at: u64, len: usize) -> Res<Vec<u8>> {
        if len > MAX_PACKET {
            return Err(LIMIT.into());
        }
        let (&base, bytes) = self.storage.bytes.range(..=at).next_back().ok_or(INVALID)?;
        let start = usize::try_from(at - base).map_err(|_| INVALID)?;
        bytes
            .get(start..start.checked_add(len).ok_or(INVALID)?)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| INVALID.into())
    }
}
impl Feed {
    pub fn publish(&self, buffers: &[&Buffer], declared: Option<i64>, ended: bool) -> Res<()> {
        if buffers.len() > MAX_TRACKS {
            return Err(LIMIT.into());
        }
        let highest_end = buffers.iter().map(|b| b.duration()).max().unwrap_or(0);
        let duration = declared
            .filter(|&v| v >= 0 && v != i64::MAX)
            .unwrap_or(highest_end);
        {
            let head = self.0.lock().unwrap_or_else(|e| e.into_inner());
            // Partial appendBuffer chunks often contain no complete unit. The
            // parser keeps their bytes, but no decoder/index work is needed.
            if head.revision != 0
                && head.view.duration == duration
                && head.view.ended == ended
                && head.published.iter().copied().eq(buffers.iter().map(|b| b.revision))
            {
                return Ok(());
            }
        }
        let mut total = 0;
        let mut audio_revision = None;
        let mut video_revision = None;
        let mut storage = Storage::default();
        for (index, buf) in buffers.iter().enumerate() {
            let prefix = index as u64 * ADDRESS_SPACE;
            let old = &buf.storage;
            for t in &old.movie.tracks {
                if t.frames.is_empty() {
                    continue;
                }
                total += t.frames.len();
                if total > MAX_ENTRIES {
                    return Err(LIMIT.into());
                }
                if storage
                    .movie
                    .tracks
                    .iter()
                    .any(|s| s.is_video() == t.is_video())
                {
                    return Err("A track of this kind is already active".into());
                }
                if t.is_video() {
                    video_revision = Some((index, buf.revision));
                } else {
                    audio_revision = Some((index, buf.revision));
                }
                let mut t = t.clone();
                for f in &mut t.frames {
                    f.offset += prefix;
                }
                storage.movie.duration = storage.movie.duration.max(t.duration);
                storage.movie.tracks.push(t);
            }
            storage.bytes.extend(
                old.bytes
                    .iter()
                    .map(|(&at, bytes)| (at + prefix, bytes.clone())),
            );
        }
        let ranges = buffers.iter()
            .filter(|b| b.schema.tracks.is_some())
            .map(|b| {
                let mut ranges = b.ranges_for_state(ended);
                if ended && let Some(last) = ranges.last_mut() {
                    last.1 = highest_end;
                }
                ranges
            })
            .reduce(|a, b| intersect(&a, &b))
            .unwrap_or_default();
        if ranges.len() > 32768 {
            return Err(LIMIT.into());
        }
        let view = View {
            storage: Arc::new(storage),
            initialized: buffers.iter().all(|b| b.schema.tracks.is_some()),
            audio_revision,
            video_revision,
            ended,
            ranges: ranges.into(),
            duration,
        };
        let mut head = self.0.lock().unwrap_or_else(|e| e.into_inner());
        head.revision = head.revision.wrapping_add(1);
        head.published.clear();
        head.published.extend(buffers.iter().map(|b| b.revision));
        head.view = view;
        if let Some(t) = &head.consumer {
            t.unpark();
        }
        for waker in &head.wakers {
            waker.wake();
        }
        Ok(())
    }
    pub(crate) fn register_waker(&self, waker: ferrum_platform::media::WakeSignal) {
        let mut h = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if h.wakers.len() >= 8 {
            h.wakers.remove(0);
        }
        h.wakers.push(waker);
    }
    pub fn buffered(&self) -> Ranges {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view
            .ranges
            .to_vec()
    }
    /// Read the current published range without copying the entire index.
    pub fn buffered_end(&self, position: i64) -> Option<i64> {
        let head = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let ranges = &head.view.ranges;
        let i = ranges.partition_point(|&(start, _)| start <= position);
        let end = ranges.get(i.checked_sub(1)?)?.1;
        (position <= end).then_some(end)
    }
    pub(crate) fn observe(&self, revision: &mut u64) -> Option<View> {
        let mut h = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if h.consumer.is_none() {
            h.consumer = Some(std::thread::current());
        }
        if h.revision == *revision {
            return None;
        }
        *revision = h.revision;
        Some(h.view.clone())
    }
}
