//! Pure-Rust W3C Web Audio offline DSP graph renderer.
//! Renders connected `OscillatorNode`, `AudioBufferSourceNode`, `GainNode`,
//! `BiquadFilterNode`, `DynamicsCompressorNode`, and `AnalyserNode` subgraphs
//! feeding an `OfflineAudioContext`'s `AudioDestinationNode`.
use crate::value::ObjId;
use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::FRAC_1_SQRT_2;
use std::f64::consts::PI;
use std::sync::{Arc, OnceLock};

pub(super) const MAX_RENDER_NODES: usize = 256;
pub(super) const MAX_RENDER_WORK_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const SAMPLE_TIME_EPS: f64 = 1e-9;
pub(super) const RENDER_QUANTUM_FRAMES: usize = 128;
const COMPRESSOR_PRE_DELAY_SEC: f64 = 0.006;

const WAVETABLE_SIZE: usize = 4096;
const MAX_WAVETABLE_HARMONIC: usize = WAVETABLE_SIZE / 2 - 1;
const DIRECT_FOURIER_THRESHOLD: usize = 64;

#[derive(Clone)]
pub(super) enum ParamEvent {
    SetValue {
        time: f64,
        value: f64,
    },
    LinearRamp {
        end_time: f64,
        value: f64,
    },
    ExponentialRamp {
        end_time: f64,
        value: f64,
    },
    SetTarget {
        start_time: f64,
        target: f64,
        time_constant: f64,
    },
    SetValueCurve {
        start_time: f64,
        duration: f64,
        values: Vec<f64>,
        /// Optional cancellation time from `cancelAndHoldAtTime()`, clamping
        /// evaluation at `cancel_time` while preserving original breakpoints.
        cancel_time: Option<f64>,
    },
}

impl ParamEvent {
    pub(super) fn time(&self) -> f64 {
        match *self {
            Self::SetValue { time, .. } => time,
            Self::LinearRamp { end_time, .. } | Self::ExponentialRamp { end_time, .. } => end_time,
            Self::SetTarget { start_time, .. } | Self::SetValueCurve { start_time, .. } => {
                start_time
            }
        }
    }

    pub(super) fn is_ramp(&self) -> bool {
        matches!(self, Self::LinearRamp { .. } | Self::ExponentialRamp { .. })
    }

    /// Returns `true` if `cancelScheduledValues(cancel_time)` removes this event,
    /// including any `SetValueCurve` whose closed interval `[start, eff_end]`
    /// contains `cancel_time` per W3C `#dom-audioparam-cancelscheduledvalues`.
    pub(super) fn cancelled_by(&self, cancel_time: f64) -> bool {
        if self.time() >= cancel_time {
            return true;
        }
        if let Self::SetValueCurve {
            start_time,
            duration,
            cancel_time: held_end,
            ..
        } = *self
        {
            let full_end = start_time + duration;
            let eff_end = held_end.map_or(full_end, |ct| ct.min(full_end));
            return start_time < cancel_time && eff_end >= cancel_time;
        }
        false
    }
}

/// Streaming O(frames + events) evaluator for chronologically non-decreasing
/// query times across a sorted `ParamEvent` timeline.
struct ParamEventCursor<'a> {
    events: &'a [ParamEvent],
    cursor: usize,
    prev_t: f64,
    prev_v: f64,
    active_target: Option<(f64, f64, f64, f64)>,
}

impl<'a> ParamEventCursor<'a> {
    fn new(base_value: f64, events: &'a [ParamEvent]) -> Self {
        Self {
            events,
            cursor: 0,
            prev_t: 0.0,
            prev_v: base_value,
            active_target: None,
        }
    }

    #[inline]
    fn eval_curve(values: &[f64], start_time: f64, duration: f64, time: f64) -> f64 {
        if values.len() == 1 || duration <= 0.0 {
            return values[0];
        }
        let pos = ((time - start_time) / duration).clamp(0.0, 1.0) * ((values.len() - 1) as f64);
        let idx = (pos.floor() as usize).min(values.len() - 1);
        let next = (idx + 1).min(values.len() - 1);
        let frac = pos - idx as f64;
        values[idx] + (values[next] - values[idx]) * frac
    }

    #[inline]
    fn eval_at(&mut self, t: f64) -> f64 {
        while self.cursor < self.events.len() {
            match &self.events[self.cursor] {
                ParamEvent::SetValue { time, value } => {
                    if t < *time {
                        break;
                    }
                    self.active_target = None;
                    self.prev_t = *time;
                    self.prev_v = *value;
                    self.cursor += 1;
                }
                ParamEvent::LinearRamp { end_time, value } => {
                    if let Some((t0, v0, target, tau)) = self.active_target.take()
                        && *end_time >= t0
                    {
                        self.prev_v = eval_target(t0, v0, target, tau, self.prev_t.max(t0));
                    }
                    if t < *end_time {
                        let span = *end_time - self.prev_t;
                        if span <= 0.0 {
                            return *value;
                        }
                        let frac = ((t - self.prev_t) / span).clamp(0.0, 1.0);
                        return self.prev_v + (*value - self.prev_v) * frac;
                    }
                    self.prev_t = *end_time;
                    self.prev_v = *value;
                    self.cursor += 1;
                }
                ParamEvent::ExponentialRamp { end_time, value } => {
                    if let Some((t0, v0, target, tau)) = self.active_target.take()
                        && *end_time >= t0
                    {
                        self.prev_v = eval_target(t0, v0, target, tau, self.prev_t.max(t0));
                    }
                    if t < *end_time {
                        let span = *end_time - self.prev_t;
                        if span <= 0.0 {
                            return *value;
                        }
                        let frac = ((t - self.prev_t) / span).clamp(0.0, 1.0);
                        if self.prev_v * *value > 0.0 {
                            return self.prev_v * (*value / self.prev_v).powf(frac);
                        }
                        return self.prev_v;
                    }
                    self.prev_t = *end_time;
                    self.prev_v = *value;
                    self.cursor += 1;
                }
                ParamEvent::SetTarget {
                    start_time,
                    target,
                    time_constant,
                } => {
                    if t < *start_time {
                        break;
                    }
                    let v0 = if let Some((t0, tv0, tt, tau)) = self.active_target {
                        eval_target(t0, tv0, tt, tau, *start_time)
                    } else {
                        self.prev_v
                    };
                    self.active_target = Some((*start_time, v0, *target, *time_constant));
                    self.prev_t = *start_time;
                    self.prev_v = v0;
                    self.cursor += 1;
                }
                ParamEvent::SetValueCurve {
                    start_time,
                    duration,
                    values,
                    cancel_time,
                } => {
                    if t < *start_time {
                        break;
                    }
                    self.active_target = None;
                    let full_end = *start_time + *duration;
                    let eff_end = cancel_time.map_or(full_end, |ct| ct.min(full_end));
                    if !values.is_empty() {
                        if t < eff_end {
                            return Self::eval_curve(values, *start_time, *duration, t);
                        }
                        self.prev_t = eff_end;
                        self.prev_v = Self::eval_curve(values, *start_time, *duration, eff_end);
                    }
                    self.cursor += 1;
                }
            }
        }

        if let Some((t0, v0, target, tau)) = self.active_target {
            eval_target(t0, v0, target, tau, t)
        } else {
            self.prev_v
        }
    }
}

pub(super) fn eval_param_events(base_value: f64, events: &[ParamEvent], t: f64) -> f64 {
    ParamEventCursor::new(base_value, events).eval_at(t)
}

/// Applies W3C Web Audio `AudioParam.cancelAndHoldAtTime(cancelTime)`,
/// preserving all events at or before `cancel_time` and truncating any
/// in-progress ramp, target approach, or value curve at `cancel_time`.
pub(super) fn cancel_and_hold(base_value: f64, events: &mut Vec<ParamEvent>, cancel_time: f64) {
    // Per W3C `#dom-audioparam-cancelandholdattime`, events at `t == cancel_time`
    // are kept; only events strictly after `cancel_time` are cancelled.
    let first_after = events.iter().position(|ev| ev.time() > cancel_time);

    let interrupted_ramp = first_after.and_then(|idx| match &events[idx] {
        ParamEvent::LinearRamp { .. } => Some((idx, false)),
        ParamEvent::ExponentialRamp { .. } => Some((idx, true)),
        _ => None,
    });

    // Compute the held value at `cancel_time` from all events at or before
    // `cancel_time` plus any ramp spanning across `cancel_time`.
    let eval_end = match (first_after, interrupted_ramp) {
        (Some(idx), Some(_)) => idx + 1,
        (Some(idx), None) => idx,
        (None, _) => events.len(),
    };
    let held = eval_param_events(base_value, &events[..eval_end], cancel_time);

    // Retain all events with `time <= cancel_time` and discard strictly later ones.
    let keep_len = first_after.unwrap_or(events.len());
    events.truncate(keep_len);

    // If a SetValueCurve started at or before `cancel_time` and spans past it,
    // record `cancel_time` on the curve so earlier breakpoints remain exact
    // while samples at/after `cancel_time` hold the cancelled value.
    if let Some(ParamEvent::SetValueCurve {
        start_time,
        duration,
        cancel_time: curve_cancel,
        ..
    }) = events.last_mut()
        && *start_time <= cancel_time
        && *start_time + *duration > cancel_time
    {
        *curve_cancel = Some(curve_cancel.map_or(cancel_time, |prev| prev.min(cancel_time)));
    }

    let prev_end_time = events.last().map_or(0.0, |ev| match ev {
        ParamEvent::SetValueCurve {
            start_time,
            duration,
            cancel_time: cc,
            ..
        } => {
            let full_end = *start_time + *duration;
            cc.map_or(full_end, |c| c.min(full_end))
        }
        other => other.time(),
    });
    let ramp_in_progress = interrupted_ramp.is_some()
        && (events.is_empty() || prev_end_time < cancel_time);

    if ramp_in_progress && let Some((_, is_exp)) = interrupted_ramp {
        if is_exp && held != 0.0 {
            events.push(ParamEvent::ExponentialRamp {
                end_time: cancel_time,
                value: held,
            });
        } else {
            events.push(ParamEvent::LinearRamp {
                end_time: cancel_time,
                value: held,
            });
        }
    } else if !events.last().is_some_and(|ev| {
        matches!(
            ev,
            ParamEvent::SetValue { time, .. } if *time == cancel_time
        ) || (ev.is_ramp() && ev.time() == cancel_time)
    }) {
        events.push(ParamEvent::SetValue {
            time: cancel_time,
            value: held,
        });
    }
}

#[inline]
fn eval_target(t0: f64, v0: f64, target: f64, tau: f64, t: f64) -> f64 {
    if t < t0 {
        v0
    } else if tau <= 0.0 {
        target
    } else if t == t0 {
        v0
    } else {
        target + (v0 - target) * (-(t - t0) / tau).exp()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AutomationRate {
    ARate,
    KRate,
}

impl AutomationRate {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::ARate => "a-rate",
            Self::KRate => "k-rate",
        }
    }
}

