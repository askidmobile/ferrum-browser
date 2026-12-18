//! Pure-Rust W3C Web Audio offline DSP graph renderer.
//! Renders connected `OscillatorNode`, `AudioBufferSourceNode`, `GainNode`,
//! `BiquadFilterNode`, `DynamicsCompressorNode`, and `AnalyserNode` subgraphs
//! feeding an `OfflineAudioContext`'s `AudioDestinationNode`.
use crate::value::ObjId;
use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::FRAC_1_SQRT_2;
use std::f64::consts::PI;
use std::sync::Arc;

pub(super) const MAX_RENDER_NODES: usize = 256;
pub(super) const MAX_RENDER_WORK_BYTES: u64 = 256 * 1024 * 1024;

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
}

pub(super) fn eval_param_events(base_value: f64, events: &[ParamEvent], t: f64) -> f64 {
    if events.is_empty() {
        return base_value;
    }
    let mut prev_t = 0.0_f64;
    let mut prev_v = base_value;
    let mut active_target: Option<(f64, f64, f64, f64)> = None;

    for ev in events {
        match ev {
            ParamEvent::SetValue { time, value } => {
                if t < *time {
                    break;
                }
                active_target = None;
                prev_t = *time;
                prev_v = *value;
            }
            ParamEvent::LinearRamp { end_time, value } => {
                if let Some((t0, v0, target, tau)) = active_target.take()
                    && *end_time >= t0
                {
                    prev_v = eval_target(t0, v0, target, tau, prev_t.max(t0));
                }
                if t <= *end_time {
                    let span = *end_time - prev_t;
                    if span <= 0.0 {
                        return *value;
                    }
                    let frac = ((t - prev_t) / span).clamp(0.0, 1.0);
                    return prev_v + (*value - prev_v) * frac;
                }
                prev_t = *end_time;
                prev_v = *value;
            }
            ParamEvent::ExponentialRamp { end_time, value } => {
                if let Some((t0, v0, target, tau)) = active_target.take()
                    && *end_time >= t0
                {
                    prev_v = eval_target(t0, v0, target, tau, prev_t.max(t0));
                }
                if t <= *end_time {
                    let span = *end_time - prev_t;
                    if span <= 0.0 {
                        return *value;
                    }
                    let frac = ((t - prev_t) / span).clamp(0.0, 1.0);
                    if prev_v * *value > 0.0 {
                        return prev_v * (*value / prev_v).powf(frac);
                    }
                    return if t >= *end_time { *value } else { prev_v };
                }
                prev_t = *end_time;
                prev_v = *value;
            }
            ParamEvent::SetTarget {
                start_time,
                target,
                time_constant,
            } => {
                if t < *start_time {
                    break;
                }
                let v0 = if let Some((t0, tv0, tt, tau)) = active_target {
                    eval_target(t0, tv0, tt, tau, *start_time)
                } else {
                    prev_v
                };
                active_target = Some((*start_time, v0, *target, *time_constant));
                prev_t = *start_time;
                prev_v = v0;
            }
            ParamEvent::SetValueCurve {
                start_time,
                duration,
                values,
            } => {
                if t < *start_time {
                    break;
                }
                active_target = None;
                let end = *start_time + *duration;
                if t <= end && !values.is_empty() {
                    if values.len() == 1 || *duration <= 0.0 {
                        return values[0];
                    }
                    let pos = ((t - *start_time) / *duration).clamp(0.0, 1.0)
                        * ((values.len() - 1) as f64);
                    let idx = (pos.floor() as usize).min(values.len() - 1);
                    let next = (idx + 1).min(values.len() - 1);
                    let frac = pos - idx as f64;
                    return values[idx] + (values[next] - values[idx]) * frac;
                }
                if let Some(&last) = values.last() {
                    prev_t = end;
                    prev_v = last;
                }
            }
        }
    }

    if let Some((t0, v0, target, tau)) = active_target {
        eval_target(t0, v0, target, tau, t)
    } else {
        prev_v
    }
}

