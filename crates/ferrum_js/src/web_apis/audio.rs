//! W3C Web Audio API (`BaseAudioContext`, `AudioContext`, `OfflineAudioContext`,
//! `AudioBuffer` with genuine `Float32Array` channels, `OfflineAudioCompletionEvent`,
//! and real pure-Rust DSP offline graph rendering).
mod dsp;

use super::media_session::native_accessor_enum;
use super::{idl, native_getter_enum, throw_dom_exception};
use crate::value::{
    BufferView, JsVal, ObjId, ObjectKind, PropSlot, PromiseState, TypedKind, integer_bits,
};
use crate::vm::JsRuntime;
use dsp::{
    AutomationRate, BufferSnapshot, ChannelConfig, ChannelCountMode, ChannelInterpretation,
    FilterType, GraphNode, GraphNodeKind, MAX_RENDER_NODES, MAX_RENDER_WORK_BYTES, ParamEvent,
    ParamSnapshot, SAMPLE_TIME_EPS, Waveform, cancel_and_hold, detect_buffer_source_ended,
    eval_param_events, render_graph,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

const MAX_AUDIO_CHANNELS: u32 = 32;
const MIN_SAMPLE_RATE: f64 = 3_000.0;
const MAX_SAMPLE_RATE: f64 = 768_000.0;
const MAX_AUDIO_BUFFER_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PARAM_EVENTS: usize = 16_384;

pub(crate) struct AudioBufferData {
    channels: Vec<ObjId>,
    length: u32,
    sample_rate: f32,
    exposed_channel_data: bool,
    cached_snapshot: Option<Arc<BufferSnapshot>>,
}

struct OfflineData {
    number_of_channels: u32,
    length: u32,
    rendering_started: bool,
}

pub(crate) struct ContextData {
    sample_rate: f32,
    current_time: f64,
    state: &'static str,
    destination: ObjId,
    /// Scheduled `OscillatorNode` / `AudioBufferSourceNode` instances kept alive
    /// through their owning context until offline completion events are delivered.
    scheduled_sources: Vec<ObjId>,
    offline: Option<OfflineData>,
}

struct AudioParamData {
    ctx: ObjId,
    value: f64,
    default_value: f64,
    min_value: f64,
    max_value: f64,
    automation_rate: AutomationRate,
    fixed_k_rate: bool,
    clamp_nominal: bool,
    events: Vec<ParamEvent>,
    inputs: Vec<ObjId>,
}

enum NodeKind {
    Destination,
    Oscillator {
        frequency: ObjId,
        detune: ObjId,
        start_time: Option<f64>,
        stop_time: Option<f64>,
    },
    BufferSource {
        buffer: Option<ObjId>,
        buffer_was_set: bool,
        acquired_buffer: Option<Arc<BufferSnapshot>>,
        playback_rate: ObjId,
        detune: ObjId,
        start_time: Option<f64>,
        start_offset: f64,
        start_duration: Option<f64>,
        stop_time: Option<f64>,
    },
    Gain {
        gain: ObjId,
    },
    BiquadFilter {
        frequency: ObjId,
        detune: ObjId,
        q: ObjId,
        gain: ObjId,
    },
    DynamicsCompressor {
        threshold: ObjId,
        knee: ObjId,
        ratio: ObjId,
        attack: ObjId,
        release: ObjId,
    },
    Analyser,
    Unsupported,
}

struct AudioNodeData {
    ctx: ObjId,
    kind: NodeKind,
    num_inputs: u32,
    num_outputs: u32,
    channel_count: u32,
    max_channel_count: u32,
    channel_count_mode: ChannelCountMode,
    channel_interpretation: ChannelInterpretation,
    outputs: Vec<ObjId>,
    param_outputs: Vec<ObjId>,
    inputs: Vec<ObjId>,
}

impl AudioNodeData {
    fn param_ids(&self) -> Vec<ObjId> {
        match self.kind {
            NodeKind::Oscillator {
                frequency, detune, ..
            } => vec![frequency, detune],
            NodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => vec![playback_rate, detune],
            NodeKind::Gain { gain } => vec![gain],
            NodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
            } => vec![frequency, detune, q, gain],
            NodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => vec![threshold, knee, ratio, attack, release],
            NodeKind::Destination | NodeKind::Analyser | NodeKind::Unsupported => Vec::new(),
        }
    }
}

struct PendingRender {
    ctx: ObjId,
    buffer: ObjId,
    promise: ObjId,
    ended_sources: Vec<(f64, ObjId)>,
}

enum AudioEventKind {
    StateChange,
    Complete { buffer: ObjId },
}

struct PendingAudioEvent {
    id: u64,
    ctx: ObjId,
    kind: AudioEventKind,
}

#[derive(Default)]
pub(crate) struct State {
    buffers: HashMap<ObjId, AudioBufferData>,
    contexts: HashMap<ObjId, ContextData>,
    nodes: HashMap<ObjId, AudioNodeData>,
    params: HashMap<ObjId, AudioParamData>,
    pending_renders: VecDeque<PendingRender>,
    active_renders: Vec<PendingRender>,
    pending_events: VecDeque<PendingAudioEvent>,
    active_events: Vec<PendingAudioEvent>,
    next_event_id: u64,
}

impl State {
    pub(crate) fn busy(&self) -> bool {
        !self.pending_events.is_empty()
    }

    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        for r in self.pending_renders.iter().chain(self.active_renders.iter()) {
            mark(r.ctx);
            mark(r.buffer);
            mark(r.promise);
            for &(_, src_id) in &r.ended_sources {
                mark(src_id);
            }
        }
        for ev in self.pending_events.iter().chain(self.active_events.iter()) {
            mark(ev.ctx);
            if let AudioEventKind::Complete { buffer } = ev.kind {
                mark(buffer);
            }
        }
    }

    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.buffers
            .keys()
            .copied()
            .chain(self.contexts.keys().copied())
            .chain(self.nodes.keys().copied())
            .chain(self.params.keys().copied())
    }

    pub(crate) fn edges(&self, id: ObjId) -> Vec<ObjId> {
        let mut out = Vec::new();
        if let Some(buf) = self.buffers.get(&id) {
            out.extend_from_slice(&buf.channels);
        }
        if let Some(ctx) = self.contexts.get(&id) {
            out.push(ctx.destination);
            out.extend_from_slice(&ctx.scheduled_sources);
        }
        if let Some(node) = self.nodes.get(&id) {
            out.push(node.ctx);
            out.extend_from_slice(&node.outputs);
            out.extend_from_slice(&node.param_outputs);
            out.extend_from_slice(&node.inputs);
            out.extend(node.param_ids());
            if let NodeKind::BufferSource {
                buffer: Some(buf_id),
                ..
            } = node.kind
            {
                out.push(buf_id);
            }
        }
        if let Some(param) = self.params.get(&id) {
            out.push(param.ctx);
            out.extend_from_slice(&param.inputs);
        }
        out
    }

    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        let is_live = |id: &ObjId| marked.get(id.0) == Some(&true);
        self.buffers.retain(|id, _| is_live(id));
        self.contexts.retain(|id, _| is_live(id));
        for ctx in self.contexts.values_mut() {
            ctx.scheduled_sources.retain(is_live);
        }
        self.nodes.retain(|id, _| is_live(id));
        for node in self.nodes.values_mut() {
            node.outputs.retain(is_live);
            node.param_outputs.retain(is_live);
            node.inputs.retain(is_live);
        }
        self.params.retain(|id, _| is_live(id));
        for param in self.params.values_mut() {
            param.inputs.retain(is_live);
        }
    }
}