#[inline]
fn sanitize_param_value(v: f64, default_value: f64, clamp_range: Option<(f64, f64)>) -> f64 {
    let v = if v.is_nan() { default_value } else { v };
    if let Some((lo, hi)) = clamp_range {
        v.clamp(lo, hi)
    } else {
        v
    }
}

/// Rendered multi-channel buffer together with its per-128-frame-quantum active
/// channel count (W3C Web Audio node lifetime: inactive sources collapse to 1
/// silent channel so downstream `channelCountMode = 'max'` nodes do not upmix).
pub(super) struct RenderedSignal {
    channels: Vec<Vec<f32>>,
    quantum_channels: Vec<usize>,
}

pub(super) struct ParamSnapshot {
    pub(super) base_value: f64,
    pub(super) default_value: f64,
    pub(super) clamp_range: Option<(f64, f64)>,
    pub(super) automation_rate: AutomationRate,
    pub(super) events: Vec<ParamEvent>,
    pub(super) mod_inputs: Vec<ObjId>,
}

enum ParamValues {
    Constant(f64),
    KRate(Vec<f64>),
    ARate(Vec<f64>),
}

impl ParamValues {
    #[inline]
    fn at(&self, i: usize) -> f64 {
        match self {
            Self::Constant(v) => *v,
            Self::KRate(blocks) => blocks[i / RENDER_QUANTUM_FRAMES],
            Self::ARate(v) => v[i],
        }
    }

    #[inline]
    fn is_constant(&self) -> bool {
        matches!(self, Self::Constant(_))
    }

    #[inline]
    fn is_k_rate_or_constant(&self) -> bool {
        matches!(self, Self::Constant(_) | Self::KRate(_))
    }
}

impl ParamSnapshot {
    fn constant_value(&self, valid_nodes: &HashSet<ObjId>) -> Option<f64> {
        if self.mod_inputs.iter().any(|id| valid_nodes.contains(id)) {
            return None;
        }
        match self.events.as_slice() {
            [] => Some(sanitize_param_value(
                self.base_value,
                self.default_value,
                self.clamp_range,
            )),
            [ParamEvent::SetValue { time, value }] if *time <= 0.0 => Some(sanitize_param_value(
                *value,
                self.default_value,
                self.clamp_range,
            )),
            _ => None,
        }
    }

    fn buffer_bytes(&self, valid_nodes: &HashSet<ObjId>, length: usize) -> u64 {
        if self.constant_value(valid_nodes).is_some() {
            return 0;
        }
        let elems = match self.automation_rate {
            AutomationRate::KRate => length.div_ceil(RENDER_QUANTUM_FRAMES),
            AutomationRate::ARate => length,
        };
        (elems as u64).saturating_mul(8)
    }