/// Applies W3C Web Audio `AudioParam.cancelAndHoldAtTime(cancelTime)`,
/// preserving any ramp or value curve segment active before `cancel_time`
/// by truncating it at `cancel_time` and holding the computed value thereafter.
pub(super) fn cancel_and_hold(base_value: f64, events: &mut Vec<ParamEvent>, cancel_time: f64) {
    let first_at_or_after = events
        .iter()
        .position(|ev| ev.time() >= cancel_time);

    let interrupted_ramp = first_at_or_after.and_then(|idx| match &events[idx] {
        ParamEvent::LinearRamp { end_time, .. } if *end_time > cancel_time => Some((idx, false)),
        ParamEvent::ExponentialRamp { end_time, .. } if *end_time > cancel_time => {
            Some((idx, true))
        }
        _ => None,
    });

    // Compute held value from events strictly before `cancel_time` plus any
    // ramp spanning across `cancel_time` (or ending exactly at `cancel_time`).
    let eval_end = match first_at_or_after {
        Some(idx) if events[idx].is_ramp() => idx + 1,
        Some(idx) => idx,
        None => events.len(),
    };
    let held = eval_param_events(base_value, &events[..eval_end], cancel_time);

    // Keep events strictly before `cancel_time` (plus any ramp ending exactly at `cancel_time`).
    let keep_len = match first_at_or_after {
        Some(idx) if events[idx].is_ramp() && events[idx].time() == cancel_time => idx + 1,
        Some(idx) => idx,
        None => events.len(),
    };
    events.truncate(keep_len);

    // If a SetValueCurve started before `cancel_time` and spans past `cancel_time`,
    // truncate its duration and resample its suffix boundary so pre-cancel values stay intact.
    if let Some(ParamEvent::SetValueCurve {
        start_time,
        duration,
        values,
    }) = events.last_mut()
        && *start_time < cancel_time
        && *start_time + *duration > cancel_time
        && values.len() >= 2
    {
        let new_dur = cancel_time - *start_time;
        let orig_dur = *duration;
        let orig_vals = values.clone();
        let n = orig_vals.len();
        let mut resampled = Vec::with_capacity(n);
        for i in 0..n {
            let t_i = *start_time + new_dur * (i as f64) / ((n - 1) as f64);
            let pos = ((t_i - *start_time) / orig_dur).clamp(0.0, 1.0) * ((n - 1) as f64);
            let k = (pos.floor() as usize).min(n - 1);
            let next = (k + 1).min(n - 1);
            let frac = pos - k as f64;
            resampled.push(orig_vals[k] + (orig_vals[next] - orig_vals[k]) * frac);
        }
        *values = resampled;
        *duration = new_dur;
    }

    if let Some((_, is_exp)) = interrupted_ramp {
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
    } else if !events
        .last()
        .is_some_and(|ev| ev.is_ramp() && ev.time() == cancel_time)
    {
        events.push(ParamEvent::SetValue {
            time: cancel_time,
            value: held,
        });
    }
}

#[inline]
fn eval_target(t0: f64, v0: f64, target: f64, tau: f64, t: f64) -> f64 {
    if t <= t0 {
        v0
    } else if tau <= 0.0 {
        target
    } else {
        target + (v0 - target) * (-(t - t0) / tau).exp()
    }
}

pub(super) struct ParamSnapshot {
    pub(super) base_value: f64,
    pub(super) events: Vec<ParamEvent>,
    pub(super) mod_inputs: Vec<ObjId>,
}

enum ParamValues {
    Constant(f64),
    Samples(Vec<f64>),
}

impl ParamValues {
    #[inline]
    fn at(&self, i: usize) -> f64 {
        match self {
            Self::Constant(v) => *v,
            Self::Samples(v) => v[i],
        }
    }

    #[inline]
    fn is_constant(&self) -> bool {
        matches!(self, Self::Constant(_))
    }
}

impl ParamSnapshot {
    fn needs_sample_buffer(&self, valid_nodes: &HashSet<ObjId>) -> bool {
        !self.events.is_empty()
            || self
                .mod_inputs
                .iter()
                .any(|id| valid_nodes.contains(id))
    }