fn validate_audio_params(
    rt: &mut JsRuntime,
    channels_val: Option<&JsVal>,
    default_channels: Option<u32>,
    length_val: &JsVal,
    rate_val: &JsVal,
) -> Result<(u32, u32, f32), JsVal> {
    let channels = match channels_val {
        Some(v) if !matches!(v, JsVal::Undefined) => {
            let n = rt.number_checked(v)?;
            if !n.is_finite() || n < 1.0 || n > f64::from(MAX_AUDIO_CHANNELS) {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
            n.trunc() as u32
        }
        _ => match default_channels {
            Some(c) => c,
            None => return Err(rt.throw_str("TypeError: Missing required 'numberOfChannels'")),
        },
    };

    if matches!(length_val, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: Missing required 'length'"));
    }
    let length_num = rt.number_checked(length_val)?;
    if !length_num.is_finite() || length_num < 1.0 {
        return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
    }
    if length_num > u32::MAX as f64 {
        return Err(rt.throw_str("RangeError: AudioBuffer length exceeds maximum"));
    }
    let length = length_num.trunc() as u32;

    if matches!(rate_val, JsVal::Undefined) {
        return Err(rt.throw_str("TypeError: Missing required 'sampleRate'"));
    }
    let rate_num = rt.number_checked(rate_val)?;
    if !rate_num.is_finite() {
        return Err(rt.throw_str("TypeError: Non-finite 'sampleRate'"));
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate_num) {
        return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
    }
    let total_bytes = u64::from(channels)
        .saturating_mul(u64::from(length))
        .saturating_mul(4);
    if total_bytes > MAX_AUDIO_BUFFER_BYTES {
        return Err(rt.throw_str("RangeError: AudioBuffer allocation exceeds memory limit"));
    }
    Ok((channels, length, rate_num as f32))
}

fn alloc_audio_buffer(
    rt: &mut JsRuntime,
    target: Option<ObjId>,
    channels: u32,
    length: u32,
    sample_rate: f32,
    rendered: Option<&[Vec<f32>]>,
) -> ObjId {
    let buf = match target {
        Some(id) => id,
        None => {
            let proto = rt.dom_interfaces.get("AudioBuffer").copied();
            rt.alloc_obj(proto, ObjectKind::Ordinary)
        }
    };
    let f32_proto = rt
        .dom_interfaces
        .get("Float32Array")
        .copied()
        .unwrap_or(rt.typed_array_proto);
    let byte_len = (length as usize) * 4;
    let mut channel_arrays = Vec::with_capacity(channels as usize);
    for ch_idx in 0..(channels as usize) {
        let mut bytes = vec![0u8; byte_len];
        if let Some(samples) = rendered.and_then(|all| all.get(ch_idx)) {
            for (slot, &sample) in bytes.chunks_exact_mut(4).zip(samples.iter()) {
                slot.copy_from_slice(&sample.to_le_bytes());
            }
        }
        let ta = rt.alloc_obj(
            Some(f32_proto),
            ObjectKind::TypedArray {
                kind: TypedKind::Float32,
                view: BufferView::fixed(bytes),
            },
        );
        channel_arrays.push(ta);
    }
    rt.web_audio.buffers.insert(
        buf,
        AudioBufferData {
            channels: channel_arrays,
            length,
            sample_rate,
            exposed_channel_data: false,
            cached_snapshot: None,
        },
    );
    buf
}

fn require_audio_buffer(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.web_audio.buffers.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_context(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.web_audio.contexts.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_realtime_context(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt
            .web_audio
            .contexts
            .get(id)
            .is_some_and(|c| c.offline.is_none())
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_offline_context(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt
            .web_audio
            .contexts
            .get(id)
            .is_some_and(|c| c.offline.is_some())
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_node(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.web_audio.nodes.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn require_param(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    if let JsVal::Object(id) = this
        && rt.web_audio.params.contains_key(id)
    {
        return Ok(*id);
    }
    Err(rt.throw_str("TypeError: Illegal invocation"))
}

fn copy_channel(
    rt: &mut JsRuntime,
    this: &JsVal,
    args: &[JsVal],
    from_channel: bool,
) -> Result<JsVal, JsVal> {
    let buf_id = require_audio_buffer(rt, this)?;
    if args.len() < 2 {
        return Err(rt.throw_str(
            "TypeError: Failed to execute channel copy on 'AudioBuffer': 2 arguments required.",
        ));
    }
    let JsVal::Object(other_id) = args[0] else {
        return Err(rt.throw_str("TypeError: Expected a Float32Array"));
    };
    let Some((kind, other_storage, other_offset, other_len)) = rt.typed_info(other_id) else {
        return Err(rt.throw_str("TypeError: Expected a non-detached Float32Array"));
    };
    if kind != TypedKind::Float32 || other_storage.is_shared() {
        return Err(rt.throw_str("TypeError: Expected a non-shared Float32Array"));
    }
    if from_channel {
        rt.require_mutable(&other_storage)?;
    }
    let ch_num = integer_bits(rt.number_checked(&args[1])?) as usize;
    let buf_offset = match args.get(2) {
        Some(v) if !matches!(v, JsVal::Undefined) => integer_bits(rt.number_checked(v)?) as usize,
        _ => 0,
    };
    let (ch_ta, buf_len) = {
        let data = &rt.web_audio.buffers[&buf_id];
        let Some(&ch_ta) = data.channels.get(ch_num) else {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        };
        (ch_ta, data.length as usize)
    };
    let Some((_, ch_storage, ch_offset, ch_len)) = rt.typed_info(ch_ta) else {
        return Err(rt.throw_str("TypeError: Channel buffer is detached"));
    };
    let avail = buf_len.min(ch_len).saturating_sub(buf_offset);
    let count = other_len.min(avail);
    if count == 0 {
        return Ok(JsVal::Undefined);
    }
    let byte_count = count * 4;
    let ch_byte_start = ch_offset + buf_offset * 4;
    if from_channel {
        let bytes = ch_storage.copy(ch_byte_start..ch_byte_start + byte_count);
        other_storage.write(other_offset, &bytes);
    } else {
        rt.require_mutable(&ch_storage)?;
        let bytes = other_storage.copy(other_offset..other_offset + byte_count);
        ch_storage.write(ch_byte_start, &bytes);
        if let Some(data) = rt.web_audio.buffers.get_mut(&buf_id) {
            data.cached_snapshot = None;
        }
    }
    Ok(JsVal::Undefined)
}

fn read_finite_arg(rt: &mut JsRuntime, args: &[JsVal], idx: usize, name: &str) -> Result<f64, JsVal> {
    let Some(val) = args.get(idx) else {
        return Err(rt.throw_str(format!("TypeError: Missing required argument '{name}'")));
    };
    let n = rt.number_checked(val)?;
    if !n.is_finite() {
        return Err(rt.throw_str(format!("TypeError: Non-finite '{name}'")));
    }
    Ok(n)
}

fn read_non_negative_time(rt: &mut JsRuntime, args: &[JsVal], idx: usize, name: &str) -> Result<f64, JsVal> {
    let n = read_finite_arg(rt, args, idx, name)?;
    if n < 0.0 {
        return Err(rt.throw_str(format!("RangeError: '{name}' must be non-negative")));
    }
    Ok(n)
}

#[inline]
fn curve_effective_end(start_time: f64, duration: f64, cancel_time: Option<f64>) -> f64 {
    let full_end = start_time + duration;
    cancel_time.map_or(full_end, |ct| ct.min(full_end))
}

fn insert_param_event(rt: &mut JsRuntime, param_id: ObjId, ev: ParamEvent) -> Result<(), JsVal> {
    let overlap = {
        let events = &rt.web_audio.params[&param_id].events;
        match &ev {
            ParamEvent::SetValueCurve {
                start_time: new_start,
                duration: new_dur,
                cancel_time: new_cancel,
                ..
            } => {
                let new_end = curve_effective_end(*new_start, *new_dur, *new_cancel);
                events.iter().any(|existing| match existing {
                    ParamEvent::SetValueCurve {
                        start_time: ex_start,
                        duration: ex_dur,
                        cancel_time: ex_cancel,
                        ..
                    } => {
                        let ex_end = curve_effective_end(*ex_start, *ex_dur, *ex_cancel);
                        *new_start < ex_end && *ex_start < new_end
                    }
                    _ => {
                        let ex_t = existing.time();
                        *new_start < ex_t && ex_t < new_end
                    }
                })
            }
            _ => {
                let t = ev.time();
                events.iter().any(|existing| match existing {
                    ParamEvent::SetValueCurve {
                        start_time: ex_start,
                        duration: ex_dur,
                        cancel_time: ex_cancel,
                        ..
                    } => {
                        let ex_end = curve_effective_end(*ex_start, *ex_dur, *ex_cancel);
                        *ex_start <= t && t < ex_end
                    }
                    _ => false,
                })
            }
        }
    };
    if overlap {
        return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
    }
    let events = &mut rt.web_audio.params.get_mut(&param_id).unwrap().events;
    let t = ev.time();
    let pos = events.partition_point(|existing| existing.time() <= t);
    // Preserve earlier interleaved events at the same timestamp (so e.g.
    // `setValueAtTime(0, 1); linearRamp(2, 1); setValueAtTime(3, 1)` keeps
    // `SetValue(1, 0)` ahead of `LinearRamp(1, 2)` and does not ramp before t=1),
    // while still coalescing directly adjacent same-kind SetValue/ramp events at `t`.
    if pos > 0 && events[pos - 1].time() == t {
        let replace_adjacent = matches!(
            (&events[pos - 1], &ev),
            (ParamEvent::SetValue { .. }, ParamEvent::SetValue { .. })
                | (ParamEvent::LinearRamp { .. }, ParamEvent::LinearRamp { .. })
                | (
                    ParamEvent::ExponentialRamp { .. },
                    ParamEvent::ExponentialRamp { .. }
                )
        );
        if replace_adjacent {
            events[pos - 1] = ev;
            return Ok(());
        }
    }
    if events.len() >= MAX_PARAM_EVENTS {
        return Err(rt.throw_str("RangeError: AudioParam automation event limit exceeded"));
    }
    events.insert(pos, ev);
    Ok(())
}

fn param_base_value(rt: &JsRuntime, param_id: ObjId) -> f64 {
    rt.web_audio.params.get(&param_id).map_or(0.0, |p| p.value)
}

#[allow(clippy::too_many_arguments)]
fn make_audio_param(
    rt: &mut JsRuntime,
    ctx_id: ObjId,
    value: f64,
    min: f64,
    max: f64,
    automation_rate: AutomationRate,
    fixed_k_rate: bool,
    clamp_nominal: bool,
) -> ObjId {
    let proto = rt.dom_interfaces.get("AudioParam").copied();
    let param = rt.alloc_obj(proto, ObjectKind::Ordinary);
    rt.web_audio.params.insert(
        param,
        AudioParamData {
            ctx: ctx_id,
            value,
            default_value: value,
            min_value: min,
            max_value: max,
            automation_rate,
            fixed_k_rate,
            clamp_nominal,
            events: Vec::new(),
            inputs: Vec::new(),
        },
    );
    param
}

fn make_audio_node(rt: &mut JsRuntime, ctx_id: ObjId, method: &str) -> ObjId {
    make_audio_node_into(rt, None, ctx_id, method)
}

fn make_audio_node_into(
    rt: &mut JsRuntime,
    target: Option<ObjId>,
    ctx_id: ObjId,
    method: &str,
) -> ObjId {
    let nyquist = rt
        .web_audio
        .contexts
        .get(&ctx_id)
        .map_or(24_000.0, |c| f64::from(c.sample_rate) * 0.5);
    let flt_max = f64::from(f32::MAX);
    let (iface, kind, num_inputs, num_outputs) = match method {
        "createGain" => {
            let gain = make_audio_param(
                rt,
                ctx_id,
                1.0,
                -flt_max,
                flt_max,
                AutomationRate::ARate,
                false,
                true,
            );
            ("GainNode", NodeKind::Gain { gain }, 1.0, 1.0)
        }
        "createAnalyser" => ("AnalyserNode", NodeKind::Analyser, 1.0, 1.0),
        "createBufferSource" => {
            let playback_rate = make_audio_param(
                rt,
                ctx_id,
                1.0,
                -flt_max,
                flt_max,
                AutomationRate::KRate,
                true,
                false,
            );
            let detune = make_audio_param(
                rt,
                ctx_id,
                0.0,
                -flt_max,
                flt_max,
                AutomationRate::KRate,
                true,
                false,
            );
            (
                "AudioBufferSourceNode",
                NodeKind::BufferSource {
                    buffer: None,
                    buffer_was_set: false,
                    acquired_buffer: None,
                    playback_rate,
                    detune,
                    start_time: None,
                    start_offset: 0.0,
                    start_duration: None,
                    stop_time: None,
                },
                0.0,
                1.0,
            )
        }
        "createOscillator" => {
            let frequency = make_audio_param(
                rt,
                ctx_id,
                440.0,
                -nyquist,
                nyquist,
                AutomationRate::ARate,
                false,
                false,
            );
            let detune = make_audio_param(
                rt,
                ctx_id,
                0.0,
                -153600.0,
                153600.0,
                AutomationRate::ARate,
                false,
                false,
            );
            (
                "OscillatorNode",
                NodeKind::Oscillator {
                    frequency,
                    detune,
                    start_time: None,
                    stop_time: None,
                },
                0.0,
                1.0,
            )
        }
        "createBiquadFilter" => {
            let frequency = make_audio_param(
                rt,
                ctx_id,
                350.0,
                0.0,
                nyquist,
                AutomationRate::ARate,
                false,
                false,
            );
            let detune = make_audio_param(
                rt,
                ctx_id,
                0.0,
                -153600.0,
                153600.0,
                AutomationRate::ARate,
                false,
                false,
            );
            let q = make_audio_param(
                rt,
                ctx_id,
                1.0,
                -flt_max,
                flt_max,
                AutomationRate::ARate,
                false,
                true,
            );
            let biquad_gain_max = 40.0 * flt_max.log10();
            let gain = make_audio_param(
                rt,
                ctx_id,
                0.0,
                -flt_max,
                biquad_gain_max,
                AutomationRate::ARate,
                false,
                true,
            );
            (
                "BiquadFilterNode",
                NodeKind::BiquadFilter {
                    frequency,
                    detune,
                    q,
                    gain,
                },
                1.0,
                1.0,
            )
        }
        "createDynamicsCompressor" => {
            let threshold = make_audio_param(
                rt,
                ctx_id,
                -24.0,
                -100.0,
                0.0,
                AutomationRate::KRate,
                true,
                true,
            );
            let knee = make_audio_param(
                rt,
                ctx_id,
                30.0,
                0.0,
                40.0,
                AutomationRate::KRate,
                true,
                true,
            );
            let ratio = make_audio_param(
                rt,
                ctx_id,
                12.0,
                1.0,
                20.0,
                AutomationRate::KRate,
                true,
                true,
            );
            let attack = make_audio_param(
                rt,
                ctx_id,
                0.003,
                0.0,
                1.0,
                AutomationRate::KRate,
                true,
                true,
            );
            let release = make_audio_param(
                rt,
                ctx_id,
                0.25,
                0.0,
                1.0,
                AutomationRate::KRate,
                true,
                true,
            );
            (
                "DynamicsCompressorNode",
                NodeKind::DynamicsCompressor {
                    threshold,
                    knee,
                    ratio,
                    attack,
                    release,
                },
                1.0,
                1.0,
            )
        }
        "createMediaStreamSource" | "createMediaElementSource" => {
            ("AudioNode", NodeKind::Unsupported, 0.0, 1.0)
        }
        _ => ("AudioNode", NodeKind::Unsupported, 1.0, 1.0),
    };

    let proto = rt
        .dom_interfaces
        .get(iface)
        .or_else(|| rt.dom_interfaces.get("AudioNode"))
        .copied();
    let node = target.unwrap_or_else(|| rt.alloc_obj(proto, ObjectKind::Ordinary));
    rt.set_prop_raw(node, "context", JsVal::Object(ctx_id));
    rt.set_prop_raw(node, "numberOfInputs", JsVal::Number(num_inputs));
    rt.set_prop_raw(node, "numberOfOutputs", JsVal::Number(num_outputs));
    let default_mode = if matches!(kind, NodeKind::DynamicsCompressor { .. }) {
        ChannelCountMode::ClampedMax
    } else {
        ChannelCountMode::Max
    };

    match kind {
        NodeKind::Gain { gain } => {
            rt.set_prop_raw(node, "gain", JsVal::Object(gain));
        }
        NodeKind::Analyser => {
            rt.set_prop_raw(node, "fftSize", JsVal::Number(2048.0));
            rt.set_prop_raw(node, "frequencyBinCount", JsVal::Number(1024.0));
            rt.set_prop_raw(node, "minDecibels", JsVal::Number(-100.0));
            rt.set_prop_raw(node, "maxDecibels", JsVal::Number(-30.0));
            rt.set_prop_raw(node, "smoothingTimeConstant", JsVal::Number(0.8));
            rt.set_native_method(node, "getByteTimeDomainData", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "getByteFrequencyData", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "getFloatTimeDomainData", |_, _, _| Ok(JsVal::Undefined));
            rt.set_native_method(node, "getFloatFrequencyData", |_, _, _| Ok(JsVal::Undefined));
        }
        NodeKind::BufferSource {
            playback_rate,
            detune,
            ..
        } => {
            rt.set_prop_raw(node, "loop", JsVal::Bool(false));
            rt.set_prop_raw(node, "loopStart", JsVal::Number(0.0));
            rt.set_prop_raw(node, "loopEnd", JsVal::Number(0.0));
            rt.set_prop_raw(node, "playbackRate", JsVal::Object(playback_rate));
            rt.set_prop_raw(node, "detune", JsVal::Object(detune));
            rt.set_prop_raw(node, "onended", JsVal::Null);
        }
        NodeKind::Oscillator {
            frequency, detune, ..
        } => {
            rt.set_prop_raw(node, "type", JsVal::str("sine"));
            rt.set_prop_raw(node, "frequency", JsVal::Object(frequency));
            rt.set_prop_raw(node, "detune", JsVal::Object(detune));
            rt.set_prop_raw(node, "onended", JsVal::Null);
        }
        NodeKind::BiquadFilter {
            frequency,
            detune,
            q,
            gain,
        } => {
            rt.set_prop_raw(node, "type", JsVal::str("lowpass"));
            rt.set_prop_raw(node, "frequency", JsVal::Object(frequency));
            rt.set_prop_raw(node, "detune", JsVal::Object(detune));
            rt.set_prop_raw(node, "Q", JsVal::Object(q));
            rt.set_prop_raw(node, "gain", JsVal::Object(gain));
        }
        NodeKind::DynamicsCompressor {
            threshold,
            knee,
            ratio,
            attack,
            release,
        } => {
            rt.set_prop_raw(node, "threshold", JsVal::Object(threshold));
            rt.set_prop_raw(node, "knee", JsVal::Object(knee));
            rt.set_prop_raw(node, "ratio", JsVal::Object(ratio));
            rt.set_prop_raw(node, "attack", JsVal::Object(attack));
            rt.set_prop_raw(node, "release", JsVal::Object(release));
            rt.set_prop_raw(node, "reduction", JsVal::Number(0.0));
        }
        NodeKind::Destination | NodeKind::Unsupported => {}
    }

    rt.web_audio.nodes.insert(
        node,
        AudioNodeData {
            ctx: ctx_id,
            kind,
            num_inputs: num_inputs as u32,
            num_outputs: num_outputs as u32,
            channel_count: 2,
            max_channel_count: MAX_AUDIO_CHANNELS,
            channel_count_mode: default_mode,
            channel_interpretation: ChannelInterpretation::Speakers,
            outputs: Vec::new(),
            param_outputs: Vec::new(),
            inputs: Vec::new(),
        },
    );
    node
}

#[derive(Default)]
struct ParsedNodeOptions {
    channel_count: Option<u32>,
    channel_count_mode: Option<ChannelCountMode>,
    channel_interpretation: Option<ChannelInterpretation>,
}

fn parse_node_ctor_args(
    rt: &mut JsRuntime,
    name: &str,
    this: &JsVal,
    args: &[JsVal],
) -> Result<(ObjId, ObjId, Option<JsVal>), JsVal> {
    let JsVal::Object(id) = *this else {
        return Err(rt.throw_str(format!("TypeError: {name} requires new")));
    };
    if id == rt.global_obj {
        return Err(rt.throw_str(format!("TypeError: {name} requires new")));
    }
    let Some(ctx_arg) = args.first() else {
        return Err(rt.throw_str(format!(
            "TypeError: Failed to construct '{name}': 1 argument required."
        )));
    };
    let ctx_id = require_context(rt, ctx_arg).map_err(|_| {
        rt.throw_str(format!(
            "TypeError: Failed to construct '{name}': parameter 1 is not of type 'BaseAudioContext'."
        ))
    })?;
    let opts = match args.get(1) {
        None | Some(JsVal::Undefined) | Some(JsVal::Null) => None,
        Some(o @ JsVal::Object(_)) => Some(o.clone()),
        Some(_) => {
            return Err(rt.throw_str(format!(
                "TypeError: Failed to construct '{name}': parameter 2 is not an object."
            )));
        }
    };
    Ok((id, ctx_id, opts))
}

fn read_opt_finite(rt: &mut JsRuntime, opts: Option<&JsVal>, key: &str) -> Result<Option<f64>, JsVal> {
    let Some(o) = opts else {
        return Ok(None);
    };
    let val = rt.get_prop(o, key)?;
    if matches!(val, JsVal::Undefined) {
        return Ok(None);
    }
    let n = rt.number_checked(&val)?;
    if !n.is_finite() {
        return Err(rt.throw_str(format!("TypeError: Non-finite '{key}'")));
    }
    Ok(Some(n))
}

fn parse_audio_node_options(
    rt: &mut JsRuntime,
    opts: Option<&JsVal>,
    is_comp: bool,
) -> Result<ParsedNodeOptions, JsVal> {
    let Some(o) = opts else {
        return Ok(ParsedNodeOptions::default());
    };
    let mut parsed = ParsedNodeOptions::default();
    let ch_val = rt.get_prop(o, "channelCount")?;
    if !matches!(ch_val, JsVal::Undefined) {
        let n = integer_bits(rt.number_checked(&ch_val)?);
        if n == 0 || n > MAX_AUDIO_CHANNELS || (is_comp && n > 2) {
            return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
        }
        parsed.channel_count = Some(n);
    }
    let mode_val = rt.get_prop(o, "channelCountMode")?;
    if !matches!(mode_val, JsVal::Undefined) {
        let text = rt.checked_text(&mode_val)?;
        let mode = match &*text {
            "max" => {
                if is_comp {
                    return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
                }
                ChannelCountMode::Max
            }
            "clamped-max" => ChannelCountMode::ClampedMax,
            "explicit" => ChannelCountMode::Explicit,
            _ => {
                return Err(rt.throw_str(format!(
                    "TypeError: Invalid channelCountMode '{text}'"
                )));
            }
        };
        parsed.channel_count_mode = Some(mode);
    }
    let interp_val = rt.get_prop(o, "channelInterpretation")?;
    if !matches!(interp_val, JsVal::Undefined) {
        let text = rt.checked_text(&interp_val)?;
        let interp = match &*text {
            "speakers" => ChannelInterpretation::Speakers,
            "discrete" => ChannelInterpretation::Discrete,
            _ => {
                return Err(rt.throw_str(format!(
                    "TypeError: Invalid channelInterpretation '{text}'"
                )));
            }
        };
        parsed.channel_interpretation = Some(interp);
    }
    Ok(parsed)
}

fn apply_parsed_node_options(rt: &mut JsRuntime, node_id: ObjId, parsed: ParsedNodeOptions) {
    if let Some(node) = rt.web_audio.nodes.get_mut(&node_id) {
        if let Some(ch) = parsed.channel_count {
            node.channel_count = ch;
        }
        if let Some(mode) = parsed.channel_count_mode {
            node.channel_count_mode = mode;
        }
        if let Some(interp) = parsed.channel_interpretation {
            node.channel_interpretation = interp;
        }
    }
}

fn set_initial_param_value(rt: &mut JsRuntime, param_id: ObjId, value: Option<f64>) {
    if let Some(v) = value
        && let Some(p) = rt.web_audio.params.get_mut(&param_id)
    {
        p.value = v;
    }
}

fn make_destination(rt: &mut JsRuntime, ctx_id: ObjId, max_channels: u32) -> ObjId {
    let proto = rt
        .dom_interfaces
        .get("AudioDestinationNode")
        .or_else(|| rt.dom_interfaces.get("AudioNode"))
        .copied();
    let dest = rt.alloc_obj(proto, ObjectKind::Ordinary);
    rt.set_prop_raw(dest, "context", JsVal::Object(ctx_id));
    rt.set_prop_raw(dest, "maxChannelCount", JsVal::Number(max_channels as f64));
    rt.set_prop_raw(dest, "numberOfInputs", JsVal::Number(1.0));
    rt.set_prop_raw(dest, "numberOfOutputs", JsVal::Number(0.0));
    rt.web_audio.nodes.insert(
        dest,
        AudioNodeData {
            ctx: ctx_id,
            kind: NodeKind::Destination,
            num_inputs: 1,
            num_outputs: 0,
            channel_count: max_channels.max(1),
            max_channel_count: max_channels.max(1),
            channel_count_mode: ChannelCountMode::Explicit,
            channel_interpretation: ChannelInterpretation::Speakers,
            outputs: Vec::new(),
            param_outputs: Vec::new(),
            inputs: Vec::new(),
        },
    );
    dest
}

fn snapshot_param(rt: &JsRuntime, param_id: ObjId) -> ParamSnapshot {
    let base_value = param_base_value(rt, param_id);
    if let Some(p) = rt.web_audio.params.get(&param_id) {
        ParamSnapshot {
            base_value,
            default_value: p.default_value,
            clamp_range: p.clamp_nominal.then_some((p.min_value, p.max_value)),
            automation_rate: p.automation_rate,
            events: p.events.clone(),
            mod_inputs: p.inputs.clone(),
        }
    } else {
        ParamSnapshot {
            base_value,
            default_value: base_value,
            clamp_range: None,
            automation_rate: AutomationRate::ARate,
            events: Vec::new(),
            mod_inputs: Vec::new(),
        }
    }
}

fn buffer_matches_snapshot(rt: &JsRuntime, buf_id: ObjId, snap: &BufferSnapshot) -> bool {
    let Some(data) = rt.web_audio.buffers.get(&buf_id) else {
        return false;
    };
    if data.channels.len() != snap.channels.len()
        || f64::from(data.sample_rate) != snap.sample_rate
    {
        return false;
    }
    for (&ta_id, expected) in data.channels.iter().zip(snap.channels.iter()) {
        let Some((_, storage, offset, len)) = rt.typed_info(ta_id) else {
            return false;
        };
        if len != expected.len() {
            return false;
        }
        let raw = storage.borrow();
        let slice = &raw[offset..offset + len * 4];
        for (chunk, &sample) in slice.chunks_exact(4).zip(expected.iter()) {
            if chunk != sample.to_le_bytes() {
                return false;
            }
        }
    }
    true
}

fn snapshot_buffer(rt: &JsRuntime, buf_id: ObjId) -> Option<BufferSnapshot> {
    let data = rt.web_audio.buffers.get(&buf_id)?;
    let mut channels = Vec::with_capacity(data.channels.len());
    for &ta_id in &data.channels {
        let (_, storage, offset, len) = rt.typed_info(ta_id)?;
        let bytes = storage.copy(offset..offset + len * 4);
        let mut samples = Vec::with_capacity(len);
        for chunk in bytes.chunks_exact(4) {
            samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        channels.push(samples);
    }
    Some(BufferSnapshot {
        channels,
        sample_rate: f64::from(data.sample_rate),
    })
}

fn alloc_channel_arrays_from_snapshot(
    rt: &mut JsRuntime,
    buf_realm: u16,
    snap: &BufferSnapshot,
) -> Vec<ObjId> {
    rt.with_realm(buf_realm, |rt| {
        let f32_proto = rt
            .dom_interfaces
            .get("Float32Array")
            .copied()
            .unwrap_or(rt.typed_array_proto);
        let mut out = Vec::with_capacity(snap.channels.len());
        for samples in &snap.channels {
            let mut bytes = vec![0u8; samples.len() * 4];
            for (slot, &sample) in bytes.chunks_exact_mut(4).zip(samples.iter()) {
                slot.copy_from_slice(&sample.to_le_bytes());
            }
            let ta = rt.alloc_obj(
                Some(f32_proto),
                ObjectKind::TypedArray {
                    kind: TypedKind::Float32,
                    view: BufferView::fixed(bytes),
                },
            );
            out.push(ta);
        }
        out
    })
}

/// Acquires immutable playback contents for `buf_id` per W3C Web Audio §1.25.2
/// (`#acquire-the-content`): detaches any previously exposed `getChannelData()`
/// channel views, attaches fresh replacement storage copied from the snapshot,
/// and shares an `Arc<BufferSnapshot>` across unmodified acquisitions.
fn acquire_buffer_snapshot(rt: &mut JsRuntime, buf_id: ObjId) -> Option<Arc<BufferSnapshot>> {
    let (existing, exposed, old_channels) = {
        let data = rt.web_audio.buffers.get(&buf_id)?;
        (
            data.cached_snapshot.as_ref().map(Arc::clone),
            data.exposed_channel_data,
            data.channels.clone(),
        )
    };
    if !exposed
        && let Some(snap) = existing
    {
        return Some(snap);
    }
    let snap = match existing {
        Some(prev) if buffer_matches_snapshot(rt, buf_id, &prev) => prev,
        _ => Arc::new(snapshot_buffer(rt, buf_id)?),
    };
    if exposed {
        let buf_realm = rt.heap[buf_id.0].realm;
        for &old_ta in &old_channels {
            let storage = match &rt.heap[old_ta.0].kind {
                ObjectKind::TypedArray { view, .. } => Some(view.buffer.clone()),
                _ => None,
            };
            if let Some(storage) = storage {
                let ta_realm = rt.heap[old_ta.0].realm;
                let ab_id = rt.with_realm(ta_realm, |rt| {
                    rt.alloc_obj(None, ObjectKind::ArrayBuffer(storage))
                });
                rt.detach_array_buffer(ab_id);
            }
        }
        let replacement = alloc_channel_arrays_from_snapshot(rt, buf_realm, &snap);
        if let Some(data) = rt.web_audio.buffers.get_mut(&buf_id) {
            data.channels = replacement;
            data.exposed_channel_data = false;
            data.cached_snapshot = Some(Arc::clone(&snap));
        }
    } else if let Some(data) = rt.web_audio.buffers.get_mut(&buf_id) {
        data.cached_snapshot = Some(Arc::clone(&snap));
    }
    Some(snap)
}

fn read_prop_string(rt: &JsRuntime, id: ObjId, key: &str, default: &str) -> String {
    match rt.heap[id.0].props.get(key).map(|s| &s.value) {
        Some(JsVal::Str(s)) => s.to_string(),
        _ => default.to_owned(),
    }
}

fn read_prop_f64(rt: &JsRuntime, id: ObjId, key: &str, default: f64) -> f64 {
    rt.heap[id.0]
        .props
        .get(key)
        .map(|s| s.value.to_number())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn read_prop_bool(rt: &JsRuntime, id: ObjId, key: &str) -> bool {
    rt.heap[id.0]
        .props
        .get(key)
        .is_some_and(|s| s.value.to_bool())
}

fn build_and_render_offline_graph(
    rt: &mut JsRuntime,
    ctx_id: ObjId,
    destination: ObjId,
    channels: u32,
    length: u32,
    sample_rate: f32,
) -> Result<(Vec<Vec<f32>>, Vec<(f64, ObjId)>), JsVal> {
    // Discover all upstream nodes reachable from `destination` (including AudioParam modulators),
    // as well as started `AudioBufferSourceNode`s on this context that have connected
    // `playbackRate` or `detune` modulators so their `ended` times reflect real modulation.
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(destination);
    queue.push_back(destination);
    let modulated_sources: Vec<ObjId> = rt
        .web_audio
        .nodes
        .iter()
        .filter_map(|(&id, node)| {
            if node.ctx != ctx_id {
                return None;
            }
            if let NodeKind::BufferSource {
                playback_rate,
                detune,
                start_time: Some(_),
                ..
            } = &node.kind
            {
                let has_mod = rt
                    .web_audio
                    .params
                    .get(playback_rate)
                    .is_some_and(|p| !p.inputs.is_empty())
                    || rt
                        .web_audio
                        .params
                        .get(detune)
                        .is_some_and(|p| !p.inputs.is_empty());
                if has_mod {
                    return Some(id);
                }
            }
            None
        })
        .collect();
    for src_id in modulated_sources {
        if visited.insert(src_id) {
            queue.push_back(src_id);
        }
    }

    let mut graph: HashMap<ObjId, GraphNode> = HashMap::new();
    let mut counted_snapshots: HashSet<*const BufferSnapshot> = HashSet::new();
    let mut snapshot_bytes: u64 = 0;
    while let Some(node_id) = queue.pop_front() {
        if graph.len() >= MAX_RENDER_NODES {
            return Err(rt.throw_str(
                "RangeError: OfflineAudioContext graph exceeds maximum supported node count",
            ));
        }
        let Some(node) = rt.web_audio.nodes.get(&node_id) else {
            continue;
        };
        let inputs = node.inputs.clone();
        let channel_config = ChannelConfig {
            count: node.channel_count.max(1) as usize,
            mode: node.channel_count_mode,
            interpretation: node.channel_interpretation,
        };
        let kind = match &node.kind {
            NodeKind::Destination => GraphNodeKind::Destination,
            &NodeKind::Oscillator {
                frequency,
                detune,
                start_time,
                stop_time,
            } => {
                let wf_str = read_prop_string(rt, node_id, "type", "sine");
                let waveform = match wf_str.as_str() {
                    "sine" => Waveform::Sine,
                    "square" => Waveform::Square,
                    "sawtooth" => Waveform::Sawtooth,
                    "triangle" => Waveform::Triangle,
                    _ => return Err(throw_dom_exception(rt, 9, "NotSupportedError")),
                };
                GraphNodeKind::Oscillator {
                    waveform,
                    start_time,
                    stop_time,
                    frequency: snapshot_param(rt, frequency),
                    detune: snapshot_param(rt, detune),
                }
            }
            NodeKind::BufferSource {
                acquired_buffer,
                playback_rate,
                detune,
                start_time,
                start_offset,
                start_duration,
                stop_time,
                ..
            } => {
                let buffer = if start_time.is_some() {
                    if let Some(snap) = acquired_buffer {
                        let ptr = Arc::as_ptr(snap);
                        if counted_snapshots.insert(ptr) {
                            let buf_bytes = (snap.channels.len() as u64)
                                .saturating_mul(
                                    snap.channels.first().map_or(0, Vec::len) as u64,
                                )
                                .saturating_mul(4);
                            if snapshot_bytes.saturating_add(buf_bytes) > MAX_RENDER_WORK_BYTES {
                                return Err(rt.throw_str(
                                    "RangeError: OfflineAudioContext source buffers exceed memory limit",
                                ));
                            }
                            snapshot_bytes = snapshot_bytes.saturating_add(buf_bytes);
                        }
                        Some(Arc::clone(snap))
                    } else {
                        None
                    }
                } else {
                    None
                };
                GraphNodeKind::BufferSource {
                    buffer,
                    loop_playback: read_prop_bool(rt, node_id, "loop"),
                    loop_start: read_prop_f64(rt, node_id, "loopStart", 0.0),
                    loop_end: read_prop_f64(rt, node_id, "loopEnd", 0.0),
                    start_time: *start_time,
                    start_offset: *start_offset,
                    start_duration: *start_duration,
                    stop_time: *stop_time,
                    playback_rate: snapshot_param(rt, *playback_rate),
                    detune: snapshot_param(rt, *detune),
                }
            }
            &NodeKind::Gain { gain } => GraphNodeKind::Gain {
                gain: snapshot_param(rt, gain),
            },
            &NodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
            } => {
                let ty_str = read_prop_string(rt, node_id, "type", "lowpass");
                let filter_type = match ty_str.as_str() {
                    "lowpass" => FilterType::Lowpass,
                    "highpass" => FilterType::Highpass,
                    "bandpass" => FilterType::Bandpass,
                    "lowshelf" => FilterType::Lowshelf,
                    "highshelf" => FilterType::Highshelf,
                    "peaking" => FilterType::Peaking,
                    "notch" => FilterType::Notch,
                    "allpass" => FilterType::Allpass,
                    _ => return Err(throw_dom_exception(rt, 9, "NotSupportedError")),
                };
                GraphNodeKind::BiquadFilter {
                    filter_type,
                    frequency: snapshot_param(rt, frequency),
                    detune: snapshot_param(rt, detune),
                    q: snapshot_param(rt, q),
                    gain: snapshot_param(rt, gain),
                }
            }
            &NodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => GraphNodeKind::DynamicsCompressor {
                threshold: snapshot_param(rt, threshold),
                knee: snapshot_param(rt, knee),
                ratio: snapshot_param(rt, ratio),
                attack: snapshot_param(rt, attack),
                release: snapshot_param(rt, release),
            },
            NodeKind::Analyser => GraphNodeKind::Analyser,
            NodeKind::Unsupported => {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
        };

        for &dep in &inputs {
            if visited.insert(dep) {
                queue.push_back(dep);
            }
        }
        let param_deps: Vec<ObjId> = match &kind {
            GraphNodeKind::Oscillator {
                frequency, detune, ..
            } => frequency
                .mod_inputs
                .iter()
                .chain(&detune.mod_inputs)
                .copied()
                .collect(),
            GraphNodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } => playback_rate
                .mod_inputs
                .iter()
                .chain(&detune.mod_inputs)
                .copied()
                .collect(),
            GraphNodeKind::Gain { gain } => gain.mod_inputs.clone(),
            GraphNodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
                ..
            } => frequency
                .mod_inputs
                .iter()
                .chain(&detune.mod_inputs)
                .chain(&q.mod_inputs)
                .chain(&gain.mod_inputs)
                .copied()
                .collect(),
            GraphNodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } => threshold
                .mod_inputs
                .iter()
                .chain(&knee.mod_inputs)
                .chain(&ratio.mod_inputs)
                .chain(&attack.mod_inputs)
                .chain(&release.mod_inputs)
                .copied()
                .collect(),
            GraphNodeKind::Destination | GraphNodeKind::Analyser => Vec::new(),
        };
        for dep in param_deps {
            if visited.insert(dep) {
                queue.push_back(dep);
            }
        }

        graph.insert(
            node_id,
            GraphNode {
                inputs,
                channel_config,
                kind,
            },
        );
    }

    let sr = f64::from(sample_rate);
    let output = render_graph(
        &graph,
        destination,
        channels as usize,
        length as usize,
        sr,
        snapshot_bytes,
    )
    .map_err(|msg| rt.throw_str(msg))?;
    for (comp_id, reduction) in output.compressor_reductions {
        rt.set_prop_raw(comp_id, "reduction", JsVal::Number(reduction));
    }

    let mut ended_sources = output.ended_sources;
    let render_dur = f64::from(length) / sr.max(1.0);
    // Also detect started sources belonging to this context that were not
    // evaluated by `render_graph` (e.g. disconnected or inside a silenced cycle).
    let extra_sources: Vec<(ObjId, NodeKind)> = rt
        .web_audio
        .nodes
        .iter()
        .filter(|(id, node)| node.ctx == ctx_id && !output.evaluated_nodes.contains(id))
        .filter_map(|(&id, node)| match &node.kind {
            &NodeKind::Oscillator {
                frequency,
                detune,
                start_time: Some(t0),
                stop_time,
            } => Some((
                id,
                NodeKind::Oscillator {
                    frequency,
                    detune,
                    start_time: Some(t0),
                    stop_time,
                },
            )),
            NodeKind::BufferSource {
                buffer,
                buffer_was_set,
                acquired_buffer,
                playback_rate,
                detune,
                start_time: Some(t0),
                start_offset,
                start_duration,
                stop_time,
            } => Some((
                id,
                NodeKind::BufferSource {
                    buffer: *buffer,
                    buffer_was_set: *buffer_was_set,
                    acquired_buffer: acquired_buffer.clone(),
                    playback_rate: *playback_rate,
                    detune: *detune,
                    start_time: Some(*t0),
                    start_offset: *start_offset,
                    start_duration: *start_duration,
                    stop_time: *stop_time,
                },
            )),
            _ => None,
        })
        .collect();

    for (node_id, kind) in extra_sources {
        match kind {
            NodeKind::Oscillator {
                stop_time: Some(t1),
                ..
            } => {
                let stop_sec = t1.max(0.0);
                if stop_sec * sr <= f64::from(length) + SAMPLE_TIME_EPS {
                    ended_sources.push((stop_sec.min(render_dur), node_id));
                }
            }
            NodeKind::BufferSource {
                buffer,
                acquired_buffer,
                playback_rate,
                detune,
                start_time: Some(t0),
                start_offset,
                start_duration,
                stop_time,
                ..
            } => {
                let buf_meta = if let Some(snap) = acquired_buffer {
                    Some((
                        snap.channels.first().map_or(0, Vec::len),
                        snap.sample_rate,
                    ))
                } else if let Some(buf_id) = buffer {
                    rt.web_audio
                        .buffers
                        .get(&buf_id)
                        .map(|b| (b.length as usize, f64::from(b.sample_rate)))
                } else {
                    None
                };
                let rate_snap = snapshot_param(rt, playback_rate);
                let detune_snap = snapshot_param(rt, detune);
                let empty_rendered = HashMap::new();
                if let Some(ended_at) = detect_buffer_source_ended(
                    buf_meta,
                    read_prop_bool(rt, node_id, "loop"),
                    read_prop_f64(rt, node_id, "loopStart", 0.0),
                    read_prop_f64(rt, node_id, "loopEnd", 0.0),
                    t0,
                    start_offset,
                    start_duration,
                    stop_time,
                    &rate_snap,
                    &detune_snap,
                    length as usize,
                    sr,
                    &empty_rendered,
                ) {
                    ended_sources.push((ended_at, node_id));
                }
            }
            _ => {}
        }
    }

    ended_sources.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.0.cmp(&b.1.0)));
    let mut seen_ended = HashSet::with_capacity(ended_sources.len());
    ended_sources.retain(|(_, id)| seen_ended.insert(*id));
    Ok((output.channels, ended_sources))
}

fn disconnect_all_outputs(rt: &mut JsRuntime, src_id: ObjId) {
    let (outs, pouts) = {
        let node = rt.web_audio.nodes.get_mut(&src_id).unwrap();
        (
            std::mem::take(&mut node.outputs),
            std::mem::take(&mut node.param_outputs),
        )
    };
    for dst in outs {
        if let Some(n) = rt.web_audio.nodes.get_mut(&dst) {
            n.inputs.retain(|&id| id != src_id);
        }
    }
    for p in pouts {
        if let Some(param) = rt.web_audio.params.get_mut(&p) {
            param.inputs.retain(|&id| id != src_id);
        }
    }
}

fn queue_audio_event(rt: &mut JsRuntime, ctx: ObjId, kind: AudioEventKind) {
    let ctx_realm = rt.heap.get(ctx.0).map_or(0, |o| o.realm);
    if ctx_realm != 0 && !rt.realms.is_active(ctx_realm) {
        return;
    }
    rt.web_audio.next_event_id = rt.web_audio.next_event_id.wrapping_add(1);
    let id = rt.web_audio.next_event_id;
    rt.web_audio
        .pending_events
        .push_back(PendingAudioEvent { id, ctx, kind });
}

fn finish_offline_render(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(render) = rt.web_audio.pending_renders.pop_front() else {
        return Ok(JsVal::Undefined);
    };
    let ctx = render.ctx;
    let buffer = render.buffer;
    let promise = render.promise;
    let ended_sources = render.ended_sources.clone();
    let ctx_realm = rt.heap[ctx.0].realm;
    if ctx_realm != 0 && !rt.realms.is_active(ctx_realm) {
        if let Some(data) = rt.web_audio.contexts.get_mut(&ctx) {
            data.state = "closed";
            data.scheduled_sources.clear();
        }
        return Ok(JsVal::Undefined);
    }
    // Keep `ctx`, `buffer`, `promise`, and `ended_sources` GC-rooted across all
    // JS `onstatechange` / `onended` / `oncomplete` callbacks triggered below.
    rt.web_audio.active_renders.push(render);

    rt.with_realm(ctx_realm, |rt| {
        // Dispatch `statechange` for the transition into `"running"` while
        // `ctx.state` is still `"running"`, in the context's owning Realm.
        if ctx_realm == 0 || rt.realms.is_active(ctx_realm) {
            let ev = crate::events::create(rt, "statechange", true);
            crate::events::dispatch(rt, ctx, ev);
        }

        for (ended_time, src_id) in ended_sources {
            if ctx_realm != 0 && !rt.realms.is_active(ctx_realm) {
                break;
            }
            if let Some(data) = rt.web_audio.contexts.get_mut(&ctx) {
                data.current_time = ended_time;
            }
            let ev = crate::events::create(rt, "ended", true);
            crate::events::dispatch(rt, src_id, ev);
        }

        if let Some(data) = rt.web_audio.contexts.get_mut(&ctx) {
            data.state = "closed";
            data.scheduled_sources.clear();
            if let Some(off) = &data.offline {
                data.current_time = f64::from(off.length) / f64::from(data.sample_rate).max(1.0);
            }
        }
        if ctx_realm == 0 || rt.realms.is_active(ctx_realm) {
            // Per W3C Web Audio `startRendering()`, settle the returned Promise
            // first and queue separate tasks for the `"closed"` `statechange`
            // event and the `complete` (`OfflineAudioCompletionEvent`) event.
            rt.settle_promise(promise, JsVal::Object(buffer), false);
            queue_audio_event(rt, ctx, AudioEventKind::StateChange);
            queue_audio_event(rt, ctx, AudioEventKind::Complete { buffer });
        }
    });
    rt.web_audio.active_renders.retain(|r| r.promise != promise);
    Ok(JsVal::Undefined)
}

pub(crate) fn tick(rt: &mut JsRuntime) -> bool {
    if rt.web_audio.pending_events.is_empty() {
        return false;
    }
    let count = rt.web_audio.pending_events.len().min(256);
    let mut ran = false;
    for _ in 0..count {
        let Some(item) = rt.web_audio.pending_events.pop_front() else {
            break;
        };
        let ev_id = item.id;
        let ctx = item.ctx;
        let kind = match item.kind {
            AudioEventKind::StateChange => AudioEventKind::StateChange,
            AudioEventKind::Complete { buffer } => AudioEventKind::Complete { buffer },
        };
        let ctx_realm = rt.heap.get(ctx.0).map_or(0, |o| o.realm);
        if ctx_realm != 0 && !rt.realms.is_active(ctx_realm) {
            continue;
        }
        ran = true;
        rt.web_audio.active_events.push(item);
        rt.with_realm(ctx_realm, |rt| {
            match kind {
                AudioEventKind::StateChange => {
                    let ev = crate::events::create(rt, "statechange", true);
                    crate::events::dispatch(rt, ctx, ev);
                }
                AudioEventKind::Complete { buffer } => {
                    let ev = crate::events::create_as(
                        rt,
                        "OfflineAudioCompletionEvent",
                        "complete",
                        true,
                    );
                    if let Some(&proto) = rt.dom_interfaces.get("OfflineAudioCompletionEvent") {
                        rt.heap[ev.0].proto = Some(proto);
                    }
                    let mut slot = PropSlot::data(JsVal::Object(buffer));
                    slot.writable = false;
                    rt.heap[ev.0].put("renderedBuffer", slot);
                    crate::events::dispatch(rt, ctx, ev);
                }
            }
            rt.drain_microtasks();
        });
        rt.web_audio.active_events.retain(|e| e.id != ev_id);
    }
    ran
}

/// Installs W3C Web Audio interfaces. Must run after `EventTarget` and `Event`
/// are installed so `BaseAudioContext`, `AudioContext`, `OfflineAudioContext`,
/// `AudioNode`, and `OfflineAudioCompletionEvent` inherit their proper prototypes.
pub(super) fn install(rt: &mut JsRuntime) {
    let illegal: crate::value::NativeFn =
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor"));

    // `AudioParam`
    let (_, param_proto) = crate::channels::interface(rt, "AudioParam", illegal, false);
    native_accessor_enum(
        rt,
        param_proto,
        "value",
        "get value",
        |rt, this, _| {
            let id = require_param(rt, &this)?;
            let p = &rt.web_audio.params[&id];
            let current_time = rt
                .web_audio
                .contexts
                .get(&p.ctx)
                .map_or(0.0, |c| c.current_time);
            Ok(JsVal::Number(eval_param_events(
                p.value,
                &p.events,
                current_time,
            )))
        },
        "set value",
        |rt, this, args| {
            let id = require_param(rt, &this)?;
            let value = read_finite_arg(rt, args, 0, "value")?;
            let ctx_id = rt.web_audio.params[&id].ctx;
            let current_time = rt
                .web_audio
                .contexts
                .get(&ctx_id)
                .map_or(0.0, |c| c.current_time);
            // Per W3C Web Audio `#dom-audioparam-value`, setting `.value` has the
            // effect of `setValueAtTime(value, currentTime)` and propagates any
            // validation error (such as `NotSupportedError` during an active curve).
            insert_param_event(
                rt,
                id,
                ParamEvent::SetValue {
                    time: current_time,
                    value,
                },
            )?;
            rt.web_audio.params.get_mut(&id).unwrap().value = value;
            Ok(JsVal::Undefined)
        },
    );
    native_getter_enum(
        rt,
        param_proto,
        "defaultValue",
        "get defaultValue",
        |rt, this, _| {
            let id = require_param(rt, &this)?;
            Ok(JsVal::Number(rt.web_audio.params[&id].default_value))
        },
    );
    native_getter_enum(
        rt,
        param_proto,
        "minValue",
        "get minValue",
        |rt, this, _| {
            let id = require_param(rt, &this)?;
            Ok(JsVal::Number(rt.web_audio.params[&id].min_value))
        },
    );
    native_getter_enum(
        rt,
        param_proto,
        "maxValue",
        "get maxValue",
        |rt, this, _| {
            let id = require_param(rt, &this)?;
            Ok(JsVal::Number(rt.web_audio.params[&id].max_value))
        },
    );
    native_accessor_enum(
        rt,
        param_proto,
        "automationRate",
        "get automationRate",
        |rt, this, _| {
            let id = require_param(rt, &this)?;
            Ok(JsVal::str(
                rt.web_audio.params[&id].automation_rate.as_str(),
            ))
        },
        "set automationRate",
        |rt, this, args| {
            let id = require_param(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?;
            let Some(rate) = (match &*text {
                "a-rate" => Some(AutomationRate::ARate),
                "k-rate" => Some(AutomationRate::KRate),
                _ => None,
            }) else {
                return Ok(JsVal::Undefined);
            };
            let p = rt.web_audio.params.get_mut(&id).unwrap();
            if p.fixed_k_rate && rate != AutomationRate::KRate {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            p.automation_rate = rate;
            Ok(JsVal::Undefined)
        },
    );
    rt.set_native_method(param_proto, "setValueAtTime", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let value = read_finite_arg(rt, args, 0, "value")?;
        let time = read_non_negative_time(rt, args, 1, "startTime")?;
        insert_param_event(rt, id, ParamEvent::SetValue { time, value })?;
        Ok(this)
    });
    rt.set_native_method(param_proto, "linearRampToValueAtTime", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let value = read_finite_arg(rt, args, 0, "value")?;
        let end_time = read_non_negative_time(rt, args, 1, "endTime")?;
        insert_param_event(rt, id, ParamEvent::LinearRamp { end_time, value })?;
        Ok(this)
    });
    rt.set_native_method(
        param_proto,
        "exponentialRampToValueAtTime",
        |rt, this, args| {
            let id = require_param(rt, &this)?;
            let value = read_finite_arg(rt, args, 0, "value")?;
            if value == 0.0 {
                return Err(rt.throw_str(
                    "RangeError: exponentialRampToValueAtTime value must be non-zero",
                ));
            }
            let end_time = read_non_negative_time(rt, args, 1, "endTime")?;
            insert_param_event(rt, id, ParamEvent::ExponentialRamp { end_time, value })?;
            Ok(this)
        },
    );
    rt.set_native_method(param_proto, "setTargetAtTime", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let target = read_finite_arg(rt, args, 0, "target")?;
        let start_time = read_non_negative_time(rt, args, 1, "startTime")?;
        let time_constant = read_non_negative_time(rt, args, 2, "timeConstant")?;
        insert_param_event(
            rt,
            id,
            ParamEvent::SetTarget {
                start_time,
                target,
                time_constant,
            },
        )?;
        Ok(this)
    });
    rt.set_native_method(param_proto, "setValueCurveAtTime", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let Some(seq @ JsVal::Object(_)) = args.first() else {
            return Err(rt.throw_str("TypeError: Expected sequence of curve values"));
        };
        let values = rt.collect_iterated_with(seq, |rt, item| {
            let n = rt.number_checked(&item)?;
            if !n.is_finite() {
                return Err(rt.throw_str("TypeError: Non-finite value in curve"));
            }
            Ok(n)
        })?;
        if values.len() < 2 {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        let start_time = read_non_negative_time(rt, args, 1, "startTime")?;
        let duration = read_finite_arg(rt, args, 2, "duration")?;
        if duration <= 0.0 {
            return Err(rt.throw_str("RangeError: 'duration' must be positive"));
        }
        insert_param_event(
            rt,
            id,
            ParamEvent::SetValueCurve {
                start_time,
                duration,
                values,
                cancel_time: None,
            },
        )?;
        Ok(this)
    });
    rt.set_native_method(param_proto, "cancelScheduledValues", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let cancel_time = read_non_negative_time(rt, args, 0, "cancelTime")?;
        rt.web_audio
            .params
            .get_mut(&id)
            .unwrap()
            .events
            .retain(|ev| !ev.cancelled_by(cancel_time));
        Ok(this)
    });
    rt.set_native_method(param_proto, "cancelAndHoldAtTime", |rt, this, args| {
        let id = require_param(rt, &this)?;
        let cancel_time = read_non_negative_time(rt, args, 0, "cancelTime")?;
        let base = param_base_value(rt, id);
        let events = &mut rt.web_audio.params.get_mut(&id).unwrap().events;
        cancel_and_hold(base, events, cancel_time);
        Ok(this)
    });
    idl::finish(
        rt,
        "AudioParam",
        None,
        0,
        "cancelScheduledValues cancelAndHoldAtTime",
        "setValueAtTime linearRampToValueAtTime exponentialRampToValueAtTime",
    );

    // `AudioNode` hierarchy (inherits `EventTarget`)
    let (_, node_proto) = crate::channels::interface(rt, "AudioNode", illegal, true);
    native_accessor_enum(
        rt,
        node_proto,
        "channelCount",
        "get channelCount",
        |rt, this, _| {
            let id = require_node(rt, &this)?;
            Ok(JsVal::Number(f64::from(
                rt.web_audio.nodes[&id].channel_count,
            )))
        },
        "set channelCount",
        |rt, this, args| {
            let id = require_node(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let n = integer_bits(rt.number_checked(val)?);
            let (ctx_id, is_dest, is_comp, cur_ch, max_ch) = {
                let node = &rt.web_audio.nodes[&id];
                (
                    node.ctx,
                    matches!(node.kind, NodeKind::Destination),
                    matches!(node.kind, NodeKind::DynamicsCompressor { .. }),
                    node.channel_count,
                    node.max_channel_count,
                )
            };
            let is_offline = rt
                .web_audio
                .contexts
                .get(&ctx_id)
                .is_some_and(|c| c.offline.is_some());
            if is_dest && is_offline {
                if n != cur_ch {
                    return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
                }
                return Ok(JsVal::Undefined);
            }
            if n == 0 || n > MAX_AUDIO_CHANNELS {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
            if is_comp && n > 2 {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
            if is_dest && n > max_ch {
                return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
            }
            rt.web_audio.nodes.get_mut(&id).unwrap().channel_count = n;
            Ok(JsVal::Undefined)
        },
    );
    native_accessor_enum(
        rt,
        node_proto,
        "channelCountMode",
        "get channelCountMode",
        |rt, this, _| {
            let id = require_node(rt, &this)?;
            Ok(JsVal::str(
                rt.web_audio.nodes[&id].channel_count_mode.as_str(),
            ))
        },
        "set channelCountMode",
        |rt, this, args| {
            let id = require_node(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?;
            let Some(mode) = (match &*text {
                "max" => Some(ChannelCountMode::Max),
                "clamped-max" => Some(ChannelCountMode::ClampedMax),
                "explicit" => Some(ChannelCountMode::Explicit),
                _ => None,
            }) else {
                return Ok(JsVal::Undefined);
            };
            let (ctx_id, is_dest, is_comp) = {
                let node = &rt.web_audio.nodes[&id];
                (
                    node.ctx,
                    matches!(node.kind, NodeKind::Destination),
                    matches!(node.kind, NodeKind::DynamicsCompressor { .. }),
                )
            };
            let is_offline = rt
                .web_audio
                .contexts
                .get(&ctx_id)
                .is_some_and(|c| c.offline.is_some());
            if is_dest && is_offline {
                if mode != ChannelCountMode::Explicit {
                    return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
                }
                return Ok(JsVal::Undefined);
            }
            if is_comp && mode == ChannelCountMode::Max {
                return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
            }
            rt.web_audio.nodes.get_mut(&id).unwrap().channel_count_mode = mode;
            Ok(JsVal::Undefined)
        },
    );
    native_accessor_enum(
        rt,
        node_proto,
        "channelInterpretation",
        "get channelInterpretation",
        |rt, this, _| {
            let id = require_node(rt, &this)?;
            Ok(JsVal::str(
                rt.web_audio.nodes[&id].channel_interpretation.as_str(),
            ))
        },
        "set channelInterpretation",
        |rt, this, args| {
            let id = require_node(rt, &this)?;
            let val = args.first().unwrap_or(&JsVal::Undefined);
            let text = rt.checked_text(val)?;
            let Some(interp) = (match &*text {
                "speakers" => Some(ChannelInterpretation::Speakers),
                "discrete" => Some(ChannelInterpretation::Discrete),
                _ => None,
            }) else {
                return Ok(JsVal::Undefined);
            };
            rt.web_audio
                .nodes
                .get_mut(&id)
                .unwrap()
                .channel_interpretation = interp;
            Ok(JsVal::Undefined)
        },
    );
    rt.set_native_method(node_proto, "connect", |rt, this, args| {
        let src_id = require_node(rt, &this)?;
        let Some(&JsVal::Object(dst_id)) = args.first() else {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'connect' on 'AudioNode': destination must be an AudioNode or AudioParam.",
            ));
        };
        let (src_ctx, src_outputs_count) = {
            let src = &rt.web_audio.nodes[&src_id];
            (src.ctx, src.num_outputs)
        };
        let output_idx = match args.get(1) {
            Some(v) if !matches!(v, JsVal::Undefined) => integer_bits(rt.number_checked(v)?),
            _ => 0,
        };
        if let Some((dst_ctx, dst_inputs_count)) = rt
            .web_audio
            .nodes
            .get(&dst_id)
            .map(|n| (n.ctx, n.num_inputs))
        {
            let input_idx = match args.get(2) {
                Some(v) if !matches!(v, JsVal::Undefined) => integer_bits(rt.number_checked(v)?),
                _ => 0,
            };
            if output_idx >= src_outputs_count || input_idx >= dst_inputs_count {
                return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
            }
            if src_ctx != dst_ctx {
                return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
            }
            let src_outputs = &mut rt.web_audio.nodes.get_mut(&src_id).unwrap().outputs;
            if !src_outputs.contains(&dst_id) {
                src_outputs.push(dst_id);
            }
            let dst_inputs = &mut rt.web_audio.nodes.get_mut(&dst_id).unwrap().inputs;
            if !dst_inputs.contains(&src_id) {
                dst_inputs.push(src_id);
            }
            return Ok(JsVal::Object(dst_id));
        }
        if let Some(param_ctx) = rt.web_audio.params.get(&dst_id).map(|p| p.ctx) {
            if output_idx >= src_outputs_count {
                return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
            }
            if src_ctx != param_ctx {
                return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
            }
            let src_pouts = &mut rt.web_audio.nodes.get_mut(&src_id).unwrap().param_outputs;
            if !src_pouts.contains(&dst_id) {
                src_pouts.push(dst_id);
            }
            let param_inputs = &mut rt.web_audio.params.get_mut(&dst_id).unwrap().inputs;
            if !param_inputs.contains(&src_id) {
                param_inputs.push(src_id);
            }
            return Ok(JsVal::Undefined);
        }
        Err(rt.throw_str(
            "TypeError: Failed to execute 'connect' on 'AudioNode': destination must be an AudioNode or AudioParam.",
        ))
    });
    rt.set_native_method(node_proto, "disconnect", |rt, this, args| {
        let src_id = require_node(rt, &this)?;
        let src_outputs_count = rt.web_audio.nodes[&src_id].num_outputs;
        match args.first() {
            None => {
                disconnect_all_outputs(rt, src_id);
                Ok(JsVal::Undefined)
            }
            Some(JsVal::Undefined) if args.len() == 1 => {
                disconnect_all_outputs(rt, src_id);
                Ok(JsVal::Undefined)
            }
            Some(JsVal::Undefined) => Err(rt.throw_str(
                "TypeError: Failed to execute 'disconnect' on 'AudioNode': invalid destination.",
            )),
            Some(&JsVal::Object(dst_id)) => {
                if let Some(dst_inputs_count) =
                    rt.web_audio.nodes.get(&dst_id).map(|n| n.num_inputs)
                {
                    if let Some(v) = args.get(1)
                        && !matches!(v, JsVal::Undefined)
                        && integer_bits(rt.number_checked(v)?) >= src_outputs_count
                    {
                        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                    }
                    if let Some(v) = args.get(2)
                        && !matches!(v, JsVal::Undefined)
                        && integer_bits(rt.number_checked(v)?) >= dst_inputs_count
                    {
                        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                    }
                    let removed_node = {
                        let outs = &mut rt.web_audio.nodes.get_mut(&src_id).unwrap().outputs;
                        if let Some(pos) = outs.iter().position(|&id| id == dst_id) {
                            outs.remove(pos);
                            true
                        } else {
                            false
                        }
                    };
                    if removed_node {
                        if let Some(n) = rt.web_audio.nodes.get_mut(&dst_id) {
                            n.inputs.retain(|&id| id != src_id);
                        }
                        return Ok(JsVal::Undefined);
                    }
                    return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
                }
                if rt.web_audio.params.contains_key(&dst_id) {
                    if let Some(v) = args.get(1)
                        && !matches!(v, JsVal::Undefined)
                        && integer_bits(rt.number_checked(v)?) >= src_outputs_count
                    {
                        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                    }
                    let removed_param = {
                        let pouts = &mut rt.web_audio.nodes.get_mut(&src_id).unwrap().param_outputs;
                        if let Some(pos) = pouts.iter().position(|&id| id == dst_id) {
                            pouts.remove(pos);
                            true
                        } else {
                            false
                        }
                    };
                    if removed_param {
                        if let Some(param) = rt.web_audio.params.get_mut(&dst_id) {
                            param.inputs.retain(|&id| id != src_id);
                        }
                        return Ok(JsVal::Undefined);
                    }
                    return Err(throw_dom_exception(rt, 15, "InvalidAccessError"));
                }
                Err(rt.throw_str(
                    "TypeError: Failed to execute 'disconnect' on 'AudioNode': invalid destination.",
                ))
            }
            Some(JsVal::Null) => Err(rt.throw_str(
                "TypeError: Failed to execute 'disconnect' on 'AudioNode': invalid destination.",
            )),
            Some(val) => {
                if args.len() > 1 && !matches!(args[1], JsVal::Undefined) {
                    return Err(rt.throw_str(
                        "TypeError: Failed to execute 'disconnect' on 'AudioNode': invalid destination.",
                    ));
                }
                let output_idx = integer_bits(rt.number_checked(val)?);
                if output_idx >= src_outputs_count {
                    return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                }
                disconnect_all_outputs(rt, src_id);
                Ok(JsVal::Undefined)
            }
        }
    });
    idl::finish(rt, "AudioNode", Some("EventTarget"), 0, "connect", "");

    let _ = crate::channels::interface(rt, "AudioDestinationNode", illegal, false);
    idl::finish(rt, "AudioDestinationNode", Some("AudioNode"), 0, "", "");

    // `GainNode(context, options?)`
    let _ = crate::channels::interface(
        rt,
        "GainNode",
        |rt, this, args| {
            let (id, ctx_id, opts) = parse_node_ctor_args(rt, "GainNode", &this, args)?;
            let node_opts = parse_audio_node_options(rt, opts.as_ref(), false)?;
            let gain_val = read_opt_finite(rt, opts.as_ref(), "gain")?;
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createGain")
            });
            apply_parsed_node_options(rt, node, node_opts);
            if let NodeKind::Gain { gain } = rt.web_audio.nodes[&node].kind {
                set_initial_param_value(rt, gain, gain_val);
            }
            Ok(JsVal::Object(node))
        },
        false,
    );
    idl::finish(rt, "GainNode", Some("AudioNode"), 1, "", "");

    // `AnalyserNode(context, options?)`
    let _ = crate::channels::interface(
        rt,
        "AnalyserNode",
        |rt, this, args| {
            let (id, ctx_id, opts) = parse_node_ctor_args(rt, "AnalyserNode", &this, args)?;
            let node_opts = parse_audio_node_options(rt, opts.as_ref(), false)?;
            let fft_size = if let Some(ref o) = opts {
                let v = rt.get_prop(o, "fftSize")?;
                if matches!(v, JsVal::Undefined) {
                    2048u32
                } else {
                    let n = integer_bits(rt.number_checked(&v)?);
                    if !(32..=32768).contains(&n) || !n.is_power_of_two() {
                        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
                    }
                    n
                }
            } else {
                2048u32
            };
            let max_db = read_opt_finite(rt, opts.as_ref(), "maxDecibels")?.unwrap_or(-30.0);
            let min_db = read_opt_finite(rt, opts.as_ref(), "minDecibels")?.unwrap_or(-100.0);
            if min_db >= max_db {
                return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
            }
            let smoothing =
                read_opt_finite(rt, opts.as_ref(), "smoothingTimeConstant")?.unwrap_or(0.8);
            if !(0.0..=1.0).contains(&smoothing) {
                return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
            }
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createAnalyser")
            });
            apply_parsed_node_options(rt, node, node_opts);
            rt.set_prop_raw(node, "fftSize", JsVal::Number(f64::from(fft_size)));
            rt.set_prop_raw(
                node,
                "frequencyBinCount",
                JsVal::Number(f64::from(fft_size / 2)),
            );
            rt.set_prop_raw(node, "minDecibels", JsVal::Number(min_db));
            rt.set_prop_raw(node, "maxDecibels", JsVal::Number(max_db));
            rt.set_prop_raw(node, "smoothingTimeConstant", JsVal::Number(smoothing));
            Ok(JsVal::Object(node))
        },
        false,
    );
    idl::finish(rt, "AnalyserNode", Some("AudioNode"), 1, "", "");

    // `BiquadFilterNode(context, options?)`
    let _ = crate::channels::interface(
        rt,
        "BiquadFilterNode",
        |rt, this, args| {
            let (id, ctx_id, opts) = parse_node_ctor_args(rt, "BiquadFilterNode", &this, args)?;
            let node_opts = parse_audio_node_options(rt, opts.as_ref(), false)?;
            let filter_type: Option<&'static str> = if let Some(ref o) = opts {
                let v = rt.get_prop(o, "type")?;
                if matches!(v, JsVal::Undefined) {
                    None
                } else {
                    let text = rt.checked_text(&v)?;
                    match &*text {
                        "lowpass" => Some("lowpass"),
                        "highpass" => Some("highpass"),
                        "bandpass" => Some("bandpass"),
                        "lowshelf" => Some("lowshelf"),
                        "highshelf" => Some("highshelf"),
                        "peaking" => Some("peaking"),
                        "notch" => Some("notch"),
                        "allpass" => Some("allpass"),
                        _ => {
                            return Err(rt.throw_str(format!(
                                "TypeError: Invalid BiquadFilterType '{text}'"
                            )));
                        }
                    }
                }
            } else {
                None
            };
            let q_val = read_opt_finite(rt, opts.as_ref(), "Q")?;
            let detune_val = read_opt_finite(rt, opts.as_ref(), "detune")?;
            let freq_val = read_opt_finite(rt, opts.as_ref(), "frequency")?;
            let gain_val = read_opt_finite(rt, opts.as_ref(), "gain")?;
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createBiquadFilter")
            });
            apply_parsed_node_options(rt, node, node_opts);
            if let Some(ty) = filter_type {
                rt.set_prop_raw(node, "type", JsVal::str(ty));
            }
            if let NodeKind::BiquadFilter {
                frequency,
                detune,
                q,
                gain,
            } = rt.web_audio.nodes[&node].kind
            {
                set_initial_param_value(rt, q, q_val);
                set_initial_param_value(rt, detune, detune_val);
                set_initial_param_value(rt, frequency, freq_val);
                set_initial_param_value(rt, gain, gain_val);
            }
            Ok(JsVal::Object(node))
        },
        false,
    );
    idl::finish(rt, "BiquadFilterNode", Some("AudioNode"), 1, "", "");

    // `DynamicsCompressorNode(context, options?)`
    let _ = crate::channels::interface(
        rt,
        "DynamicsCompressorNode",
        |rt, this, args| {
            let (id, ctx_id, opts) =
                parse_node_ctor_args(rt, "DynamicsCompressorNode", &this, args)?;
            let node_opts = parse_audio_node_options(rt, opts.as_ref(), true)?;
            let attack_val = read_opt_finite(rt, opts.as_ref(), "attack")?;
            let knee_val = read_opt_finite(rt, opts.as_ref(), "knee")?;
            let ratio_val = read_opt_finite(rt, opts.as_ref(), "ratio")?;
            let release_val = read_opt_finite(rt, opts.as_ref(), "release")?;
            let threshold_val = read_opt_finite(rt, opts.as_ref(), "threshold")?;
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createDynamicsCompressor")
            });
            apply_parsed_node_options(rt, node, node_opts);
            if let NodeKind::DynamicsCompressor {
                threshold,
                knee,
                ratio,
                attack,
                release,
            } = rt.web_audio.nodes[&node].kind
            {
                set_initial_param_value(rt, attack, attack_val);
                set_initial_param_value(rt, knee, knee_val);
                set_initial_param_value(rt, ratio, ratio_val);
                set_initial_param_value(rt, release, release_val);
                set_initial_param_value(rt, threshold, threshold_val);
            }
            Ok(JsVal::Object(node))
        },
        false,
    );
    idl::finish(rt, "DynamicsCompressorNode", Some("AudioNode"), 1, "", "");

    // `OscillatorNode(context, options?)` (inherits `AudioNode`)
    let (_, osc_proto) = crate::channels::interface(
        rt,
        "OscillatorNode",
        |rt, this, args| {
            let (id, ctx_id, opts) = parse_node_ctor_args(rt, "OscillatorNode", &this, args)?;
            let node_opts = parse_audio_node_options(rt, opts.as_ref(), false)?;
            let osc_type: Option<&'static str> = if let Some(ref o) = opts {
                let v = rt.get_prop(o, "type")?;
                if matches!(v, JsVal::Undefined) {
                    None
                } else {
                    let text = rt.checked_text(&v)?;
                    match &*text {
                        "sine" => Some("sine"),
                        "square" => Some("square"),
                        "sawtooth" => Some("sawtooth"),
                        "triangle" => Some("triangle"),
                        "custom" => {
                            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
                        }
                        _ => {
                            return Err(rt.throw_str(format!(
                                "TypeError: Invalid OscillatorType '{text}'"
                            )));
                        }
                    }
                }
            } else {
                None
            };
            let freq_val = read_opt_finite(rt, opts.as_ref(), "frequency")?;
            let detune_val = read_opt_finite(rt, opts.as_ref(), "detune")?;
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createOscillator")
            });
            apply_parsed_node_options(rt, node, node_opts);
            if let Some(ty) = osc_type {
                rt.set_prop_raw(node, "type", JsVal::str(ty));
            }
            if let NodeKind::Oscillator {
                frequency, detune, ..
            } = rt.web_audio.nodes[&node].kind
            {
                set_initial_param_value(rt, frequency, freq_val);
                set_initial_param_value(rt, detune, detune_val);
            }
            Ok(JsVal::Object(node))
        },
        false,
    );
    rt.set_hidden(osc_proto, "onended", JsVal::Null);
    rt.set_native_method(osc_proto, "start", |rt, this, args| {
        let id = require_node(rt, &this)?;
        let when = match args.first() {
            None | Some(JsVal::Undefined) => 0.0,
            Some(_) => read_non_negative_time(rt, args, 0, "when")?,
        };
        let ctx_id = {
            let node = rt.web_audio.nodes.get_mut(&id).unwrap();
            let NodeKind::Oscillator { start_time, .. } = &mut node.kind else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            if start_time.is_some() {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            *start_time = Some(when);
            node.ctx
        };
        if let Some(ctx) = rt.web_audio.contexts.get_mut(&ctx_id)
            && ctx
                .offline
                .as_ref()
                .is_some_and(|off| !off.rendering_started)
            && ctx.state != "closed"
        {
            ctx.scheduled_sources.push(id);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(osc_proto, "stop", |rt, this, args| {
        let id = require_node(rt, &this)?;
        let when = match args.first() {
            None | Some(JsVal::Undefined) => 0.0,
            Some(_) => read_non_negative_time(rt, args, 0, "when")?,
        };
        let started = match &rt.web_audio.nodes[&id].kind {
            NodeKind::Oscillator { start_time, .. } => start_time.is_some(),
            _ => return Err(rt.throw_str("TypeError: Illegal invocation")),
        };
        if !started {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if let NodeKind::Oscillator { stop_time, .. } =
            &mut rt.web_audio.nodes.get_mut(&id).unwrap().kind
        {
            *stop_time = Some(when);
        }
        Ok(JsVal::Undefined)
    });
    idl::finish(rt, "OscillatorNode", Some("AudioNode"), 1, "", "");

    // `AudioBufferSourceNode(context, options?)` (inherits `AudioNode`)
    let (_, src_proto) = crate::channels::interface(
        rt,
        "AudioBufferSourceNode",
        |rt, this, args| {
            let (id, ctx_id, opts) =
                parse_node_ctor_args(rt, "AudioBufferSourceNode", &this, args)?;
            let init_buf: Option<ObjId> = if let Some(ref o) = opts {
                let v = rt.get_prop(o, "buffer")?;
                match v {
                    JsVal::Undefined | JsVal::Null => None,
                    JsVal::Object(buf_id) if rt.web_audio.buffers.contains_key(&buf_id) => {
                        Some(buf_id)
                    }
                    _ => {
                        return Err(rt.throw_str(
                            "TypeError: Failed to construct 'AudioBufferSourceNode': 'buffer' must be an AudioBuffer or null.",
                        ));
                    }
                }
            } else {
                None
            };
            let detune_val = read_opt_finite(rt, opts.as_ref(), "detune")?;
            let loop_flag = if let Some(ref o) = opts {
                let v = rt.get_prop(o, "loop")?;
                if matches!(v, JsVal::Undefined) {
                    None
                } else {
                    Some(v.to_bool())
                }
            } else {
                None
            };
            let loop_end = read_opt_finite(rt, opts.as_ref(), "loopEnd")?;
            let loop_start = read_opt_finite(rt, opts.as_ref(), "loopStart")?;
            let playback_rate_val = read_opt_finite(rt, opts.as_ref(), "playbackRate")?;
            let realm = rt.heap[id.0].realm;
            let node = rt.with_realm(realm, |rt| {
                make_audio_node_into(rt, Some(id), ctx_id, "createBufferSource")
            });
            if let Some(buf_id) = init_buf
                && let NodeKind::BufferSource {
                    buffer,
                    buffer_was_set,
                    ..
                } = &mut rt.web_audio.nodes.get_mut(&node).unwrap().kind
            {
                *buffer = Some(buf_id);
                *buffer_was_set = true;
            }
            if let Some(lp) = loop_flag {
                rt.set_prop_raw(node, "loop", JsVal::Bool(lp));
            }
            if let Some(ls) = loop_start {
                rt.set_prop_raw(node, "loopStart", JsVal::Number(ls));
            }
            if let Some(le) = loop_end {
                rt.set_prop_raw(node, "loopEnd", JsVal::Number(le));
            }
            if let NodeKind::BufferSource {
                playback_rate,
                detune,
                ..
            } = rt.web_audio.nodes[&node].kind
            {
                set_initial_param_value(rt, playback_rate, playback_rate_val);
                set_initial_param_value(rt, detune, detune_val);
            }
            Ok(JsVal::Object(node))
        },
        false,
    );
    rt.set_hidden(src_proto, "onended", JsVal::Null);
    native_accessor_enum(
        rt,
        src_proto,
        "buffer",
        "get buffer",
        |rt, this, _| {
            let id = require_node(rt, &this)?;
            let NodeKind::BufferSource { buffer, .. } = rt.web_audio.nodes[&id].kind else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            Ok(match buffer {
                Some(buf_id) => JsVal::Object(buf_id),
                None => JsVal::Null,
            })
        },
        "set buffer",
        |rt, this, args| {
            let id = require_node(rt, &this)?;
            let new_buf = match args.first() {
                None | Some(JsVal::Null) | Some(JsVal::Undefined) => None,
                Some(JsVal::Object(buf_id)) if rt.web_audio.buffers.contains_key(buf_id) => {
                    Some(*buf_id)
                }
                _ => {
                    return Err(rt.throw_str(
                        "TypeError: Failed to set 'buffer' on 'AudioBufferSourceNode': value must be an AudioBuffer or null.",
                    ));
                }
            };
            let (already_set, needs_acquire) = {
                let NodeKind::BufferSource {
                    buffer_was_set,
                    acquired_buffer,
                    start_time,
                    ..
                } = &rt.web_audio.nodes[&id].kind
                else {
                    return Err(rt.throw_str("TypeError: Illegal invocation"));
                };
                (
                    *buffer_was_set,
                    start_time.is_some() && acquired_buffer.is_none(),
                )
            };
            if already_set && new_buf.is_some() {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            let acquired = if needs_acquire {
                new_buf.and_then(|buf_id| acquire_buffer_snapshot(rt, buf_id))
            } else {
                None
            };
            if let NodeKind::BufferSource {
                buffer,
                buffer_was_set,
                acquired_buffer,
                ..
            } = &mut rt.web_audio.nodes.get_mut(&id).unwrap().kind
            {
                *buffer = new_buf;
                if new_buf.is_none() {
                    *acquired_buffer = None;
                } else {
                    *buffer_was_set = true;
                    if acquired.is_some() {
                        *acquired_buffer = acquired;
                    }
                }
            }
            Ok(JsVal::Undefined)
        },
    );
    rt.set_native_method(src_proto, "start", |rt, this, args| {
        let id = require_node(rt, &this)?;
        let when = match args.first() {
            None | Some(JsVal::Undefined) => 0.0,
            Some(_) => read_non_negative_time(rt, args, 0, "when")?,
        };
        let offset = match args.get(1) {
            None | Some(JsVal::Undefined) => 0.0,
            Some(_) => read_non_negative_time(rt, args, 1, "offset")?,
        };
        let duration = match args.get(2) {
            None | Some(JsVal::Undefined) => None,
            Some(_) => Some(read_non_negative_time(rt, args, 2, "duration")?),
        };
        let (ctx_id, buf_to_acquire) = {
            let node = &rt.web_audio.nodes[&id];
            let NodeKind::BufferSource {
                buffer,
                start_time,
                ..
            } = &node.kind
            else {
                return Err(rt.throw_str("TypeError: Illegal invocation"));
            };
            if start_time.is_some() {
                return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
            }
            (node.ctx, *buffer)
        };
        let acquired = buf_to_acquire.and_then(|buf_id| acquire_buffer_snapshot(rt, buf_id));
        if let NodeKind::BufferSource {
            acquired_buffer,
            start_time,
            start_offset,
            start_duration,
            ..
        } = &mut rt.web_audio.nodes.get_mut(&id).unwrap().kind
        {
            *acquired_buffer = acquired;
            *start_time = Some(when);
            *start_offset = offset;
            *start_duration = duration;
        }
        if let Some(ctx) = rt.web_audio.contexts.get_mut(&ctx_id)
            && ctx
                .offline
                .as_ref()
                .is_some_and(|off| !off.rendering_started)
            && ctx.state != "closed"
        {
            ctx.scheduled_sources.push(id);
        }
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(src_proto, "stop", |rt, this, args| {
        let id = require_node(rt, &this)?;
        let when = match args.first() {
            None | Some(JsVal::Undefined) => 0.0,
            Some(_) => read_non_negative_time(rt, args, 0, "when")?,
        };
        let started = match &rt.web_audio.nodes[&id].kind {
            NodeKind::BufferSource { start_time, .. } => start_time.is_some(),
            _ => return Err(rt.throw_str("TypeError: Illegal invocation")),
        };
        if !started {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        if let NodeKind::BufferSource { stop_time, .. } =
            &mut rt.web_audio.nodes.get_mut(&id).unwrap().kind
        {
            *stop_time = Some(when);
        }
        Ok(JsVal::Undefined)
    });
    idl::finish(rt, "AudioBufferSourceNode", Some("AudioNode"), 1, "", "");

    for iface in ["MediaStream", "MediaStreamTrack"] {
        let p = rt.alloc_plain_obj();
        let c = rt.alloc_native_fn(iface, |rt, this, _| {
            let o = match this {
                JsVal::Object(oid) => oid,
                _ => rt.alloc_plain_obj(),
            };
            Ok(JsVal::Object(o))
        });
        rt.set_prop_raw(c, "prototype", JsVal::Object(p));
        rt.set_global(iface, JsVal::Object(c));
    }

    // `AudioBuffer`
    let (_, buf_proto) = crate::channels::interface(
        rt,
        "AudioBuffer",
        |rt, this, args| {
            let JsVal::Object(id) = this else {
                return Err(rt.throw_str("TypeError: AudioBuffer requires new"));
            };
            if id == rt.global_obj {
                return Err(rt.throw_str("TypeError: AudioBuffer requires new"));
            }
            let Some(opts @ JsVal::Object(_)) = args.first() else {
                return Err(rt.throw_str(
                    "TypeError: Failed to construct 'AudioBuffer': 1 argument required and must be an object.",
                ));
            };
            let ch_val = rt.get_prop(opts, "numberOfChannels")?;
            let len_val = rt.get_prop(opts, "length")?;
            let rate_val = rt.get_prop(opts, "sampleRate")?;
            let (channels, length, sample_rate) =
                validate_audio_params(rt, Some(&ch_val), Some(1), &len_val, &rate_val)?;
            let buf = alloc_audio_buffer(rt, Some(id), channels, length, sample_rate, None);
            Ok(JsVal::Object(buf))
        },
        false,
    );
    native_getter_enum(
        rt,
        buf_proto,
        "sampleRate",
        "get sampleRate",
        |rt, this, _| {
            let id = require_audio_buffer(rt, &this)?;
            Ok(JsVal::Number(f64::from(
                rt.web_audio.buffers[&id].sample_rate,
            )))
        },
    );
    native_getter_enum(rt, buf_proto, "length", "get length", |rt, this, _| {
        let id = require_audio_buffer(rt, &this)?;
        Ok(JsVal::Number(f64::from(rt.web_audio.buffers[&id].length)))
    });
    native_getter_enum(rt, buf_proto, "duration", "get duration", |rt, this, _| {
        let id = require_audio_buffer(rt, &this)?;
        let data = &rt.web_audio.buffers[&id];
        Ok(JsVal::Number(
            f64::from(data.length) / f64::from(data.sample_rate).max(1.0),
        ))
    });
    native_getter_enum(
        rt,
        buf_proto,
        "numberOfChannels",
        "get numberOfChannels",
        |rt, this, _| {
            let id = require_audio_buffer(rt, &this)?;
            Ok(JsVal::Number(rt.web_audio.buffers[&id].channels.len() as f64))
        },
    );
    rt.set_native_method(buf_proto, "getChannelData", |rt, this, args| {
        let id = require_audio_buffer(rt, &this)?;
        let Some(arg) = args.first() else {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'getChannelData' on 'AudioBuffer': 1 argument required.",
            ));
        };
        let idx = integer_bits(rt.number_checked(arg)?) as usize;
        let data = rt.web_audio.buffers.get_mut(&id).unwrap();
        match data.channels.get(idx).copied() {
            Some(ta) => {
                data.exposed_channel_data = true;
                Ok(JsVal::Object(ta))
            }
            None => Err(throw_dom_exception(rt, 1, "IndexSizeError")),
        }
    });
    rt.set_native_method(buf_proto, "copyFromChannel", |rt, this, args| {
        copy_channel(rt, &this, args, true)
    });
    rt.set_native_method(buf_proto, "copyToChannel", |rt, this, args| {
        copy_channel(rt, &this, args, false)
    });
    idl::finish(
        rt,
        "AudioBuffer",
        None,
        1,
        "getChannelData",
        "copyFromChannel copyToChannel",
    );

    // `OfflineAudioCompletionEvent` (inherits `Event`)
    let _ = crate::channels::interface(
        rt,
        "OfflineAudioCompletionEvent",
        |rt, this, args| {
            let JsVal::Object(ev) = this else {
                return Err(rt.throw_str("TypeError: OfflineAudioCompletionEvent requires new"));
            };
            if ev == rt.global_obj {
                return Err(rt.throw_str("TypeError: OfflineAudioCompletionEvent requires new"));
            }
            if args.len() < 2 {
                return Err(rt.throw_str(
                    "TypeError: Failed to construct 'OfflineAudioCompletionEvent': 2 arguments required.",
                ));
            }
            let ty = rt.checked_text(&args[0])?;
            let JsVal::Object(_) = args[1] else {
                return Err(rt.throw_str(
                    "TypeError: Failed to construct 'OfflineAudioCompletionEvent': parameter 2 is not an object.",
                ));
            };
            let buf_val = rt.get_prop(&args[1], "renderedBuffer")?;
            let buf_id = require_audio_buffer(rt, &buf_val).map_err(|_| {
                rt.throw_str(
                    "TypeError: Failed to construct 'OfflineAudioCompletionEvent': 'renderedBuffer' must be an AudioBuffer.",
                )
            })?;
            let bubbles = rt.get_prop(&args[1], "bubbles")?.to_bool();
            let cancelable = rt.get_prop(&args[1], "cancelable")?.to_bool();
            let created = crate::events::create_as(rt, "OfflineAudioCompletionEvent", &ty, false);
            if let Some(p) = rt.heap[ev.0].proto {
                rt.heap[created.0].proto = Some(p);
            } else if let Some(&proto) = rt.dom_interfaces.get("OfflineAudioCompletionEvent") {
                rt.heap[created.0].proto = Some(proto);
            }
            rt.set_prop_raw(created, "bubbles", JsVal::Bool(bubbles));
            rt.set_prop_raw(created, "cancelable", JsVal::Bool(cancelable));
            let mut slot = PropSlot::data(JsVal::Object(buf_id));
            slot.writable = false;
            rt.heap[created.0].put("renderedBuffer", slot);
            Ok(JsVal::Object(created))
        },
        false,
    );
    idl::finish(rt, "OfflineAudioCompletionEvent", Some("Event"), 2, "", "");

    // `BaseAudioContext` (inherits `EventTarget`)
    let (_, base_proto) = crate::channels::interface(rt, "BaseAudioContext", illegal, true);
    rt.set_hidden(base_proto, "onstatechange", JsVal::Null);
    native_getter_enum(
        rt,
        base_proto,
        "sampleRate",
        "get sampleRate",
        |rt, this, _| {
            let id = require_context(rt, &this)?;
            Ok(JsVal::Number(f64::from(
                rt.web_audio.contexts[&id].sample_rate,
            )))
        },
    );
    native_getter_enum(
        rt,
        base_proto,
        "currentTime",
        "get currentTime",
        |rt, this, _| {
            let id = require_context(rt, &this)?;
            Ok(JsVal::Number(rt.web_audio.contexts[&id].current_time))
        },
    );
    native_getter_enum(rt, base_proto, "state", "get state", |rt, this, _| {
        let id = require_context(rt, &this)?;
        Ok(JsVal::str(rt.web_audio.contexts[&id].state))
    });
    native_getter_enum(
        rt,
        base_proto,
        "destination",
        "get destination",
        |rt, this, _| {
            let id = require_context(rt, &this)?;
            Ok(JsVal::Object(rt.web_audio.contexts[&id].destination))
        },
    );

    macro_rules! node_factory {
        ($($method:literal),+ $(,)?) => {
            $(
                rt.set_native_method(base_proto, $method, |rt, this, _| {
                    let ctx_id = require_context(rt, &this)?;
                    let ctx_realm = rt.heap[ctx_id.0].realm;
                    let node = rt.with_realm(ctx_realm, |rt| make_audio_node(rt, ctx_id, $method));
                    Ok(JsVal::Object(node))
                });
            )+
        };
    }
    node_factory!(
        "createGain",
        "createAnalyser",
        "createBufferSource",
        "createMediaStreamSource",
        "createMediaElementSource",
        "createOscillator",
        "createBiquadFilter",
        "createDynamicsCompressor",
        "createScriptProcessor",
    );

    rt.set_native_method(base_proto, "createBuffer", |rt, this, args| {
        let ctx_id = require_context(rt, &this)?;
        if args.len() < 3 {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'createBuffer' on 'BaseAudioContext': 3 arguments required.",
            ));
        }
        let (channels, length, sample_rate) =
            validate_audio_params(rt, Some(&args[0]), None, &args[1], &args[2])?;
        let ctx_realm = rt.heap[ctx_id.0].realm;
        let buf = rt.with_realm(ctx_realm, |rt| {
            alloc_audio_buffer(rt, None, channels, length, sample_rate, None)
        });
        Ok(JsVal::Object(buf))
    });

    rt.set_native_method(base_proto, "decodeAudioData", |rt, this, args| {
        let Ok(ctx_id) = require_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        let ctx_realm = rt.heap[ctx_id.0].realm;
        let buf = rt.with_realm(ctx_realm, |rt| {
            alloc_audio_buffer(rt, None, 1, 1, 48_000.0, None)
        });
        if let Some(JsVal::Object(cb)) = args.get(1)
            && rt.is_callable(*cb)
        {
            let _ = rt.call_function(*cb, JsVal::Undefined, &[JsVal::Object(buf)]);
        }
        let promise = rt.with_realm(ctx_realm, |rt| {
            rt.create_promise(PromiseState::Fulfilled(JsVal::Object(buf)))
        });
        Ok(JsVal::Object(promise))
    });
    idl::finish(
        rt,
        "BaseAudioContext",
        Some("EventTarget"),
        0,
        "decodeAudioData",
        "",
    );
    if let Some(JsVal::Object(f)) = rt.heap[base_proto.0]
        .props
        .get("createBuffer")
        .map(|s| s.value.clone())
    {
        rt.heap[f.0].native_length = 3;
    }

    // `AudioContext` (inherits `BaseAudioContext`)
    let (ac_ctor, ac_proto) = crate::channels::interface(
        rt,
        "AudioContext",
        |rt, this, args| {
            let JsVal::Object(o) = this else {
                return Err(rt.throw_str("TypeError: AudioContext requires new"));
            };
            if o == rt.global_obj {
                return Err(rt.throw_str("TypeError: AudioContext requires new"));
            }
            let mut sample_rate = 44_100.0f32;
            if let Some(opts) = args.first()
                && !opts.is_nullish()
            {
                if !matches!(opts, JsVal::Object(_)) {
                    return Err(rt.throw_str(
                        "TypeError: Failed to construct 'AudioContext': parameter 1 is not an object.",
                    ));
                }
                let rate_val = rt.get_prop(opts, "sampleRate")?;
                if !matches!(rate_val, JsVal::Undefined) {
                    let n = rt.number_checked(&rate_val)?;
                    if !n.is_finite() {
                        return Err(rt.throw_str("TypeError: Non-finite 'sampleRate'"));
                    }
                    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&n) {
                        return Err(throw_dom_exception(rt, 9, "NotSupportedError"));
                    }
                    sample_rate = n as f32;
                }
            }
            let dest = make_destination(rt, o, 2);
            rt.web_audio.contexts.insert(
                o,
                ContextData {
                    sample_rate,
                    current_time: 0.0,
                    state: "suspended",
                    destination: dest,
                    scheduled_sources: Vec::new(),
                    offline: None,
                },
            );
            rt.set_prop_raw(o, "onstatechange", JsVal::Null);
            Ok(JsVal::Object(o))
        },
        false,
    );
    native_getter_enum(
        rt,
        ac_proto,
        "baseLatency",
        "get baseLatency",
        |rt, this, _| {
            let _ = require_realtime_context(rt, &this)?;
            Ok(JsVal::Number(0.01))
        },
    );
    rt.set_native_method(ac_proto, "resume", |rt, this, _| {
        let Ok(id) = require_realtime_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        let prev = rt.web_audio.contexts[&id].state;
        if prev == "closed" {
            let err = throw_dom_exception(rt, 11, "InvalidStateError");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        if prev != "running" {
            rt.web_audio.contexts.get_mut(&id).unwrap().state = "running";
            queue_audio_event(rt, id, AudioEventKind::StateChange);
        }
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)),
        ))
    });
    rt.set_native_method(ac_proto, "suspend", |rt, this, _| {
        let Ok(id) = require_realtime_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        let prev = rt.web_audio.contexts[&id].state;
        if prev == "closed" {
            let err = throw_dom_exception(rt, 11, "InvalidStateError");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        if prev != "suspended" {
            rt.web_audio.contexts.get_mut(&id).unwrap().state = "suspended";
            queue_audio_event(rt, id, AudioEventKind::StateChange);
        }
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)),
        ))
    });
    rt.set_native_method(ac_proto, "close", |rt, this, _| {
        let Ok(id) = require_realtime_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        let prev = rt.web_audio.contexts[&id].state;
        let ctx = rt.web_audio.contexts.get_mut(&id).unwrap();
        ctx.state = "closed";
        ctx.scheduled_sources.clear();
        if prev != "closed" {
            queue_audio_event(rt, id, AudioEventKind::StateChange);
        }
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)),
        ))
    });
    idl::finish(rt, "AudioContext", Some("BaseAudioContext"), 0, "", "");
    rt.set_global("webkitAudioContext", JsVal::Object(ac_ctor));

    // `OfflineAudioContext` (separate interface inheriting `BaseAudioContext`)
    let (off_ctor, off_proto) = crate::channels::interface(
        rt,
        "OfflineAudioContext",
        |rt, this, args| {
            let JsVal::Object(o) = this else {
                return Err(rt.throw_str("TypeError: OfflineAudioContext requires new"));
            };
            if o == rt.global_obj {
                return Err(rt.throw_str("TypeError: OfflineAudioContext requires new"));
            }
            let (channels, length, sample_rate) = if args.len() == 1 {
                let opts = &args[0];
                if !matches!(opts, JsVal::Object(_)) {
                    return Err(rt.throw_str(
                        "TypeError: Failed to construct 'OfflineAudioContext': options must be an object.",
                    ));
                }
                let ch_val = rt.get_prop(opts, "numberOfChannels")?;
                let len_val = rt.get_prop(opts, "length")?;
                let rate_val = rt.get_prop(opts, "sampleRate")?;
                validate_audio_params(rt, Some(&ch_val), Some(1), &len_val, &rate_val)?
            } else if args.len() >= 3 {
                validate_audio_params(rt, Some(&args[0]), None, &args[1], &args[2])?
            } else {
                return Err(rt.throw_str(
                    "TypeError: Failed to construct 'OfflineAudioContext': expected (options) or (numberOfChannels, length, sampleRate).",
                ));
            };
            let dest = make_destination(rt, o, channels);
            rt.web_audio.contexts.insert(
                o,
                ContextData {
                    sample_rate,
                    current_time: 0.0,
                    state: "suspended",
                    destination: dest,
                    scheduled_sources: Vec::new(),
                    offline: Some(OfflineData {
                        number_of_channels: channels,
                        length,
                        rendering_started: false,
                    }),
                },
            );
            rt.set_prop_raw(o, "onstatechange", JsVal::Null);
            rt.set_prop_raw(o, "oncomplete", JsVal::Null);
            Ok(JsVal::Object(o))
        },
        false,
    );
    rt.set_hidden(off_proto, "oncomplete", JsVal::Null);
    native_getter_enum(rt, off_proto, "length", "get length", |rt, this, _| {
        let id = require_offline_context(rt, &this)?;
        let off = rt.web_audio.contexts[&id].offline.as_ref().unwrap();
        Ok(JsVal::Number(f64::from(off.length)))
    });
    rt.set_native_method(off_proto, "startRendering", |rt, this, _| {
        let Ok(id) = require_offline_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        let (destination, channels, length, sample_rate) = {
            let ctx = rt.web_audio.contexts.get_mut(&id).unwrap();
            let off = ctx.offline.as_mut().unwrap();
            if off.rendering_started {
                let err = throw_dom_exception(rt, 11, "InvalidStateError");
                return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
            }
            off.rendering_started = true;
            ctx.state = "running";
            (
                ctx.destination,
                off.number_of_channels,
                off.length,
                ctx.sample_rate,
            )
        };
        let (rendered_channels, ended_sources) = match build_and_render_offline_graph(
            rt,
            id,
            destination,
            channels,
            length,
            sample_rate,
        ) {
            Ok(res) => res,
            Err(err) => {
                if let Some(ctx) = rt.web_audio.contexts.get_mut(&id) {
                    ctx.state = "closed";
                    ctx.scheduled_sources.clear();
                }
                queue_audio_event(rt, id, AudioEventKind::StateChange);
                return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
            }
        };
        let ctx_realm = rt.heap[id.0].realm;
        let (buffer, promise, cb) = rt.with_realm(ctx_realm, |rt| {
            let buffer = alloc_audio_buffer(
                rt,
                None,
                channels,
                length,
                sample_rate,
                Some(&rendered_channels),
            );
            let promise = rt.create_promise(PromiseState::Pending);
            let cb = rt.alloc_native_fn("finishOfflineRender", finish_offline_render);
            (buffer, promise, cb)
        });
        rt.web_audio.pending_renders.push_back(PendingRender {
            ctx: id,
            buffer,
            promise,
            ended_sources,
        });
        rt.enqueue_callback_microtask(cb);
        Ok(JsVal::Object(promise))
    });
    idl::finish(rt, "OfflineAudioContext", Some("BaseAudioContext"), 1, "", "");
    rt.set_global("webkitOfflineAudioContext", JsVal::Object(off_ctor));
}
