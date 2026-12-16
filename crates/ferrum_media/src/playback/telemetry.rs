//! Opt-in queue observations. The media clocks never wait on each other to
//! produce a sample. The decoder has at most one in-flight video request.
use super::*;

pub(super) struct Monitor(Option<Instant>);

impl Monitor {
    pub fn new() -> Self {
        Self(trace_start())
    }

    pub fn due(&mut self) -> bool {
        let Some(next) = &mut self.0 else { return false };
        let now = Instant::now();
        if now < *next {
            return false;
        }
        *next = now + Duration::from_secs(1);
        true
    }
}

fn remaining(track: &Track, index: usize) -> (usize, u64) {
    let frames = track.frames.get(index..).unwrap_or_default();
    (frames.len(), frames.iter().map(|f| u64::from(f.size)).sum())
}

pub(super) fn video(player: u64, snap: &Snapshot, stream: Option<&Video>, rev: u64, rate: f64) {
    let (frames, bytes) = stream.map_or((0, 0), |v| remaining(&v.stream.track, v.stream.index));
    let queued = stream.map_or(0, |v| v.queue.len());
    let allocated = stream.map_or(0, |v| v.queue.iter().map(|s| s.data.capacity()).sum::<usize>());
    let pool = stream.map_or(0, |v| {
        v.pool.iter().chain(&v.nv12_arc_pool).map(|b| b.len()).sum::<usize>()
            + v.nv12_pool.iter().map(Vec::capacity).sum::<usize>()
    });
    let first = stream.and_then(Video::next_pts).unwrap_or(-1);
    let last = stream.and_then(|v| v.queue.back()).map_or(-1, |s| s.pts_us);
    trace(format_args!(
        "event=video_queue player={player} rev={rev} pos_us={} playing={} waiting={} seeking={} ended={} rate={rate} encoded_frames={frames} encoded_bytes={bytes} decoder_samples={} pending={} needs_input={} queue_frames={queued} queue_bytes={allocated} pool_bytes={pool} limit_frames={LOOKAHEAD_FRAMES} limit_bytes={LOOKAHEAD_BYTES} wall_limit_us={LOOKAHEAD_WALL_US} first_us={first} last_us={last} decoded={} presented={} dropped={} ranges={} gap_us={}",
        snap.position, snap.running, snap.waiting, snap.seeking, snap.ended,
        stream.map_or(0, |v| v.stream.in_decoder), stream.is_some_and(|v| v.stream.pending),
        stream.is_some_and(|v| v.needs_input), snap.decoded, snap.presented, snap.dropped,
        segments::TraceRanges(&snap.buffered), segments::gap_at(&snap.buffered, snap.position),
    ));
}

pub(super) fn audio(player: u64, sound: &Sound, stream: Option<&Stream>, position: i64,
                    generation: u64, rate: f64, feeding: bool) {
    let (frames, bytes) = stream.map_or((0, 0), |s| remaining(&s.track, s.index));
    let (device_us, limit_us, channels, sample_rate) = sound.device.as_ref()
        .map_or((0, 0, 0, 0), |(device, hz, n)|
            (device.buffered_us().unwrap_or(-1), device.capacity_us(), *n, *hz));
    let samples = sound.queued.len().saturating_sub(sound.at);
    trace(format_args!(
        "event=audio_queue player={player} gen={generation} pos_us={position} feeding={feeding} rate={rate} encoded_frames={frames} encoded_bytes={bytes} pcm_bytes={} pcm_capacity_bytes={} scratch_bytes={} device_us={device_us} device_limit_us={limit_us} channels={channels} sample_rate={sample_rate} end_us={} eof={} device_errors={}",
        samples * 2, sound.queued.capacity() * 2, sound.pcm_buf.capacity(),
        sound.end, sound.eof, sound.consecutive_errors,
    ));
}