    fn sample(
        &self,
        length: usize,
        sample_rate: f64,
        rendered: &HashMap<ObjId, Vec<Vec<f32>>>,
    ) -> ParamValues {
        let has_mods = self
            .mod_inputs
            .iter()
            .any(|id| rendered.contains_key(id));
        if self.events.is_empty() && !has_mods {
            return ParamValues::Constant(self.base_value);
        }
        let mut out = Vec::with_capacity(length);
        let inv_sr = 1.0 / sample_rate;
        for i in 0..length {
            let mut v = eval_param_events(self.base_value, &self.events, i as f64 * inv_sr);
            for mod_id in &self.mod_inputs {
                if let Some(buf) = rendered.get(mod_id)
                    && !buf.is_empty()
                {
                    let sum: f64 = buf.iter().map(|ch| f64::from(ch[i])).sum();
                    v += sum / (buf.len() as f64);
                }
            }
            out.push(v);
        }
        ParamValues::Samples(out)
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

pub(super) struct GraphNode {
    pub(super) inputs: Vec<ObjId>,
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

    fn param_buffer_count(&self, valid_nodes: &HashSet<ObjId>) -> u64 {
        let count = |ps: &[&ParamSnapshot]| -> u64 {
            ps.iter()
                .filter(|p| p.needs_sample_buffer(valid_nodes))
                .count() as u64
        };
        match &self.kind {
            GraphNodeKind::Oscillator {
                frequency, detune, ..
            } => count(&[frequency, detune]),
            GraphNodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => count(&[playback_rate, detune]),
            GraphNodeKind::Gain { gain } => count(&[gain]),
            GraphNodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
                ..
            } => count(&[frequency, detune, q, gain]),
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => count(&[threshold, knee, ratio, attack, release]),
            GraphNodeKind::Destination | GraphNodeKind::Analyser => 0,
        }
    }
}

pub(super) struct RenderOutput {
    pub(super) channels: Vec<Vec<f32>>,
    pub(super) compressor_reductions: Vec<(ObjId, f64)>,
}

/// W3C Web Audio §1.27 speaker-layout up-mixing and down-mixing matrices
/// for standard speaker layouts (1=mono, 2=stereo, 4=quad, 6=5.1), with
/// discrete channel fallback for non-standard layouts.
fn mix_into(dst: &mut [Vec<f32>], src: &[Vec<f32>]) {
    if src.is_empty() || dst.is_empty() {
        return;
    }
    let len = dst[0].len();
    match (src.len(), dst.len()) {
        (s, d) if s == d => {
            for (dst_ch, src_ch) in dst.iter_mut().zip(src.iter()) {
                for i in 0..len {
                    dst_ch[i] += src_ch[i];
                }
            }
        }
        // Up-mixing (speaker)
        (1, 2) => {
            let m = &src[0];
            let (l, rest) = dst.split_at_mut(1);
            let r = &mut rest[0];
            for i in 0..len {
                l[0][i] += m[i];
                r[i] += m[i];
            }
        }
        (1, 4) => {
            let m = &src[0];
            for i in 0..len {
                dst[0][i] += m[i];
                dst[1][i] += m[i];
            }
        }
        (1, 6) => {
            let m = &src[0];
            let c = &mut dst[2];
            for i in 0..len {
                c[i] += m[i];
            }
        }
        (2, 4) | (2, 6) => {
            for i in 0..len {
                dst[0][i] += src[0][i];
                dst[1][i] += src[1][i];
            }
        }
        (4, 6) => {
            for i in 0..len {
                dst[0][i] += src[0][i];
                dst[1][i] += src[1][i];
                dst[4][i] += src[2][i];
                dst[5][i] += src[3][i];
            }
        }
        // Down-mixing (speaker)
        (2, 1) => {
            let mono = &mut dst[0];
            for i in 0..len {
                mono[i] += 0.5 * (src[0][i] + src[1][i]);
            }
        }
        (4, 1) => {
            let mono = &mut dst[0];
            for i in 0..len {
                mono[i] += 0.25 * (src[0][i] + src[1][i] + src[2][i] + src[3][i]);
            }
        }
        (6, 1) => {
            // 5.1 -> mono: SQRT(0.5)*(L + R) + C + 0.5*(SL + SR), excluding LFE (ch 3).
            let mono = &mut dst[0];
            for i in 0..len {
                mono[i] += FRAC_1_SQRT_2 * (src[0][i] + src[1][i])
                    + src[2][i]
                    + 0.5 * (src[4][i] + src[5][i]);
            }
        }
        (4, 2) => {
            for i in 0..len {
                dst[0][i] += 0.5 * (src[0][i] + src[2][i]);
                dst[1][i] += 0.5 * (src[1][i] + src[3][i]);
            }
        }
        (6, 2) => {
            // 5.1 -> stereo: L + SQRT(0.5)*(C + SL), R + SQRT(0.5)*(C + SR), excluding LFE (ch 3).
            for i in 0..len {
                dst[0][i] += src[0][i] + FRAC_1_SQRT_2 * (src[2][i] + src[4][i]);
                dst[1][i] += src[1][i] + FRAC_1_SQRT_2 * (src[2][i] + src[5][i]);
            }
        }
        (6, 4) => {
            // 5.1 -> quad: L + SQRT(0.5)*C, R + SQRT(0.5)*C, SL, SR, excluding LFE (ch 3).
            for i in 0..len {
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
                for i in 0..len {
                    dst[c][i] += src[c][i];
                }
            }
        }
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
    let f = freq.clamp(0.0, nyquist);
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
            let alpha = sin_w / (2.0 * 10.0_f64.powf(q / 20.0));
            (
                (1.0 - cos_w) * 0.5,
                1.0 - cos_w,
                (1.0 - cos_w) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            )
        }
        FilterType::Highpass => {
            if f <= 0.0 {
                return (1.0, 0.0, 0.0, 0.0, 0.0);
            }
            if f >= nyquist {
                return (0.0, 0.0, 0.0, 0.0, 0.0);
            }
            let alpha = sin_w / (2.0 * 10.0_f64.powf(q / 20.0));
            (
                (1.0 + cos_w) * 0.5,
                -(1.0 + cos_w),
                (1.0 + cos_w) * 0.5,
                1.0 + alpha,
                -2.0 * cos_w,
                1.0 - alpha,
            )
        }
        FilterType::Bandpass => {
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w, 1.0 - alpha)
        }
        FilterType::Lowshelf => {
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
            let q = q.max(1e-6);
            let alpha = sin_w / (2.0 * q);
            (
                1.0 + alpha * a_lin,
                -2.0 * cos_w,
                1.0 - alpha * a_lin,
                1.0 + alpha / a_lin,
                -2.0 * cos_w,
                1.0 - alpha / a_lin,
            )
        }
        FilterType::Notch => {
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
    if a0.abs() < 1e-12 {
        (1.0, 0.0, 0.0, 0.0, 0.0)
    } else {
        (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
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
            | GraphNodeKind::Analyser => node
                .inputs
                .iter()
                .filter_map(|src| planned_channels.get(src).copied())
                .max()
                .unwrap_or(1)
                .max(1),
        };
        planned_channels.insert(id, ch);
        let node_bytes = (ch as u64)
            .saturating_mul(length as u64)
            .saturating_mul(4);
        let param_bytes = node
            .param_buffer_count(&acyclic_nodes)
            .saturating_mul(length as u64)
            .saturating_mul(8);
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

    let mut rendered: HashMap<ObjId, Vec<Vec<f32>>> = HashMap::with_capacity(order.len());
    let mut compressor_reductions = Vec::new();

    for id in order {
        let node = &nodes[&id];
        let out = match &node.kind {
            GraphNodeKind::Destination => {
                let mut buf = vec![vec![0.0_f32; length]; ctx_channels];
                for src_id in &node.inputs {
                    if let Some(src) = rendered.get(src_id) {
                        mix_into(&mut buf, src);
                    }
                }
                buf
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
                    let start_idx =
                        (t0.max(0.0) * sample_rate).floor().min(length as f64) as usize;
                    let end_idx = stop_time.map_or(length, |t1| {
                        (t1.max(0.0) * sample_rate)
                            .floor()
                            .clamp(0.0, length as f64) as usize
                    });
                    if start_idx < end_idx {
                        let freq_vals = frequency.sample(length, sample_rate, &rendered);
                        let detune_vals = detune.sample(length, sample_rate, &rendered);
                        let mut phase = 0.0_f64;
                        for (i, sample_slot) in ch[start_idx..end_idx].iter_mut().enumerate() {
                            let sample_i = start_idx + i;
                            let f = freq_vals.at(sample_i)
                                * 2.0_f64.powf(detune_vals.at(sample_i) / 1200.0);
                            let sample = match waveform {
                                Waveform::Sine => (2.0 * PI * phase).sin(),
                                Waveform::Square => {
                                    if phase < 0.5 {
                                        1.0
                                    } else {
                                        -1.0
                                    }
                                }
                                Waveform::Sawtooth => 2.0 * phase - 1.0,
                                Waveform::Triangle => {
                                    if phase < 0.25 {
                                        4.0 * phase
                                    } else if phase < 0.75 {
                                        2.0 - 4.0 * phase
                                    } else {
                                        4.0 * phase - 4.0
                                    }
                                }
                            };
                            *sample_slot = sample as f32;
                            if f.is_finite() {
                                phase = (phase + f / sample_rate).rem_euclid(1.0);
                            }
                        }
                    }
                }
                vec![ch]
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
                let out = if let Some(buf) = buffer {
                    let src_ch = buf.channels.len().max(1);
                    let src_len = buf.channels.first().map_or(0, Vec::len);
                    let mut out = vec![vec![0.0_f32; length]; src_ch];
                    if let Some(t0) = *start_time
                        && src_len > 0
                    {
                        let start_sec = t0.max(0.0);
                        let start_idx =
                            (start_sec * sample_rate).floor().min(length as f64) as usize;
                        // `stop_time` bounds playback in context time; `start_duration`
                        // bounds consumed buffer content per W3C Web Audio `start()`.
                        let end_idx = stop_time.map_or(length, |t1| {
                            (t1.max(0.0) * sample_rate)
                                .floor()
                                .clamp(0.0, length as f64) as usize
                        });
                        let max_content_samples =
                            start_duration.map(|dur| dur.max(0.0) * buf.sample_rate);
                        if start_idx < end_idx
                            && max_content_samples.is_none_or(|limit| limit > 0.0)
                        {
                            let rate_vals = playback_rate.sample(length, sample_rate, &rendered);
                            let detune_vals = detune.sample(length, sample_rate, &rendered);
                            let loop_lo =
                                (loop_start.max(0.0) * buf.sample_rate).clamp(0.0, src_len as f64);
                            let loop_hi = if *loop_end > *loop_start {
                                (loop_end * buf.sample_rate).clamp(0.0, src_len as f64)
                            } else {
                                src_len as f64
                            };
                            let loop_active = *loop_playback && loop_hi > loop_lo;
                            let loop_span = loop_hi - loop_lo;
                            let rate_scale = buf.sample_rate / sample_rate;
                            let mut pos = start_offset.max(0.0) * buf.sample_rate;
                            let mut consumed_samples = 0.0_f64;
                            for sample_i in start_idx..end_idx {
                                if max_content_samples
                                    .is_some_and(|limit| consumed_samples + 1e-9 >= limit)
                                {
                                    break;
                                }
                                if loop_active {
                                    if pos >= loop_hi || pos < 0.0 {
                                        pos = loop_lo + (pos - loop_lo).rem_euclid(loop_span);
                                    }
                                } else if pos < 0.0 || pos >= src_len as f64 {
                                    break;
                                }
                                let idx0 = (pos.floor() as usize).min(src_len - 1);
                                let frac = (pos - idx0 as f64) as f32;
                                let idx1 = if idx0 + 1 < src_len {
                                    idx0 + 1
                                } else if loop_active {
                                    (loop_lo.floor() as usize).min(src_len - 1)
                                } else {
                                    idx0
                                };
                                for c in 0..src_ch {
                                    let s0 = buf.channels[c][idx0];
                                    let s1 = buf.channels[c][idx1];
                                    out[c][sample_i] = s0 + (s1 - s0) * frac;
                                }
                                let step = rate_vals.at(sample_i)
                                    * 2.0_f64.powf(detune_vals.at(sample_i) / 1200.0)
                                    * rate_scale;
                                if step.is_finite() {
                                    pos += step;
                                    consumed_samples += step.abs();
                                }
                            }
                        }
                    }
                    out
                } else {
                    vec![vec![0.0_f32; length]]
                };
                out
            }
            GraphNodeKind::Gain { gain } => {
                let mut buf = mix_inputs(node, &rendered, length);
                let gain_vals = gain.sample(length, sample_rate, &rendered);
                for ch in &mut buf {
                    for (i, sample) in ch.iter_mut().enumerate() {
                        *sample *= gain_vals.at(i) as f32;
                    }
                }
                buf
            }
            GraphNodeKind::BiquadFilter {
                filter_type,
                frequency,
                detune,
                q,
                gain,
            } => {
                let mut buf = mix_inputs(node, &rendered, length);
                let freq_vals = frequency.sample(length, sample_rate, &rendered);
                let detune_vals = detune.sample(length, sample_rate, &rendered);
                let q_vals = q.sample(length, sample_rate, &rendered);
                let gain_vals = gain.sample(length, sample_rate, &rendered);
                let all_const = freq_vals.is_constant()
                    && detune_vals.is_constant()
                    && q_vals.is_constant()
                    && gain_vals.is_constant();
                let mut coeffs = if length > 0 {
                    let f0 = freq_vals.at(0) * 2.0_f64.powf(detune_vals.at(0) / 1200.0);
                    biquad_coeffs(*filter_type, f0, q_vals.at(0), gain_vals.at(0), sample_rate)
                } else {
                    (1.0, 0.0, 0.0, 0.0, 0.0)
                };
                let mut z1 = vec![0.0_f64; buf.len()];
                let mut z2 = vec![0.0_f64; buf.len()];
                for i in 0..length {
                    if !all_const && i > 0 {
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
                    for (c, ch) in buf.iter_mut().enumerate() {
                        let x = f64::from(ch[i]);
                        let y = b0 * x + z1[c];
                        z1[c] = b1 * x - a1 * y + z2[c];
                        z2[c] = b2 * x - a2 * y;
                        ch[i] = y as f32;
                    }
                }
                buf
            }
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => {
                let mut buf = mix_inputs(node, &rendered, length);
                let th_vals = threshold.sample(length, sample_rate, &rendered);
                let knee_vals = knee.sample(length, sample_rate, &rendered);
                let ratio_vals = ratio.sample(length, sample_rate, &rendered);
                let atk_vals = attack.sample(length, sample_rate, &rendered);
                let rel_vals = release.sample(length, sample_rate, &rendered);
                let mut env_db = -100.0_f64;
                let mut last_reduction = 0.0_f64;
                for i in 0..length {
                    let mut peak = 0.0_f64;
                    for ch in &buf {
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
                    let gain_db = if knee_w > 0.0 && (env_db - th).abs() < knee_w * 0.5 {
                        let d = env_db - th + knee_w * 0.5;
                        (1.0 / ratio_v - 1.0) * d * d / (2.0 * knee_w)
                    } else if env_db > th {
                        (th + (env_db - th) / ratio_v) - env_db
                    } else {
                        0.0
                    };
                    last_reduction = gain_db;
                    let gain_lin = 10.0_f64.powf(gain_db / 20.0) as f32;
                    for ch in &mut buf {
                        ch[i] *= gain_lin;
                    }
                }
                compressor_reductions.push((id, last_reduction));
                buf
            }
            GraphNodeKind::Analyser => mix_inputs(node, &rendered, length),
        };
        rendered.insert(id, out);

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
        .unwrap_or_else(|| vec![vec![0.0_f32; length]; ctx_channels]);
    Ok(RenderOutput {
        channels,
        compressor_reductions,
    })
}

fn mix_inputs(
    node: &GraphNode,
    rendered: &HashMap<ObjId, Vec<Vec<f32>>>,
    length: usize,
) -> Vec<Vec<f32>> {
    let ch_count = node
        .inputs
        .iter()
        .filter_map(|src| rendered.get(src).map(Vec::len))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut buf = vec![vec![0.0_f32; length]; ch_count];
    for src_id in &node.inputs {
        if let Some(src) = rendered.get(src_id) {
            mix_into(&mut buf, src);
        }
    }
    buf
}