    fn sample(
        &self,
        length: usize,
        sample_rate: f64,
        rendered: &HashMap<ObjId, RenderedSignal>,
    ) -> ParamValues {
        let has_mods = self
            .mod_inputs
            .iter()
            .any(|id| rendered.contains_key(id));
        if !has_mods {
            match self.events.as_slice() {
                [] => {
                    return ParamValues::Constant(sanitize_param_value(
                        self.base_value,
                        self.default_value,
                        self.clamp_range,
                    ));
                }
                [ParamEvent::SetValue { time, value }] if *time <= 0.0 => {
                    return ParamValues::Constant(sanitize_param_value(
                        *value,
                        self.default_value,
                        self.clamp_range,
                    ));
                }
                _ => {}
            }
        }
        let inv_sr = 1.0 / sample_rate;
        let mut cursor = ParamEventCursor::new(self.base_value, &self.events);
        if self.automation_rate == AutomationRate::KRate {
            let num_blocks = length.div_ceil(RENDER_QUANTUM_FRAMES);
            let mut blocks = Vec::with_capacity(num_blocks);
            for b in 0..num_blocks {
                let i = b * RENDER_QUANTUM_FRAMES;
                let mut v = cursor.eval_at(i as f64 * inv_sr);
                for mod_id in &self.mod_inputs {
                    if let Some(sig) = rendered.get(mod_id)
                        && !sig.channels.is_empty()
                    {
                        let active_ch = sig.quantum_channels[b].min(sig.channels.len());
                        v += sample_to_mono_speaker(&sig.channels[..active_ch], i);
                    }
                }
                blocks.push(sanitize_param_value(v, self.default_value, self.clamp_range));
            }
            return ParamValues::KRate(blocks);
        }
        let mut out = Vec::with_capacity(length);
        for i in 0..length {
            let q = i / RENDER_QUANTUM_FRAMES;
            let mut v = cursor.eval_at(i as f64 * inv_sr);
            for mod_id in &self.mod_inputs {
                if let Some(sig) = rendered.get(mod_id)
                    && !sig.channels.is_empty()
                {
                    let active_ch = sig.quantum_channels[q].min(sig.channels.len());
                    v += sample_to_mono_speaker(&sig.channels[..active_ch], i);
                }
            }
            out.push(sanitize_param_value(v, self.default_value, self.clamp_range));
        }
        ParamValues::ARate(out)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Waveform {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

#[derive(Clone, Copy)]
pub(super) enum FilterType {
    Lowpass,
    Highpass,
    Bandpass,
    Lowshelf,
    Highshelf,
    Peaking,
    Notch,
    Allpass,
}

pub(super) struct BufferSnapshot {
    pub(super) channels: Vec<Vec<f32>>,
    pub(super) sample_rate: f64,
}

pub(super) enum GraphNodeKind {
    Destination,
    Oscillator {
        waveform: Waveform,
        start_time: Option<f64>,
        stop_time: Option<f64>,
        frequency: ParamSnapshot,
        detune: ParamSnapshot,
    },
    BufferSource {
        buffer: Option<Arc<BufferSnapshot>>,
        loop_playback: bool,
        loop_start: f64,
        loop_end: f64,
        start_time: Option<f64>,
        start_offset: f64,
        start_duration: Option<f64>,
        stop_time: Option<f64>,
        playback_rate: ParamSnapshot,
        detune: ParamSnapshot,
    },
    Gain {
        gain: ParamSnapshot,
    },
    BiquadFilter {
        filter_type: FilterType,
        frequency: ParamSnapshot,
        detune: ParamSnapshot,
        q: ParamSnapshot,
        gain: ParamSnapshot,
    },
    DynamicsCompressor {
        threshold: ParamSnapshot,
        knee: ParamSnapshot,
        ratio: ParamSnapshot,
        attack: ParamSnapshot,
        release: ParamSnapshot,
    },
    Analyser,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelCountMode {
    Max,
    ClampedMax,
    Explicit,
}

impl ChannelCountMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Max => "max",
            Self::ClampedMax => "clamped-max",
            Self::Explicit => "explicit",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ChannelInterpretation {
    Speakers,
    Discrete,
}

impl ChannelInterpretation {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Speakers => "speakers",
            Self::Discrete => "discrete",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ChannelConfig {
    pub(super) count: usize,
    pub(super) mode: ChannelCountMode,
    pub(super) interpretation: ChannelInterpretation,
}

impl ChannelConfig {
    #[inline]
    fn computed_channels(self, max_input_channels: usize) -> usize {
        let base = max_input_channels.max(1);
        match self.mode {
            ChannelCountMode::Max => base,
            ChannelCountMode::ClampedMax => base.min(self.count.max(1)),
            ChannelCountMode::Explicit => self.count.max(1),
        }
    }
}

pub(super) struct GraphNode {
    pub(super) inputs: Vec<ObjId>,
    pub(super) channel_config: ChannelConfig,
    pub(super) kind: GraphNodeKind,
}

impl GraphNode {
    fn all_deps(&self) -> Vec<ObjId> {
        let mut deps = self.inputs.clone();
        match &self.kind {
            GraphNodeKind::Oscillator {
                frequency, detune, ..
            } => {
                deps.extend_from_slice(&frequency.mod_inputs);
                deps.extend_from_slice(&detune.mod_inputs);
            }
            GraphNodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => {
                deps.extend_from_slice(&playback_rate.mod_inputs);
                deps.extend_from_slice(&detune.mod_inputs);
            }
            GraphNodeKind::Gain { gain } => {
                deps.extend_from_slice(&gain.mod_inputs);
            }
            GraphNodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
                ..
            } => {
                deps.extend_from_slice(&frequency.mod_inputs);
                deps.extend_from_slice(&detune.mod_inputs);
                deps.extend_from_slice(&q.mod_inputs);
                deps.extend_from_slice(&gain.mod_inputs);
            }
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => {
                deps.extend_from_slice(&threshold.mod_inputs);
                deps.extend_from_slice(&knee.mod_inputs);
                deps.extend_from_slice(&ratio.mod_inputs);
                deps.extend_from_slice(&attack.mod_inputs);
                deps.extend_from_slice(&release.mod_inputs);
            }
            GraphNodeKind::Destination | GraphNodeKind::Analyser => {}
        }
        deps
    }

    fn param_buffer_bytes(&self, valid_nodes: &HashSet<ObjId>, length: usize) -> u64 {
        let sum = |ps: &[&ParamSnapshot]| -> u64 {
            ps.iter().fold(0u64, |acc, p| {
                acc.saturating_add(p.buffer_bytes(valid_nodes, length))
            })
        };
        match &self.kind {
            GraphNodeKind::Oscillator {
                frequency, detune, ..
            } => sum(&[frequency, detune]),
            GraphNodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => sum(&[playback_rate, detune]),
            GraphNodeKind::Gain { gain } => sum(&[gain]),
            GraphNodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
                ..
            } => sum(&[frequency, detune, q, gain]),
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => sum(&[threshold, knee, ratio, attack, release]),
            GraphNodeKind::Destination | GraphNodeKind::Analyser => 0,
        }
    }
}

pub(super) struct RenderOutput {
    pub(super) channels: Vec<Vec<f32>>,
    pub(super) compressor_reductions: Vec<(ObjId, f64)>,
    pub(super) ended_sources: Vec<(f64, ObjId)>,
    pub(super) evaluated_nodes: HashSet<ObjId>,
}

/// First integer sample index `i` in `0..=length` whose sample time `i / sample_rate`
/// is at or after `time_sec` (tolerating `SAMPLE_TIME_EPS` frames of float rounding).
#[inline]
pub(super) fn ceil_frame_index(time_sec: f64, sample_rate: f64, length: usize) -> usize {
    let frame = time_sec.max(0.0) * sample_rate;
    if frame <= SAMPLE_TIME_EPS {
        0
    } else {
        (frame - SAMPLE_TIME_EPS).ceil().min(length as f64) as usize
    }
}

/// Simulates a started `AudioBufferSourceNode` without allocating output samples
/// to determine whether (and at what context time) it finishes within `length` frames,
/// honoring full `playbackRate` / `detune` k-rate automation timelines, loop bounds,
/// fractional `start()`/`stop()` times, and buffer content `duration`.
#[allow(clippy::too_many_arguments)]
pub(super) fn detect_buffer_source_ended(
    src_len: Option<(usize, f64)>,
    loop_playback: bool,
    loop_start: f64,
    loop_end: f64,
    start_time: f64,
    start_offset: f64,
    start_duration: Option<f64>,
    stop_time: Option<f64>,
    playback_rate: &ParamSnapshot,
    detune: &ParamSnapshot,
    length: usize,
    sample_rate: f64,
    rendered: &HashMap<ObjId, RenderedSignal>,
) -> Option<f64> {
    let render_dur = length as f64 / sample_rate.max(1.0);
    let start_sec = start_time.max(0.0);
    let start_frame = start_sec * sample_rate;
    let Some((src_len, buf_sr)) = src_len else {
        return if start_frame <= length as f64 + SAMPLE_TIME_EPS {
            Some(start_sec.min(render_dur))
        } else {
            None
        };
    };
    if src_len == 0 {
        return if start_frame <= length as f64 + SAMPLE_TIME_EPS {
            Some(start_sec.min(render_dur))
        } else {
            None
        };
    }

    let start_idx = ceil_frame_index(start_sec, sample_rate, length);
    let end_idx = stop_time.map_or(length, |t1| ceil_frame_index(t1, sample_rate, length));
    let stop_before_or_at_start =
        stop_time.is_some_and(|t1| t1.max(0.0) * sample_rate <= start_frame + SAMPLE_TIME_EPS);
    let max_content_samples = start_duration.map(|dur| dur.max(0.0) * buf_sr);
    let zero_duration = max_content_samples.is_some_and(|limit| limit <= 0.0);

    if stop_before_or_at_start {
        return stop_time.and_then(|t1| {
            let s = t1.max(0.0);
            (s * sample_rate <= length as f64 + SAMPLE_TIME_EPS).then(|| s.min(render_dur))
        });
    }
    if zero_duration {
        return (start_frame <= length as f64 + SAMPLE_TIME_EPS)
            .then(|| start_sec.min(render_dur));
    }

    let (loop_lo, loop_hi) = compute_loop_bounds(loop_playback, loop_start, loop_end, buf_sr, src_len);
    let loop_active = loop_playback && loop_hi > loop_lo;
    let loop_span = loop_hi - loop_lo;
    let rate_vals = playback_rate.sample(length, sample_rate, rendered);
    let detune_vals = detune.sample(length, sample_rate, rendered);
    let rate_scale = buf_sr / sample_rate;

    if start_idx >= end_idx {
        if let Some(t1) = stop_time
            && t1.max(0.0) * sample_rate <= length as f64 + SAMPLE_TIME_EPS
        {
            return Some(t1.max(0.0).min(render_dur));
        }
        if start_frame <= length as f64 + SAMPLE_TIME_EPS {
            let q = (start_frame.floor() as usize).min(length.saturating_sub(1));
            let step = if length > 0 {
                rate_vals.at(q) * 2.0_f64.powf(detune_vals.at(q) / 1200.0) * rate_scale
            } else {
                playback_rate.base_value * 2.0_f64.powf(detune.base_value / 1200.0) * rate_scale
            };
            let pos0 = (start_offset.max(0.0) * buf_sr).min(src_len as f64);
            let step_dir = if step.is_finite() { step } else { 0.0 };
            if !loop_active && is_non_loop_exhausted(pos0, step_dir, src_len as f64) {
                return Some(start_sec.min(render_dur));
            }
            if let Some(limit) = max_content_samples {
                let rem_frames = (length as f64 - start_frame).max(0.0);
                if step.is_finite() && rem_frames * step.abs() + 1e-9 >= limit {
                    return Some(render_dur);
                }
            }
        }
        return None;
    }

    let q_init = (start_frame.floor() as usize).min(length.saturating_sub(1));
    let init_rate = rate_vals.at(q_init) * 2.0_f64.powf(detune_vals.at(q_init) / 1200.0);
    let init_dir = if init_rate.is_finite() {
        init_rate
    } else {
        0.0
    };
    let mut pos = start_offset.max(0.0) * buf_sr;
    if loop_active {
        pos = clamp_initial_loop_pos(pos, init_rate, loop_lo, loop_hi, src_len as f64);
    } else {
        pos = pos.min(src_len as f64);
    }
    let mut consumed_samples = 0.0_f64;
    let mut entered_loop = loop_active && pos >= loop_lo && pos < loop_hi;
    if !loop_active && is_non_loop_exhausted(pos, init_dir, src_len as f64) {
        return Some(start_sec.min(render_dur));
    }

    let frac_frames = (start_idx as f64 - start_frame).max(0.0);
    if frac_frames > 0.0 {
        let q_sample = (start_frame.floor() as usize).min(length.saturating_sub(1));
        let step_init =
            rate_vals.at(q_sample) * 2.0_f64.powf(detune_vals.at(q_sample) / 1200.0) * rate_scale;
        if step_init.is_finite() {
            if loop_active {
                wrap_loop_pos(
                    &mut pos,
                    &mut entered_loop,
                    step_init,
                    loop_lo,
                    loop_hi,
                    loop_span,
                    src_len as f64,
                );
            }
            pos += frac_frames * step_init;
            consumed_samples += (frac_frames * step_init).abs();
        }
    }

    let mut last_step = init_dir;
    for sample_i in start_idx..end_idx {
        if max_content_samples.is_some_and(|limit| consumed_samples + 1e-9 >= limit) {
            return Some((sample_i as f64 / sample_rate).min(render_dur));
        }
        let step =
            rate_vals.at(sample_i) * 2.0_f64.powf(detune_vals.at(sample_i) / 1200.0) * rate_scale;
        let step_dir = if step.is_finite() { step } else { 0.0 };
        last_step = step_dir;
        if loop_active {
            wrap_loop_pos(
                &mut pos,
                &mut entered_loop,
                step_dir,
                loop_lo,
                loop_hi,
                loop_span,
                src_len as f64,
            );
        } else if is_non_loop_exhausted(pos, step_dir, src_len as f64) {
            return Some((sample_i as f64 / sample_rate).min(render_dur));
        }
        if step.is_finite() {
            pos += step;
            consumed_samples += step.abs();
        }
    }

    let natural_end = max_content_samples.is_some_and(|limit| consumed_samples + 1e-9 >= limit)
        || (!loop_active && is_non_loop_exhausted(pos, last_step, src_len as f64));
    if natural_end {
        return Some((end_idx as f64 / sample_rate).min(render_dur));
    }
    if let Some(t1) = stop_time
        && t1.max(0.0) * sample_rate <= length as f64 + SAMPLE_TIME_EPS
    {
        return Some(t1.max(0.0).min(render_dur));
    }
    None
}

/// Computes W3C Web Audio `AudioBufferSourceNode` loop bounds `(loop_lo, loop_hi)`
/// in source-buffer samples per `#playback-AudioBufferSourceNode`:
/// custom bounds apply only when `loopStart >= 0`, `loopEnd > 0`, and
/// `loopStart < loopEnd`; otherwise both bounds revert to the full buffer.
#[inline]
fn compute_loop_bounds(
    loop_playback: bool,
    loop_start: f64,
    loop_end: f64,
    buf_sample_rate: f64,
    src_len: usize,
) -> (f64, f64) {
    let dur = src_len as f64;
    if !loop_playback || src_len == 0 {
        return (0.0, dur);
    }
    if loop_start >= 0.0 && loop_end > 0.0 && loop_start < loop_end {
        let ls = (loop_start * buf_sample_rate).clamp(0.0, dur);
        let le = (loop_end * buf_sample_rate).clamp(0.0, dur);
        if le > ls {
            return (ls, le);
        }
    }
    (0.0, dur)
}

/// Direction-aware exhaustion check for a non-looping `AudioBufferSourceNode`
/// per W3C Web Audio `#playback-AudioBufferSourceNode`:
/// - forward/zero rate (`step >= 0`): exhausted outside `[0, src_len)`;
/// - reverse rate (`step < 0`): exhausted only below `0`, allowing reverse
///   playback starting at `pos == src_len` (`buffer.duration`) to emit the
///   boundary sample and advance backward into the buffer.
#[inline]
fn is_non_loop_exhausted(pos: f64, step: f64, src_len: f64) -> bool {
    if step < 0.0 {
        pos < 0.0
    } else {
        pos < 0.0 || pos >= src_len
    }
}

/// Clamps the initial `AudioBufferSourceNode.start()` buffer position per
/// W3C Web Audio 1.0 `#dom-audiobuffersourcenode-start` before ordinary loop
/// wrapping:
/// - for non-negative initial rate, offsets `>= loop_hi` clamp to `loop_hi`
///   (wrapping immediately to `loop_lo`);
/// - for negative initial rate, offsets `< loop_lo` clamp to `loop_lo`, while
///   offsets in `[loop_hi, src_len)` are preserved to play backward into the loop.
#[inline]
fn clamp_initial_loop_pos(
    pos: f64,
    init_rate: f64,
    loop_lo: f64,
    loop_hi: f64,
    src_len: f64,
) -> f64 {
    if init_rate < 0.0 {
        if pos < loop_lo {
            loop_lo
        } else if pos >= src_len {
            loop_hi
        } else {
            pos
        }
    } else if pos >= loop_hi {
        loop_hi
    } else {
        pos
    }
}

#[inline]
fn wrap_into_loop(offset: f64, loop_lo: f64, loop_hi: f64, loop_span: f64) -> f64 {
    let wrapped = loop_lo + offset.rem_euclid(loop_span);
    if wrapped >= loop_hi { loop_lo } else { wrapped }
}

/// Linearly interpolates raw buffer samples at fractional index `p` in `[0, len)`.
#[inline]
fn sample_linear_raw(ch: &[f32], p: f64) -> f32 {
    let len = ch.len();
    if len == 0 || p < 0.0 || p >= len as f64 {
        return 0.0;
    }
    let i0 = p.floor() as usize;
    let frac = (p - i0 as f64) as f32;
    let s0 = ch[i0];
    if frac == 0.0 {
        return s0;
    }
    let s1 = if i0 + 1 < len { ch[i0 + 1] } else { 0.0 };
    s0 + (s1 - s0) * frac
}

/// Tracks entry into `[loop_lo, loop_hi)` and wraps forward and reverse playheads
/// per W3C Web Audio 1.0 `#playback-AudioBufferSourceNode` without prematurely
/// wrapping pre-entry reverse positions in `[loop_hi, src_len)`.
#[inline]
fn wrap_loop_pos(
    pos: &mut f64,
    entered_loop: &mut bool,
    step: f64,
    loop_lo: f64,
    loop_hi: f64,
    loop_span: f64,
    src_len: f64,
) {
    if *entered_loop {
        if *pos >= loop_hi || *pos < loop_lo {
            *pos = wrap_into_loop(*pos - loop_lo, loop_lo, loop_hi, loop_span);
        }
    } else if *pos >= loop_lo && *pos < loop_hi {
        *entered_loop = true;
    } else if step < 0.0 {
        if *pos < loop_lo || *pos >= src_len {
            *pos = wrap_into_loop(*pos - loop_lo, loop_lo, loop_hi, loop_span);
            *entered_loop = true;
        }
    } else if *pos >= loop_hi {
        *pos = wrap_into_loop(*pos - loop_lo, loop_lo, loop_hi, loop_span);
        *entered_loop = true;
    } else if *pos < 0.0 {
        *pos = wrap_into_loop(loop_span + *pos, loop_lo, loop_hi, loop_span);
        *entered_loop = true;
    }
}

/// Largest harmonic integer `k >= 0` strictly below Nyquist (`k * |f| < sample_rate / 2`).
#[inline]
fn max_bandlimited_harmonic(abs_freq: f64, sample_rate: f64) -> usize {
    if !abs_freq.is_finite() || abs_freq < 0.0 || sample_rate <= 0.0 {
        return 0;
    }
    let nyquist = 0.5 * sample_rate;
    if abs_freq >= nyquist {
        return 0;
    }
    if abs_freq == 0.0 {
        return MAX_WAVETABLE_HARMONIC;
    }
    let ratio = nyquist / abs_freq;
    if ratio > (MAX_WAVETABLE_HARMONIC + 1) as f64 {
        return MAX_WAVETABLE_HARMONIC;
    }
    let mut k = ratio.floor() as usize;
    while k > 0 && (k as f64) * abs_freq >= nyquist * (1.0 - 1e-12) {
        k -= 1;
    }
    k.min(MAX_WAVETABLE_HARMONIC)
}

/// Quantizes `max_k` downward to 4 steps per octave for sweeping oscillators so
/// wavetables never include harmonics at/above Nyquist while bounding table count.
#[inline]
fn quantize_harmonic_limit(max_k: usize) -> usize {
    let clamped = max_k.min(MAX_WAVETABLE_HARMONIC);
    if clamped <= DIRECT_FOURIER_THRESHOLD {
        return clamped;
    }
    let top_bit = usize::BITS - 1 - clamped.leading_zeros();
    let step = 1usize << top_bit.saturating_sub(2);
    (clamped / step) * step
}

/// Evaluates the exact W3C Web Audio band-limited Fourier series for `max_k <= 64`
/// using Chebyshev trig recurrence (zero DC component, zero aliasing) and scales
/// by the waveform's fixed W3C §1.24 normalization factor.
fn eval_bandlimited_direct(waveform: Waveform, phase: f64, max_k: usize) -> f64 {
    if max_k == 0 {
        return 0.0;
    }
    let theta = 2.0 * PI * phase;
    let (s1, c1) = theta.sin_cos();
    let raw = match waveform {
        Waveform::Sine => return s1,
        Waveform::Square => {
            let two_cos2 = 2.0 * (2.0 * c1 * c1 - 1.0);
            let mut s_prev = -s1;
            let mut s_curr = s1;
            let mut sum = s_curr;
            let mut k = 3usize;
            while k <= max_k {
                let s_next = two_cos2 * s_curr - s_prev;
                sum += s_next / (k as f64);
                s_prev = s_curr;
                s_curr = s_next;
                k += 2;
            }
            (4.0 / PI) * sum
        }
        Waveform::Sawtooth => {
            let two_cos = 2.0 * c1;
            let mut s_prev = 0.0_f64;
            let mut s_curr = s1;
            let mut sum = s_curr;
            let mut sign = -1.0_f64;
            for k in 2..=max_k {
                let s_next = two_cos * s_curr - s_prev;
                sum += sign * s_next / (k as f64);
                sign = -sign;
                s_prev = s_curr;
                s_curr = s_next;
            }
            (2.0 / PI) * sum
        }
        Waveform::Triangle => {
            let two_cos2 = 2.0 * (2.0 * c1 * c1 - 1.0);
            let mut s_prev = -s1;
            let mut s_curr = s1;
            let mut sum = s_curr;
            let mut sign = -1.0_f64;
            let mut k = 3usize;
            while k <= max_k {
                let s_next = two_cos2 * s_curr - s_prev;
                sum += sign * s_next / ((k * k) as f64);
                sign = -sign;
                s_prev = s_curr;
                s_curr = s_next;
                k += 2;
            }
            (8.0 / (PI * PI)) * sum
        }
    };
    raw * builtin_waveform_norm(waveform)
}

/// In-place radix-2 Cooley-Tukey forward DFT: `F[n] = sum_m c[m] e^{-i 2 pi m n / N}`.
fn fft_forward(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -2.0 * PI / (len as f64);
        let (w_sin, w_cos) = angle.sin_cos();
        let mut start = 0usize;
        while start < n {
            let mut wr = 1.0_f64;
            let mut wi = 0.0_f64;
            for k in 0..half {
                let u = start + k;
                let v = u + half;
                let tr = wr * re[v] - wi * im[v];
                let ti = wr * im[v] + wi * re[v];
                re[v] = re[u] - tr;
                im[v] = im[u] - ti;
                re[u] += tr;
                im[u] += ti;
                let next_wr = wr * w_cos - wi * w_sin;
                wi = wr * w_sin + wi * w_cos;
                wr = next_wr;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// Builds the unnormalized 4096-sample zero-DC band-limited wavetable for
/// `sum_{k=1..=limit} b_k sin(2 pi k phase)`.
/// With `c[k] = i * b_k`, `Re(sum c[k] e^{-i 2 pi k n / N}) = sum b_k sin(2 pi k n / N)`.
fn build_bandlimited_table_raw(waveform: Waveform, max_k: usize) -> Vec<f64> {
    let limit = max_k.min(MAX_WAVETABLE_HARMONIC);
    let mut re = vec![0.0_f64; WAVETABLE_SIZE];
    let mut im = vec![0.0_f64; WAVETABLE_SIZE];
    match waveform {
        Waveform::Sine => {
            if limit >= 1 {
                im[1] = 1.0;
            }
        }
        Waveform::Square => {
            let scale = 4.0 / PI;
            let mut k = 1usize;
            while k <= limit {
                im[k] = scale / (k as f64);
                k += 2;
            }
        }
        Waveform::Sawtooth => {
            let scale = 2.0 / PI;
            for k in 1..=limit {
                let sign = if k % 2 == 1 { 1.0 } else { -1.0 };
                im[k] = sign * scale / (k as f64);
            }
        }
        Waveform::Triangle => {
            let scale = 8.0 / (PI * PI);
            let mut k = 1usize;
            let mut sign = 1.0_f64;
            while k <= limit {
                im[k] = sign * scale / ((k * k) as f64);
                sign = -sign;
                k += 2;
            }
        }
    }
    fft_forward(&mut re, &mut im);
    re
}

/// Fixed W3C Web Audio §1.24 waveform normalization factor (`1 / max |x[n]|`
/// over the full-bandwidth 4096-point built-in `PeriodicWave`), applied
/// consistently to both wavetable and direct-Fourier synthesis.
fn builtin_waveform_norm(waveform: Waveform) -> f64 {
    static NORMS: OnceLock<[f64; 4]> = OnceLock::new();
    let norms = NORMS.get_or_init(|| {
        let compute = |w: Waveform| -> f64 {
            let full = build_bandlimited_table_raw(w, MAX_WAVETABLE_HARMONIC);
            let max_abs = full.iter().fold(0.0_f64, |m, &v| m.max(v.abs()));
            if max_abs > 0.0 { 1.0 / max_abs } else { 1.0 }
        };
        [
            1.0,
            compute(Waveform::Square),
            compute(Waveform::Sawtooth),
            compute(Waveform::Triangle),
        ]
    });
    match waveform {
        Waveform::Sine => norms[0],
        Waveform::Square => norms[1],
        Waveform::Sawtooth => norms[2],
        Waveform::Triangle => norms[3],
    }
}

fn build_bandlimited_table(waveform: Waveform, max_k: usize) -> Vec<f64> {
    let mut table = build_bandlimited_table_raw(waveform, max_k);
    let norm = builtin_waveform_norm(waveform);
    if norm != 1.0 {
        for v in &mut table {
            *v *= norm;
        }
    }
    table
}

#[inline]
fn sample_wavetable(table: &[f64], phase: f64) -> f64 {
    let pos = phase * (WAVETABLE_SIZE as f64);
    let base = pos.floor();
    let idx0 = (base as usize) & (WAVETABLE_SIZE - 1);
    let idx1 = (idx0 + 1) & (WAVETABLE_SIZE - 1);
    let frac = pos - base;
    table[idx0] + (table[idx1] - table[idx0]) * frac
}

#[inline]
fn sample_to_mono_speaker(buf: &[Vec<f32>], i: usize) -> f64 {
    match buf.len() {
        0 => 0.0,
        1 => f64::from(buf[0][i]),
        2 => 0.5 * (f64::from(buf[0][i]) + f64::from(buf[1][i])),
        4 => {
            0.25 * (f64::from(buf[0][i])
                + f64::from(buf[1][i])
                + f64::from(buf[2][i])
                + f64::from(buf[3][i]))
        }
        6 => {
            f64::from(FRAC_1_SQRT_2) * (f64::from(buf[0][i]) + f64::from(buf[1][i]))
                + f64::from(buf[2][i])
                + 0.5 * (f64::from(buf[4][i]) + f64::from(buf[5][i]))
        }
        _ => f64::from(buf[0][i]),
    }
}

/// W3C Web Audio §1.27 channel up-mixing and down-mixing for a single render
/// quantum `[start, end)` using the active channel counts `src_ch` and `dst_ch`.
fn mix_quantum_into(
    dst: &mut [Vec<f32>],
    dst_ch: usize,
    src: &[Vec<f32>],
    src_ch: usize,
    start: usize,
    end: usize,
    interpretation: ChannelInterpretation,
) {
    let dst_limit = dst_ch.min(dst.len());
    let dst = &mut dst[..dst_limit];
    let src = &src[..src_ch.min(src.len())];
    if src.is_empty() || dst.is_empty() || start >= end {
        return;
    }
    if interpretation == ChannelInterpretation::Discrete || src.len() == dst.len() {
        let count = src.len().min(dst.len());
        for c in 0..count {
            let dst_ch = &mut dst[c];
            let src_ch = &src[c];
            for i in start..end {
                dst_ch[i] += src_ch[i];
            }
        }
        return;
    }
    match (src.len(), dst.len()) {
        // Up-mixing (speaker)
        (1, 2) => {
            let m = &src[0];
            let (l, rest) = dst.split_at_mut(1);
            let r = &mut rest[0];
            for i in start..end {
                l[0][i] += m[i];
                r[i] += m[i];
            }
        }
        (1, 4) => {
            let m = &src[0];
            for i in start..end {
                dst[0][i] += m[i];
                dst[1][i] += m[i];
            }
        }
        (1, 6) => {
            let m = &src[0];
            let c = &mut dst[2];
            for i in start..end {
                c[i] += m[i];
            }
        }
        (2, 4) | (2, 6) => {
            for i in start..end {
                dst[0][i] += src[0][i];
                dst[1][i] += src[1][i];
            }
        }
        (4, 6) => {
            for i in start..end {
                dst[0][i] += src[0][i];
                dst[1][i] += src[1][i];
                dst[4][i] += src[2][i];
                dst[5][i] += src[3][i];
            }
        }
        // Down-mixing (speaker)
        (2, 1) => {
            let mono = &mut dst[0];
            for i in start..end {
                mono[i] += 0.5 * (src[0][i] + src[1][i]);
            }
        }
        (4, 1) => {
            let mono = &mut dst[0];
            for i in start..end {
                mono[i] += 0.25 * (src[0][i] + src[1][i] + src[2][i] + src[3][i]);
            }
        }
        (6, 1) => {
            // 5.1 -> mono: SQRT(0.5)*(L + R) + C + 0.5*(SL + SR), excluding LFE (ch 3).
            let mono = &mut dst[0];
            for i in start..end {
                mono[i] += FRAC_1_SQRT_2 * (src[0][i] + src[1][i])
                    + src[2][i]
                    + 0.5 * (src[4][i] + src[5][i]);
            }
        }
        (4, 2) => {
            for i in start..end {
                dst[0][i] += 0.5 * (src[0][i] + src[2][i]);
                dst[1][i] += 0.5 * (src[1][i] + src[3][i]);
            }
        }
        (6, 2) => {
            // 5.1 -> stereo: L + SQRT(0.5)*(C + SL), R + SQRT(0.5)*(C + SR), excluding LFE (ch 3).
            for i in start..end {
                dst[0][i] += src[0][i] + FRAC_1_SQRT_2 * (src[2][i] + src[4][i]);
                dst[1][i] += src[1][i] + FRAC_1_SQRT_2 * (src[2][i] + src[5][i]);
            }
        }
        (6, 4) => {
            // 5.1 -> quad: L + SQRT(0.5)*C, R + SQRT(0.5)*C, SL, SR, excluding LFE (ch 3).
            for i in start..end {
                dst[0][i] += src[0][i] + FRAC_1_SQRT_2 * src[2][i];
                dst[1][i] += src[1][i] + FRAC_1_SQRT_2 * src[2][i];
                dst[2][i] += src[4][i];
                dst[3][i] += src[5][i];
            }
        }
        // Discrete channel fallback for non-standard layouts (copy up to min(src, dst), drop extras).
        (s, d) => {
            let count = s.min(d);
            for c in 0..count {
                for i in start..end {
                    dst[c][i] += src[c][i];
                }
            }
        }
    }
}

/// Static W3C Web Audio compression curve gain in dB (`output_db - level_db <= 0`).
///
/// Per W3C Web Audio 1.0 `#compression-curve`:
/// - `level_db <= th`: identity mapping (`0 dB` gain change).
/// - `th < level_db < th + knee_w`: smooth quadratic soft-knee transition from
///   slope `1` at `th` to slope `1 / ratio_v` at `th + knee_w`.
/// - `level_db >= th + knee_w`: linear compression with slope `1 / ratio_v`
///   joining the knee continuously in value and derivative.
#[inline]
fn compressor_curve_gain_db(level_db: f64, th: f64, knee_w: f64, ratio_v: f64) -> f64 {
    if level_db <= th {
        0.0
    } else if knee_w > 0.0 && level_db < th + knee_w {
        let d = level_db - th;
        (1.0 / ratio_v - 1.0) * d * d / (2.0 * knee_w)
    } else {
        (1.0 / ratio_v - 1.0) * (level_db - th - knee_w * 0.5)
    }
}

fn biquad_coeffs(
    filter_type: FilterType,
    freq: f64,
    q: f64,
    gain_db: f64,
    sample_rate: f64,
) -> (f64, f64, f64, f64, f64) {
    let nyquist = sample_rate * 0.5;
    let f = if freq.is_nan() {
        0.0
    } else {
        freq.clamp(0.0, nyquist)
    };
    let w0 = 2.0 * PI * f / sample_rate;
    let cos_w = w0.cos();
    let sin_w = w0.sin();
    let a_lin = 10.0_f64.powf(gain_db / 40.0);

    let (b0, b1, b2, a0, a1, a2) = match filter_type {
        FilterType::Lowpass => {
            if f <= 0.0 {
                return (0.0, 0.0, 0.0, 0.0, 0.0);
            }
            if f >= nyquist {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            if q < 0.0 {
                // Multiply numerator and denominator by `2 * g` (`g = 10^(q/20) in [0, 1)`)
                // so large negative `q` (where `g -> 0`) smoothly reaches `(0, 0, 0, 0, -1)`
                // without `alpha = sin_w / (2 * g)` overflowing to `Inf` / `NaN`.
                let g = 10.0_f64.powf(q / 20.0);
                (
                    g * (1.0 - cos_w),
                    2.0 * g * (1.0 - cos_w),
                    g * (1.0 - cos_w),
                    2.0 * g + sin_w,
                    -4.0 * g * cos_w,
                    2.0 * g - sin_w,
                )
            } else {
                let alpha = 0.5 * sin_w * 10.0_f64.powf(-q / 20.0);
                (
                    (1.0 - cos_w) * 0.5,
                    1.0 - cos_w,
                    (1.0 - cos_w) * 0.5,
                    1.0 + alpha,
                    -2.0 * cos_w,
                    1.0 - alpha,
                )
            }
        }
        FilterType::Highpass => {
            if f <= 0.0 {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            if f >= nyquist {
                return (0.0, 0.0, 0.0, 0.0, 0.0);
            }
            if q < 0.0 {
                let g = 10.0_f64.powf(q / 20.0);
                (
                    g * (1.0 + cos_w),
                    -2.0 * g * (1.0 + cos_w),
                    g * (1.0 + cos_w),
                    2.0 * g + sin_w,
                    -4.0 * g * cos_w,
                    2.0 * g - sin_w,
                )
            } else {
                let alpha = 0.5 * sin_w * 10.0_f64.powf(-q / 20.0);
                (
                    (1.0 + cos_w) * 0.5,
                    -(1.0 + cos_w),
                    (1.0 + cos_w) * 0.5,
                    1.0 + alpha,
                    -2.0 * cos_w,
                    1.0 - alpha,
                )
            }
        }
        FilterType::Bandpass => {
            if f <= 0.0 || f >= nyquist {
                return (0.0, 0.0, 0.0, 0.0, 0.0);
            }
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w, 1.0 - alpha)
        }
        FilterType::Lowshelf => {
            if f <= 0.0 {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            if f >= nyquist {
                return (a_lin * a_lin, 0.0, 0.0, 0.0, 0.0);
            }
            let alpha = sin_w * 0.5 * 2.0_f64.sqrt();
            let two_sqrt_a_alpha = 2.0 * a_lin.sqrt() * alpha;
            (
                a_lin * ((a_lin + 1.0) - (a_lin - 1.0) * cos_w + two_sqrt_a_alpha),
                2.0 * a_lin * ((a_lin - 1.0) - (a_lin + 1.0) * cos_w),
                a_lin * ((a_lin + 1.0) - (a_lin - 1.0) * cos_w - two_sqrt_a_alpha),
                (a_lin + 1.0) + (a_lin - 1.0) * cos_w + two_sqrt_a_alpha,
                -2.0 * ((a_lin - 1.0) + (a_lin + 1.0) * cos_w),
                (a_lin + 1.0) + (a_lin - 1.0) * cos_w - two_sqrt_a_alpha,
            )
        }
        FilterType::Highshelf => {
            if f <= 0.0 {
                return (a_lin * a_lin, 0.0, 0.0, 0.0, 0.0);
            }
            if f >= nyquist {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            let alpha = sin_w * 0.5 * 2.0_f64.sqrt();
            let two_sqrt_a_alpha = 2.0 * a_lin.sqrt() * alpha;
            (
                a_lin * ((a_lin + 1.0) + (a_lin - 1.0) * cos_w + two_sqrt_a_alpha),
                -2.0 * a_lin * ((a_lin - 1.0) + (a_lin + 1.0) * cos_w),
                a_lin * ((a_lin + 1.0) + (a_lin - 1.0) * cos_w - two_sqrt_a_alpha),
                (a_lin + 1.0) - (a_lin - 1.0) * cos_w + two_sqrt_a_alpha,
                2.0 * ((a_lin - 1.0) - (a_lin + 1.0) * cos_w),
                (a_lin + 1.0) - (a_lin - 1.0) * cos_w - two_sqrt_a_alpha,
            )
        }
        FilterType::Peaking => {
            if f <= 0.0 || f >= nyquist {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (
                a_lin + alpha * a_lin * a_lin,
                -2.0 * cos_w * a_lin,
                a_lin - alpha * a_lin * a_lin,
                a_lin + alpha,
                -2.0 * cos_w * a_lin,
                a_lin - alpha,
            )
        }
        FilterType::Notch => {
            if f <= 0.0 || f >= nyquist {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (
                1.0,
                -2.0 * cos_w,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            )
        }
        FilterType::Allpass => {
            if f <= 0.0 || f >= nyquist {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (
                1.0 - alpha,
                -2.0 * cos_w,
                1.0 + alpha,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            )
        }
    };
    if !a0.is_finite() || a0 == 0.0 {
        return (1.0, 0.0, 0.0, 0.0, 0.0);
    }
    let out = (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0);
    if out.0.is_finite()
        && out.1.is_finite()
        && out.2.is_finite()
        && out.3.is_finite()
        && out.4.is_finite()
    {
        out
    } else {
        (1.0, 0.0, 0.0, 0.0, 0.0)
    }
}

/// Identifies the exact subset of nodes participating in cycles (SCCs of size > 1
/// or self-loops) via iterative Tarjan's algorithm so downstream non-cyclic nodes
/// continue rendering their remaining non-cyclic inputs cleanly.
fn find_cyclic_nodes(nodes: &HashMap<ObjId, GraphNode>) -> HashSet<ObjId> {
    let mut adj: HashMap<ObjId, Vec<ObjId>> = HashMap::with_capacity(nodes.len());
    let mut cyclic = HashSet::new();
    for (&id, node) in nodes {
        let mut deps = Vec::new();
        let mut seen = HashSet::new();
        for dep in node.all_deps() {
            if dep == id {
                cyclic.insert(id);
            }
            if nodes.contains_key(&dep) && seen.insert(dep) {
                deps.push(dep);
            }
        }
        adj.insert(id, deps);
    }

    let mut next_index = 0u32;
    let mut index: HashMap<ObjId, u32> = HashMap::with_capacity(nodes.len());
    let mut lowlink: HashMap<ObjId, u32> = HashMap::with_capacity(nodes.len());
    let mut on_stack: HashSet<ObjId> = HashSet::with_capacity(nodes.len());
    let mut tarjan_stack: Vec<ObjId> = Vec::with_capacity(nodes.len());

    for &start in nodes.keys() {
        if index.contains_key(&start) {
            continue;
        }
        let mut call_stack: Vec<(ObjId, usize)> = vec![(start, 0)];
        index.insert(start, next_index);
        lowlink.insert(start, next_index);
        next_index += 1;
        tarjan_stack.push(start);
        on_stack.insert(start);

        while let Some((v, edge_idx)) = call_stack.last_mut() {
            let v_id = *v;
            let neighbors = &adj[&v_id];
            if *edge_idx < neighbors.len() {
                let w = neighbors[*edge_idx];
                *edge_idx += 1;
                if !index.contains_key(&w) {
                    index.insert(w, next_index);
                    lowlink.insert(w, next_index);
                    next_index += 1;
                    tarjan_stack.push(w);
                    on_stack.insert(w);
                    call_stack.push((w, 0));
                } else if on_stack.contains(&w) {
                    let lw = lowlink[&v_id].min(index[&w]);
                    lowlink.insert(v_id, lw);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    let lp = lowlink[&parent].min(lowlink[&v_id]);
                    lowlink.insert(parent, lp);
                }
                if lowlink[&v_id] == index[&v_id] {
                    let mut comp = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack.remove(&w);
                        comp.push(w);
                        if w == v_id {
                            break;
                        }
                    }
                    if comp.len() > 1 {
                        cyclic.extend(comp);
                    }
                }
            }
        }
    }
    cyclic
}

pub(super) fn render_graph(
    nodes: &HashMap<ObjId, GraphNode>,
    destination: ObjId,
    ctx_channels: usize,
    length: usize,
    sample_rate: f64,
    snapshot_bytes: u64,
) -> Result<RenderOutput, &'static str> {
    let cyclic = find_cyclic_nodes(nodes);
    let acyclic_nodes: HashSet<ObjId> = nodes
        .keys()
        .copied()
        .filter(|id| !cyclic.contains(id))
        .collect();

    // Topological sort (Kahn's algorithm) over all non-cyclic nodes; cyclic nodes
    // output silence per W3C Web Audio §1.13 without blocking downstream consumers.
    let mut in_degree: HashMap<ObjId, usize> = HashMap::with_capacity(acyclic_nodes.len());
    let mut dependents: HashMap<ObjId, Vec<ObjId>> = HashMap::with_capacity(acyclic_nodes.len());
    for &id in &acyclic_nodes {
        let mut seen = HashSet::new();
        let mut deg = 0usize;
        for dep in nodes[&id].all_deps() {
            if acyclic_nodes.contains(&dep) && seen.insert(dep) {
                deg += 1;
                dependents.entry(dep).or_default().push(id);
            }
        }
        in_degree.insert(id, deg);
    }

    let mut ready: VecDeque<ObjId> = in_degree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut order = Vec::with_capacity(acyclic_nodes.len());
    while let Some(id) = ready.pop_front() {
        order.push(id);
        if let Some(children) = dependents.get(&id) {
            for &child in children {
                if let Some(deg) = in_degree.get_mut(&child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push_back(child);
                    }
                }
            }
        }
    }

    // Pre-compute actual output channel counts and total memory required
    // (including source snapshots, intermediate multi-channel node buffers, and
    // AudioParam automation buffers) BEFORE allocating render memory.
    let mut planned_channels: HashMap<ObjId, usize> = HashMap::with_capacity(order.len());
    let mut remaining_consumers: HashMap<ObjId, usize> = HashMap::with_capacity(order.len());
    for &id in &order {
        let count = dependents.get(&id).map_or(0, Vec::len);
        remaining_consumers.insert(id, count);
    }
    let mut live_bytes = snapshot_bytes;
    let mut peak_bytes = snapshot_bytes;
    let mut sim_consumers = remaining_consumers.clone();
    for &id in &order {
        let node = &nodes[&id];
        let ch = match &node.kind {
            GraphNodeKind::Destination => ctx_channels,
            GraphNodeKind::Oscillator { .. } => 1,
            GraphNodeKind::BufferSource { buffer, .. } => {
                buffer.as_ref().map_or(1, |b| b.channels.len().max(1))
            }
            GraphNodeKind::Gain { .. }
            | GraphNodeKind::BiquadFilter { .. }
            | GraphNodeKind::DynamicsCompressor { .. }
            | GraphNodeKind::Analyser => {
                let max_in = node
                    .inputs
                    .iter()
                    .filter_map(|src| planned_channels.get(src).copied())
                    .max()
                    .unwrap_or(1);
                node.channel_config.computed_channels(max_in)
            }
        };
        planned_channels.insert(id, ch);
        let has_consumers = id == destination || remaining_consumers.get(&id).copied().unwrap_or(0) > 0;
        let node_bytes = if has_consumers {
            (ch as u64)
                .saturating_mul(length as u64)
                .saturating_mul(4)
        } else {
            0
        };
        let param_bytes = node.param_buffer_bytes(&acyclic_nodes, length);
        let during_node = live_bytes
            .saturating_add(node_bytes)
            .saturating_add(param_bytes);
        peak_bytes = peak_bytes.max(during_node);
        if peak_bytes > MAX_RENDER_WORK_BYTES {
            return Err("RangeError: OfflineAudioContext render graph exceeds memory limit");
        }
        live_bytes = live_bytes.saturating_add(node_bytes);
        let mut seen_deps = HashSet::new();
        for dep in node.all_deps() {
            if seen_deps.insert(dep)
                && let Some(rem) = sim_consumers.get_mut(&dep)
            {
                *rem = rem.saturating_sub(1);
                if *rem == 0 && dep != destination {
                    let dep_bytes = (planned_channels[&dep] as u64)
                        .saturating_mul(length as u64)
                        .saturating_mul(4);
                    live_bytes = live_bytes.saturating_sub(dep_bytes);
                }
            }
        }
    }

    let mut rendered: HashMap<ObjId, RenderedSignal> = HashMap::with_capacity(order.len());
    let mut compressor_reductions = Vec::new();
    let mut ended_sources: Vec<(f64, ObjId)> = Vec::new();
    let render_dur = length as f64 / sample_rate;
    let num_quanta = length.div_ceil(RENDER_QUANTUM_FRAMES);

    for id in order {
        let node = &nodes[&id];
        let has_consumers =
            id == destination || remaining_consumers.get(&id).copied().unwrap_or(0) > 0;
        let out = match &node.kind {
            GraphNodeKind::Destination => {
                let mut buf = vec![vec![0.0_f32; length]; ctx_channels];
                for q in 0..num_quanta {
                    let q_start = q * RENDER_QUANTUM_FRAMES;
                    let q_end = (q_start + RENDER_QUANTUM_FRAMES).min(length);
                    for src_id in &node.inputs {
                        if let Some(src) = rendered.get(src_id) {
                            mix_quantum_into(
                                &mut buf,
                                ctx_channels,
                                &src.channels,
                                src.quantum_channels[q],
                                q_start,
                                q_end,
                                node.channel_config.interpretation,
                            );
                        }
                    }
                }
                RenderedSignal {
                    channels: buf,
                    quantum_channels: vec![ctx_channels; num_quanta],
                }
            }
            GraphNodeKind::Oscillator {
                waveform,
                start_time,
                stop_time,
                frequency,
                detune,
            } => {
                let mut ch = vec![0.0_f32; length];
                if let Some(t0) = *start_time {
                    let start_sec = t0.max(0.0);
                    let start_frame = start_sec * sample_rate;
                    let start_idx = ceil_frame_index(start_sec, sample_rate, length);
                    let end_idx =
                        stop_time.map_or(length, |t1| ceil_frame_index(t1, sample_rate, length));
                    let stop_before_or_at_start = stop_time.is_some_and(|t1| {
                        t1.max(0.0) * sample_rate <= start_frame + SAMPLE_TIME_EPS
                    });
                    if !stop_before_or_at_start && start_idx < end_idx {
                        let freq_vals = frequency.sample(length, sample_rate, &rendered);
                        let detune_vals = detune.sample(length, sample_rate, &rendered);
                        let is_const_freq =
                            freq_vals.is_constant() && detune_vals.is_constant();
                        let frac_frames = (start_idx as f64 - start_frame).max(0.0);
                        let nyquist = 0.5 * sample_rate;
                        let clamp_osc_freq = |raw: f64| -> f64 {
                            if raw.is_nan() {
                                0.0
                            } else {
                                raw.clamp(-nyquist, nyquist)
                            }
                        };
                        let mut phase = if frac_frames > 0.0 {
                            let f_init = if start_idx > 0 {
                                let alpha = (start_frame + 0.5 * frac_frames
                                    - (start_idx - 1) as f64)
                                    .clamp(0.0, 1.0);
                                let fr = freq_vals.at(start_idx - 1) * (1.0 - alpha)
                                    + freq_vals.at(start_idx) * alpha;
                                let dt = detune_vals.at(start_idx - 1) * (1.0 - alpha)
                                    + detune_vals.at(start_idx) * alpha;
                                clamp_osc_freq(fr * 2.0_f64.powf(dt / 1200.0))
                            } else {
                                clamp_osc_freq(
                                    freq_vals.at(0) * 2.0_f64.powf(detune_vals.at(0) / 1200.0),
                                )
                            };
                            (frac_frames * f_init / sample_rate).rem_euclid(1.0)
                        } else {
                            0.0
                        };
                        let mut table_cache: HashMap<usize, Vec<f64>> = HashMap::new();
                        for (i, sample_slot) in ch[start_idx..end_idx].iter_mut().enumerate() {
                            let sample_i = start_idx + i;
                            let f = clamp_osc_freq(
                                freq_vals.at(sample_i)
                                    * 2.0_f64.powf(detune_vals.at(sample_i) / 1200.0),
                            );
                            let abs_f = f.abs();
                            let max_k = max_bandlimited_harmonic(abs_f, sample_rate);
                            let sample = match waveform {
                                Waveform::Sine => {
                                    if max_k >= 1 {
                                        (2.0 * PI * phase).sin()
                                    } else {
                                        0.0
                                    }
                                }
                                _ if max_k == 0 => 0.0,
                                _ if max_k <= DIRECT_FOURIER_THRESHOLD => {
                                    eval_bandlimited_direct(*waveform, phase, max_k)
                                }
                                _ => {
                                    let table_k = if is_const_freq {
                                        max_k.min(MAX_WAVETABLE_HARMONIC)
                                    } else {
                                        quantize_harmonic_limit(max_k)
                                    };
                                    let table = table_cache
                                        .entry(table_k)
                                        .or_insert_with(|| build_bandlimited_table(*waveform, table_k));
                                    sample_wavetable(table, phase)
                                }
                            };
                            *sample_slot = sample as f32;
                            if f.is_finite() {
                                phase = (phase + f / sample_rate).rem_euclid(1.0);
                                if phase >= 1.0 {
                                    phase = 0.0;
                                }
                            }
                        }
                    }
                    if let Some(t1) = *stop_time {
                        let stop_sec = t1.max(0.0);
                        if stop_sec * sample_rate <= length as f64 + SAMPLE_TIME_EPS {
                            ended_sources.push((stop_sec.min(render_dur), id));
                        }
                    }
                }
                RenderedSignal {
                    channels: vec![ch],
                    quantum_channels: vec![1; num_quanta],
                }
            }
            GraphNodeKind::BufferSource {
                buffer,
                loop_playback,
                loop_start,
                loop_end,
                start_time,
                start_offset,
                start_duration,
                stop_time,
                playback_rate,
                detune,
            } => {
                if !has_consumers {
                    if let Some(t0) = *start_time {
                        let buf_meta = buffer.as_ref().map(|b| {
                            (b.channels.first().map_or(0, Vec::len), b.sample_rate)
                        });
                        if let Some(t_end) = detect_buffer_source_ended(
                            buf_meta,
                            *loop_playback,
                            *loop_start,
                            *loop_end,
                            t0,
                            *start_offset,
                            *start_duration,
                            *stop_time,
                            playback_rate,
                            detune,
                            length,
                            sample_rate,
                            &rendered,
                        ) {
                            ended_sources.push((t_end, id));
                        }
                    }
                    RenderedSignal {
                        channels: Vec::new(),
                        quantum_channels: Vec::new(),
                    }
                } else {
                let mut ended_at: Option<f64> = None;
                let mut quantum_channels = vec![1usize; num_quanta];
                let channels = if let Some(buf) = buffer {
                    let src_ch = buf.channels.len().max(1);
                    let src_len = buf.channels.first().map_or(0, Vec::len);
                    let mut active_any = false;
                    let mut out: Option<Vec<Vec<f32>>> = None;
                    if let Some(t0) = *start_time {
                        let start_sec = t0.max(0.0);
                        let start_frame = start_sec * sample_rate;
                        if src_len == 0 {
                            if start_frame <= length as f64 + SAMPLE_TIME_EPS {
                                ended_at = Some(start_sec.min(render_dur));
                            }
                        } else {
                            let start_idx = ceil_frame_index(start_sec, sample_rate, length);
                            let end_idx = stop_time
                                .map_or(length, |t1| ceil_frame_index(t1, sample_rate, length));
                            let stop_before_or_at_start = stop_time.is_some_and(|t1| {
                                t1.max(0.0) * sample_rate <= start_frame + SAMPLE_TIME_EPS
                            });
                            let max_content_samples =
                                start_duration.map(|dur| dur.max(0.0) * buf.sample_rate);
                            let zero_duration =
                                max_content_samples.is_some_and(|limit| limit <= 0.0);
                            let (loop_lo, loop_hi) = compute_loop_bounds(
                                *loop_playback,
                                *loop_start,
                                *loop_end,
                                buf.sample_rate,
                                src_len,
                            );
                            let loop_active = *loop_playback && loop_hi > loop_lo;
                            let loop_span = loop_hi - loop_lo;

                            if stop_before_or_at_start {
                                if let Some(t1) = *stop_time
                                    && t1.max(0.0) * sample_rate
                                        <= length as f64 + SAMPLE_TIME_EPS
                                {
                                    ended_at = Some(t1.max(0.0).min(render_dur));
                                }
                            } else if zero_duration {
                                if start_frame <= length as f64 + SAMPLE_TIME_EPS {
                                    ended_at = Some(start_sec.min(render_dur));
                                }
                            } else if start_idx < end_idx {
                                let rate_vals =
                                    playback_rate.sample(length, sample_rate, &rendered);
                                let detune_vals = detune.sample(length, sample_rate, &rendered);
                                let rate_scale = buf.sample_rate / sample_rate;
                                let q_init =
                                    (start_frame.floor() as usize).min(length.saturating_sub(1));
                                let init_rate = rate_vals.at(q_init)
                                    * 2.0_f64.powf(detune_vals.at(q_init) / 1200.0);
                                let init_dir = if init_rate.is_finite() {
                                    init_rate
                                } else {
                                    0.0
                                };
                                let mut pos = start_offset.max(0.0) * buf.sample_rate;
                                if loop_active {
                                    pos = clamp_initial_loop_pos(
                                        pos,
                                        init_rate,
                                        loop_lo,
                                        loop_hi,
                                        src_len as f64,
                                    );
                                } else {
                                    pos = pos.min(src_len as f64);
                                }
                                let mut consumed_samples = 0.0_f64;
                                let mut entered_loop =
                                    loop_active && pos >= loop_lo && pos < loop_hi;
                                let mut exhausted = !loop_active
                                    && is_non_loop_exhausted(pos, init_dir, src_len as f64);
                                if exhausted {
                                    ended_at = Some(start_sec.min(render_dur));
                                }

                                let frac_frames = (start_idx as f64 - start_frame).max(0.0);
                                if !exhausted && frac_frames > 0.0 {
                                    // `playbackRate` and `detune` are k-rate per W3C Web Audio,
                                    // held constant across each 128-frame render quantum.
                                    let q_sample =
                                        (start_frame.floor() as usize).min(length.saturating_sub(1));
                                    let step_init = rate_vals.at(q_sample)
                                        * 2.0_f64.powf(detune_vals.at(q_sample) / 1200.0)
                                        * rate_scale;
                                    if step_init.is_finite() {
                                        if loop_active {
                                            wrap_loop_pos(
                                                &mut pos,
                                                &mut entered_loop,
                                                step_init,
                                                loop_lo,
                                                loop_hi,
                                                loop_span,
                                                src_len as f64,
                                            );
                                        }
                                        pos += frac_frames * step_init;
                                        consumed_samples += (frac_frames * step_init).abs();
                                    }
                                }

                                let mut last_step = init_dir;
                                if !exhausted {
                                    let dst = out.get_or_insert_with(|| {
                                        vec![vec![0.0_f32; length]; src_ch]
                                    });
                                    for sample_i in start_idx..end_idx {
                                        if max_content_samples
                                            .is_some_and(|limit| consumed_samples + 1e-9 >= limit)
                                        {
                                            exhausted = true;
                                            ended_at = Some(
                                                (sample_i as f64 / sample_rate).min(render_dur),
                                            );
                                            break;
                                        }
                                        let step = rate_vals.at(sample_i)
                                            * 2.0_f64.powf(detune_vals.at(sample_i) / 1200.0)
                                            * rate_scale;
                                        let step_dir = if step.is_finite() { step } else { 0.0 };
                                        last_step = step_dir;
                                        if loop_active {
                                            wrap_loop_pos(
                                                &mut pos,
                                                &mut entered_loop,
                                                step_dir,
                                                loop_lo,
                                                loop_hi,
                                                loop_span,
                                                src_len as f64,
                                            );
                                        } else if is_non_loop_exhausted(
                                            pos,
                                            step_dir,
                                            src_len as f64,
                                        ) {
                                            exhausted = true;
                                            ended_at = Some(
                                                (sample_i as f64 / sample_rate).min(render_dur),
                                            );
                                            break;
                                        }
                                        active_any = true;
                                        quantum_channels[sample_i / RENDER_QUANTUM_FRAMES] = src_ch;
                                        if pos >= 0.0 && pos < src_len as f64 {
                                            let idx0 = (pos.floor() as usize).min(src_len - 1);
                                            let frac = (pos - idx0 as f64) as f32;
                                            let next_pos = (idx0 as f64) + 1.0;
                                            let wrapped_next = if loop_active
                                                && ((entered_loop && next_pos >= loop_hi)
                                                    || idx0 + 1 >= src_len)
                                            {
                                                Some(wrap_into_loop(
                                                    next_pos - loop_lo,
                                                    loop_lo,
                                                    loop_hi,
                                                    loop_span,
                                                ))
                                            } else {
                                                None
                                            };
                                            for c in 0..src_ch {
                                                let s0 = buf.channels[c][idx0];
                                                dst[c][sample_i] = if frac == 0.0 {
                                                    s0
                                                } else {
                                                    let s1 = if let Some(wp) = wrapped_next {
                                                        sample_linear_raw(&buf.channels[c], wp)
                                                    } else if idx0 + 1 < src_len {
                                                        buf.channels[c][idx0 + 1]
                                                    } else {
                                                        s0
                                                    };
                                                    s0 + (s1 - s0) * frac
                                                };
                                            }
                                        }
                                        if step.is_finite() {
                                            pos += step;
                                            consumed_samples += step.abs();
                                        }
                                    }
                                }

                                if !exhausted {
                                    let natural_end = max_content_samples
                                        .is_some_and(|limit| consumed_samples + 1e-9 >= limit)
                                        || (!loop_active
                                            && is_non_loop_exhausted(
                                                pos,
                                                last_step,
                                                src_len as f64,
                                            ));
                                    if natural_end {
                                        ended_at =
                                            Some((end_idx as f64 / sample_rate).min(render_dur));
                                    } else if let Some(t1) = *stop_time
                                        && t1.max(0.0) * sample_rate
                                            <= length as f64 + SAMPLE_TIME_EPS
                                    {
                                        ended_at = Some(t1.max(0.0).min(render_dur));
                                    }
                                }
                            } else if let Some(t1) = *stop_time
                                && t1.max(0.0) * sample_rate <= length as f64 + SAMPLE_TIME_EPS
                            {
                                ended_at = Some(t1.max(0.0).min(render_dur));
                            } else if start_frame <= length as f64 + SAMPLE_TIME_EPS {
                                let rate_vals =
                                    playback_rate.sample(length, sample_rate, &rendered);
                                let detune_vals =
                                    detune.sample(length, sample_rate, &rendered);
                                let q = (start_frame.floor() as usize)
                                    .min(length.saturating_sub(1));
                                let rate0 = if length > 0 {
                                    rate_vals.at(q)
                                        * 2.0_f64.powf(detune_vals.at(q) / 1200.0)
                                        * (buf.sample_rate / sample_rate)
                                } else {
                                    playback_rate.base_value
                                        * 2.0_f64.powf(detune.base_value / 1200.0)
                                        * (buf.sample_rate / sample_rate)
                                };
                                let pos0 =
                                    (start_offset.max(0.0) * buf.sample_rate).min(src_len as f64);
                                let rate0_dir = if rate0.is_finite() { rate0 } else { 0.0 };
                                if !loop_active
                                    && is_non_loop_exhausted(pos0, rate0_dir, src_len as f64)
                                {
                                    ended_at = Some(start_sec.min(render_dur));
                                } else if let Some(limit) = max_content_samples {
                                    let rem_frames = (length as f64 - start_frame).max(0.0);
                                    if rate0.is_finite() && rem_frames * rate0.abs() + 1e-9 >= limit
                                    {
                                        ended_at = Some(render_dur);
                                    }
                                }
                            }
                        }
                    }
                    if active_any {
                        out.unwrap()
                    } else {
                        vec![vec![0.0_f32; length]]
                    }
                } else {
                    if let Some(t0) = *start_time
                        && t0.max(0.0) * sample_rate <= length as f64 + SAMPLE_TIME_EPS
                    {
                        ended_at = Some(t0.max(0.0).min(render_dur));
                    }
                    vec![vec![0.0_f32; length]]
                };
                if let Some(t_end) = ended_at {
                    ended_sources.push((t_end, id));
                }
                RenderedSignal {
                    channels,
                    quantum_channels,
                }
                }
            }
            GraphNodeKind::Gain { gain } => {
                let mut sig = mix_inputs(node, &rendered, length);
                let gain_vals = gain.sample(length, sample_rate, &rendered);
                for ch in &mut sig.channels {
                    for (i, sample) in ch.iter_mut().enumerate() {
                        *sample *= gain_vals.at(i) as f32;
                    }
                }
                sig
            }
            GraphNodeKind::BiquadFilter {
                filter_type,
                frequency,
                detune,
                q,
                gain,
            } => {
                const TAIL_STATE_EPS: f64 = 1e-38;
                let mut sig = mix_inputs(node, &rendered, length);
                let freq_vals = frequency.sample(length, sample_rate, &rendered);
                let detune_vals = detune.sample(length, sample_rate, &rendered);
                let q_vals = q.sample(length, sample_rate, &rendered);
                let gain_vals = gain.sample(length, sample_rate, &rendered);
                let all_const = freq_vals.is_constant()
                    && detune_vals.is_constant()
                    && q_vals.is_constant()
                    && gain_vals.is_constant();
                let all_k_or_const = freq_vals.is_k_rate_or_constant()
                    && detune_vals.is_k_rate_or_constant()
                    && q_vals.is_k_rate_or_constant()
                    && gain_vals.is_k_rate_or_constant();
                let mut coeffs = if length > 0 {
                    let f0 = freq_vals.at(0) * 2.0_f64.powf(detune_vals.at(0) / 1200.0);
                    biquad_coeffs(*filter_type, f0, q_vals.at(0), gain_vals.at(0), sample_rate)
                } else {
                    (1.0, 0.0, 0.0, 0.0, 0.0)
                };
                let max_ch = sig.channels.len();
                let mut z1 = vec![0.0_f64; max_ch];
                let mut z2 = vec![0.0_f64; max_ch];
                let mut ch_nonzero = vec![false; max_ch];
                let mut active_channels = 1usize;
                for q_idx in 0..num_quanta {
                    let q_start = q_idx * RENDER_QUANTUM_FRAMES;
                    let q_end = (q_start + RENDER_QUANTUM_FRAMES).min(length);
                    let in_ch = sig.quantum_channels[q_idx].min(max_ch);
                    let input_silent = (0..in_ch)
                        .all(|c| sig.channels[c][q_start..q_end].iter().all(|&s| s == 0.0));
                    ch_nonzero.fill(false);
                    for i in q_start..q_end {
                        if !all_const
                            && i > 0
                            && (!all_k_or_const || i % RENDER_QUANTUM_FRAMES == 0)
                        {
                            let f0 = freq_vals.at(i) * 2.0_f64.powf(detune_vals.at(i) / 1200.0);
                            coeffs = biquad_coeffs(
                                *filter_type,
                                f0,
                                q_vals.at(i),
                                gain_vals.at(i),
                                sample_rate,
                            );
                        }
                        let (b0, b1, b2, a1, a2) = coeffs;
                        for (c, ch) in sig.channels.iter_mut().enumerate() {
                            let x = f64::from(ch[i]);
                            let y = b0 * x + z1[c];
                            z1[c] = b1 * x - a1 * y + z2[c];
                            z2[c] = b2 * x - a2 * y;
                            let out_sample = y as f32;
                            ch[i] = out_sample;
                            if out_sample != 0.0 {
                                ch_nonzero[c] = true;
                            }
                        }
                    }
                    // Retain the filter's active output channel count while its
                    // impulse tail is still ringing, even after an upstream
                    // multichannel source stops and collapses to 1 channel.
                    for c in 0..max_ch {
                        if !ch_nonzero[c]
                            && z1[c].abs() <= TAIL_STATE_EPS
                            && z2[c].abs() <= TAIL_STATE_EPS
                        {
                            z1[c] = 0.0;
                            z2[c] = 0.0;
                        }
                    }
                    let ch_alive = |c: usize| {
                        ch_nonzero[c]
                            || z1[c].abs() > TAIL_STATE_EPS
                            || z2[c].abs() > TAIL_STATE_EPS
                    };
                    let prev_ch = active_channels.min(max_ch);
                    let out_ch = if in_ch >= prev_ch {
                        in_ch
                    } else if input_silent {
                        if (0..prev_ch).any(ch_alive) {
                            prev_ch
                        } else {
                            in_ch
                        }
                    } else {
                        (in_ch..prev_ch)
                            .rev()
                            .find(|&c| ch_alive(c))
                            .map_or(in_ch, |c| c + 1)
                    };
                    active_channels = out_ch;
                    sig.quantum_channels[q_idx] = out_ch;
                }
                sig
            }
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => {
                let mut sig = mix_inputs(node, &rendered, length);
                let th_vals = threshold.sample(length, sample_rate, &rendered);
                let knee_vals = knee.sample(length, sample_rate, &rendered);
                let ratio_vals = ratio.sample(length, sample_rate, &rendered);
                let atk_vals = attack.sample(length, sample_rate, &rendered);
                let rel_vals = release.sample(length, sample_rate, &rendered);
                let delay_samples = (COMPRESSOR_PRE_DELAY_SEC * sample_rate).round() as usize;
                let mut delay_lines = if delay_samples > 0 {
                    vec![vec![0.0_f32; delay_samples]; sig.channels.len()]
                } else {
                    Vec::new()
                };
                let mut delay_idx = 0usize;
                let mut env_db = -100.0_f64;
                let mut last_reduction = 0.0_f64;
                for i in 0..length {
                    let q_ch = sig.quantum_channels[i / RENDER_QUANTUM_FRAMES]
                        .min(sig.channels.len());
                    let mut peak = 0.0_f64;
                    for ch in &sig.channels[..q_ch] {
                        peak = peak.max(f64::from(ch[i].abs()));
                    }
                    let level_db = if peak > 1e-9 {
                        20.0 * peak.log10()
                    } else {
                        -180.0
                    };
                    let atk = atk_vals.at(i).clamp(0.0, 1.0);
                    let rel = rel_vals.at(i).clamp(0.0, 1.0);
                    let coeff = if level_db > env_db {
                        if atk > 0.0 {
                            (-1.0 / (atk * sample_rate)).exp()
                        } else {
                            0.0
                        }
                    } else if rel > 0.0 {
                        (-1.0 / (rel * sample_rate)).exp()
                    } else {
                        0.0
                    };
                    env_db = coeff * env_db + (1.0 - coeff) * level_db;

                    let th = th_vals.at(i).clamp(-100.0, 0.0);
                    let knee_w = knee_vals.at(i).clamp(0.0, 40.0);
                    let ratio_v = ratio_vals.at(i).clamp(1.0, 20.0);
                    let gain_db = compressor_curve_gain_db(env_db, th, knee_w, ratio_v);
                    last_reduction = gain_db;
                    // Per W3C Web Audio `#computing-the-makeup-gain`:
                    // `makeup = (1 / fullRangeGain)^0.6`, where `fullRangeGain` is the
                    // compression curve evaluated at 0 dBFS (`1.0`).
                    let full_range_gain_db = compressor_curve_gain_db(0.0, th, knee_w, ratio_v);
                    let gain_lin =
                        10.0_f64.powf((gain_db - 0.6 * full_range_gain_db) / 20.0) as f32;
                    if delay_samples > 0 {
                        for (c, ch) in sig.channels.iter_mut().enumerate() {
                            let delayed = delay_lines[c][delay_idx];
                            delay_lines[c][delay_idx] = ch[i];
                            ch[i] = delayed * gain_lin;
                        }
                        delay_idx += 1;
                        if delay_idx == delay_samples {
                            delay_idx = 0;
                        }
                    } else {
                        for ch in &mut sig.channels {
                            ch[i] *= gain_lin;
                        }
                    }
                }
                if delay_samples > 0 && num_quanta > 0 {
                    let delay_quanta = delay_samples.div_ceil(RENDER_QUANTUM_FRAMES);
                    let orig = sig.quantum_channels.clone();
                    for q in 0..num_quanta {
                        let lo = q.saturating_sub(delay_quanta);
                        sig.quantum_channels[q] =
                            orig[lo..=q].iter().copied().max().unwrap_or(1);
                    }
                }
                compressor_reductions.push((id, last_reduction));
                sig
            }
            GraphNodeKind::Analyser => mix_inputs(node, &rendered, length),
        };
        if has_consumers {
            rendered.insert(id, out);
        }

        // Release upstream intermediate buffers once all downstream consumers have run.
        let mut seen_deps = HashSet::new();
        for dep in node.all_deps() {
            if seen_deps.insert(dep)
                && let Some(rem) = remaining_consumers.get_mut(&dep)
            {
                *rem = rem.saturating_sub(1);
                if *rem == 0 && dep != destination {
                    rendered.remove(&dep);
                }
            }
        }
    }

    let channels = rendered
        .remove(&destination)
        .map(|sig| sig.channels)
        .unwrap_or_else(|| vec![vec![0.0_f32; length]; ctx_channels]);
    Ok(RenderOutput {
        channels,
        compressor_reductions,
        ended_sources,
        evaluated_nodes: acyclic_nodes,
    })
}

fn mix_inputs(
    node: &GraphNode,
    rendered: &HashMap<ObjId, RenderedSignal>,
    length: usize,
) -> RenderedSignal {
    let num_quanta = length.div_ceil(RENDER_QUANTUM_FRAMES);
    let mut quantum_channels = Vec::with_capacity(num_quanta);
    let mut max_channels = 1usize;
    for q in 0..num_quanta {
        let max_in = node
            .inputs
            .iter()
            .filter_map(|src| rendered.get(src).map(|sig| sig.quantum_channels[q]))
            .max()
            .unwrap_or(1);
        let q_ch = node.channel_config.computed_channels(max_in);
        max_channels = max_channels.max(q_ch);
        quantum_channels.push(q_ch);
    }
    let mut buf = vec![vec![0.0_f32; length]; max_channels];
    for q in 0..num_quanta {
        let q_start = q * RENDER_QUANTUM_FRAMES;
        let q_end = (q_start + RENDER_QUANTUM_FRAMES).min(length);
        let dst_ch = quantum_channels[q];
        for src_id in &node.inputs {
            if let Some(src) = rendered.get(src_id) {
                mix_quantum_into(
                    &mut buf,
                    dst_ch,
                    &src.channels,
                    src.quantum_channels[q],
                    q_start,
                    q_end,
                    node.channel_config.interpretation,
                );
            }
        }
    }
    RenderedSignal {
        channels: buf,
        quantum_channels,
    }
}
