//! W3C Web Audio API (`BaseAudioContext`, `AudioContext`, `OfflineAudioContext`,
//! `AudioBuffer` with genuine `Float32Array` channels, and `OfflineAudioCompletionEvent`).
use super::{idl, native_getter_enum, throw_dom_exception};
use crate::value::{
    BufferView, JsVal, ObjId, ObjectKind, PropSlot, PromiseState, TypedKind, integer_bits,
};
use crate::vm::JsRuntime;
use std::collections::{HashMap, VecDeque};

const MAX_AUDIO_CHANNELS: u32 = 32;
const MIN_SAMPLE_RATE: f64 = 3_000.0;
const MAX_SAMPLE_RATE: f64 = 768_000.0;
const MAX_AUDIO_BUFFER_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) struct AudioBufferData {
    channels: Vec<ObjId>,
    length: u32,
    sample_rate: f32,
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
    offline: Option<OfflineData>,
}

struct PendingRender {
    ctx: ObjId,
    buffer: ObjId,
    promise: ObjId,
}

#[derive(Default)]
pub(crate) struct State {
    buffers: HashMap<ObjId, AudioBufferData>,
    contexts: HashMap<ObjId, ContextData>,
    pending_renders: VecDeque<PendingRender>,
}

impl State {
    pub(crate) fn trace(&self, mut mark: impl FnMut(ObjId)) {
        for r in &self.pending_renders {
            mark(r.ctx);
            mark(r.buffer);
            mark(r.promise);
        }
    }

    pub(crate) fn owners(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.buffers.keys().copied().chain(self.contexts.keys().copied())
    }

    pub(crate) fn edges(&self, id: ObjId) -> Vec<ObjId> {
        let mut out = Vec::new();
        if let Some(buf) = self.buffers.get(&id) {
            out.extend_from_slice(&buf.channels);
        }
        if let Some(ctx) = self.contexts.get(&id) {
            out.push(ctx.destination);
        }
        out
    }

    pub(crate) fn sweep(&mut self, marked: &[bool]) {
        self.buffers.retain(|id, _| marked.get(id.0) == Some(&true));
        self.contexts.retain(|id, _| marked.get(id.0) == Some(&true));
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
    for _ in 0..channels {
        let ta = rt.alloc_obj(
            Some(f32_proto),
            ObjectKind::TypedArray {
                kind: TypedKind::Float32,
                view: BufferView::fixed(vec![0u8; byte_len]),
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
    }
    Ok(JsVal::Undefined)
}

fn make_audio_param(rt: &mut JsRuntime, value: f64) -> ObjId {
    let param = rt.alloc_plain_obj();
    rt.set_prop_raw(param, "value", JsVal::Number(value));
    rt.set_prop_raw(param, "defaultValue", JsVal::Number(value));
    rt.set_prop_raw(param, "minValue", JsVal::Number(-3.4028235e38));
    rt.set_prop_raw(param, "maxValue", JsVal::Number(3.4028235e38));
    for name in [
        "setValueAtTime",
        "linearRampToValueAtTime",
        "exponentialRampToValueAtTime",
        "setTargetAtTime",
        "setValueCurveAtTime",
        "cancelScheduledValues",
        "cancelAndHoldAtTime",
    ] {
        rt.set_native_method(param, name, |_, this, _| Ok(this));
    }
    param
}

fn make_audio_node(rt: &mut JsRuntime, ctx_id: ObjId, iface: &str) -> ObjId {
    let proto = rt
        .dom_interfaces
        .get(iface)
        .or_else(|| rt.dom_interfaces.get("AudioNode"))
        .copied();
    let node = rt.alloc_obj(proto, ObjectKind::Ordinary);
    rt.set_prop_raw(node, "context", JsVal::Object(ctx_id));
    let gain = make_audio_param(rt, 1.0);
    let frequency = make_audio_param(rt, 440.0);
    let detune = make_audio_param(rt, 0.0);
    let playback_rate = make_audio_param(rt, 1.0);
    let q = make_audio_param(rt, 1.0);
    let threshold = make_audio_param(rt, -24.0);
    let knee = make_audio_param(rt, 30.0);
    let ratio = make_audio_param(rt, 12.0);
    let attack = make_audio_param(rt, 0.003);
    let release = make_audio_param(rt, 0.25);
    rt.set_prop_raw(node, "gain", JsVal::Object(gain));
    rt.set_prop_raw(node, "frequency", JsVal::Object(frequency));
    rt.set_prop_raw(node, "detune", JsVal::Object(detune));
    rt.set_prop_raw(node, "playbackRate", JsVal::Object(playback_rate));
    rt.set_prop_raw(node, "Q", JsVal::Object(q));
    rt.set_prop_raw(node, "threshold", JsVal::Object(threshold));
    rt.set_prop_raw(node, "knee", JsVal::Object(knee));
    rt.set_prop_raw(node, "ratio", JsVal::Object(ratio));
    rt.set_prop_raw(node, "attack", JsVal::Object(attack));
    rt.set_prop_raw(node, "release", JsVal::Object(release));
    rt.set_prop_raw(node, "reduction", JsVal::Number(0.0));
    rt.set_prop_raw(node, "type", JsVal::str("sine"));
    rt.set_prop_raw(node, "fftSize", JsVal::Number(2048.0));
    rt.set_prop_raw(node, "frequencyBinCount", JsVal::Number(1024.0));
    rt.set_prop_raw(node, "channelCount", JsVal::Number(2.0));
    rt.set_prop_raw(node, "numberOfInputs", JsVal::Number(1.0));
    rt.set_prop_raw(node, "numberOfOutputs", JsVal::Number(1.0));
    rt.set_prop_raw(node, "buffer", JsVal::Null);
    rt.set_prop_raw(node, "onended", JsVal::Null);
    rt.set_native_method(node, "start", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(node, "stop", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(node, "getByteTimeDomainData", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(node, "getByteFrequencyData", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(node, "getFloatTimeDomainData", |_, _, _| Ok(JsVal::Undefined));
    rt.set_native_method(node, "getFloatFrequencyData", |_, _, _| Ok(JsVal::Undefined));
    node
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
    rt.set_prop_raw(dest, "channelCount", JsVal::Number(max_channels as f64));
    rt.set_prop_raw(dest, "numberOfInputs", JsVal::Number(1.0));
    rt.set_prop_raw(dest, "numberOfOutputs", JsVal::Number(0.0));
    dest
}

fn finish_offline_render(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> Result<JsVal, JsVal> {
    let Some(PendingRender {
        ctx,
        buffer,
        promise,
    }) = rt.web_audio.pending_renders.pop_front()
    else {
        return Ok(JsVal::Undefined);
    };
    if let Some(data) = rt.web_audio.contexts.get_mut(&ctx) {
        data.state = "closed";
        if let Some(off) = &data.offline {
            data.current_time = f64::from(off.length) / f64::from(data.sample_rate).max(1.0);
        }
    }
    let ev = crate::events::create_as(rt, "OfflineAudioCompletionEvent", "complete", true);
    if let Some(&proto) = rt.dom_interfaces.get("OfflineAudioCompletionEvent") {
        rt.heap[ev.0].proto = Some(proto);
    }
    let mut slot = PropSlot::data(JsVal::Object(buffer));
    slot.writable = false;
    rt.heap[ev.0].put("renderedBuffer", slot);
    crate::events::dispatch(rt, ctx, ev);
    rt.settle_promise(promise, JsVal::Object(buffer), false);
    Ok(JsVal::Undefined)
}

/// Installs W3C Web Audio interfaces. Must run after `EventTarget` and `Event`
/// are installed so `BaseAudioContext`, `AudioContext`, `OfflineAudioContext`,
/// `AudioNode`, and `OfflineAudioCompletionEvent` inherit their proper prototypes.
pub(super) fn install(rt: &mut JsRuntime) {
    let illegal: crate::value::NativeFn =
        |rt, _, _| Err(rt.throw_str("TypeError: Illegal constructor"));

    // `AudioNode` hierarchy (inherits `EventTarget`)
    let (_, node_proto) = crate::channels::interface(rt, "AudioNode", illegal, true);
    rt.set_native_method(node_proto, "connect", |_, _, args| {
        Ok(args.first().cloned().unwrap_or(JsVal::Undefined))
    });
    rt.set_native_method(node_proto, "disconnect", |_, _, _| Ok(JsVal::Undefined));
    idl::finish(rt, "AudioNode", Some("EventTarget"), 0, "connect", "");

    for sub in [
        "AnalyserNode",
        "GainNode",
        "AudioBufferSourceNode",
        "AudioDestinationNode",
        "DynamicsCompressorNode",
        "OscillatorNode",
        "BiquadFilterNode",
    ] {
        let _ = crate::channels::interface(rt, sub, illegal, false);
        idl::finish(rt, sub, Some("AudioNode"), 0, "", "");
    }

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
            let buf = alloc_audio_buffer(rt, Some(id), channels, length, sample_rate);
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
        match rt.web_audio.buffers[&id].channels.get(idx) {
            Some(&ta) => Ok(JsVal::Object(ta)),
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
        ($($method:literal => $iface:literal),+ $(,)?) => {
            $(
                rt.set_native_method(base_proto, $method, |rt, this, _| {
                    let ctx_id = require_context(rt, &this)?;
                    Ok(JsVal::Object(make_audio_node(rt, ctx_id, $iface)))
                });
            )+
        };
    }
    node_factory!(
        "createGain" => "GainNode",
        "createAnalyser" => "AnalyserNode",
        "createBufferSource" => "AudioBufferSourceNode",
        "createMediaStreamSource" => "AudioNode",
        "createMediaElementSource" => "AudioNode",
        "createOscillator" => "OscillatorNode",
        "createBiquadFilter" => "BiquadFilterNode",
        "createDynamicsCompressor" => "DynamicsCompressorNode",
        "createScriptProcessor" => "AudioNode",
    );

    rt.set_native_method(base_proto, "createBuffer", |rt, this, args| {
        let _ = require_context(rt, &this)?;
        if args.len() < 3 {
            return Err(rt.throw_str(
                "TypeError: Failed to execute 'createBuffer' on 'BaseAudioContext': 3 arguments required.",
            ));
        }
        let (channels, length, sample_rate) =
            validate_audio_params(rt, Some(&args[0]), None, &args[1], &args[2])?;
        Ok(JsVal::Object(alloc_audio_buffer(
            rt,
            None,
            channels,
            length,
            sample_rate,
        )))
    });

    rt.set_native_method(base_proto, "decodeAudioData", |rt, this, args| {
        if require_context(rt, &this).is_err() {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        }
        let buf = alloc_audio_buffer(rt, None, 1, 1, 48_000.0);
        if let Some(JsVal::Object(cb)) = args.get(1)
            && rt.is_callable(*cb)
        {
            let _ = rt.call_function(*cb, JsVal::Undefined, &[JsVal::Object(buf)]);
        }
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Object(buf))),
        ))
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
        rt.web_audio.contexts.get_mut(&id).unwrap().state = "running";
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)),
        ))
    });
    rt.set_native_method(ac_proto, "suspend", |rt, this, _| {
        let Ok(id) = require_realtime_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        rt.web_audio.contexts.get_mut(&id).unwrap().state = "suspended";
        Ok(JsVal::Object(
            rt.create_promise(PromiseState::Fulfilled(JsVal::Undefined)),
        ))
    });
    rt.set_native_method(ac_proto, "close", |rt, this, _| {
        let Ok(id) = require_realtime_context(rt, &this) else {
            let err = rt.throw_str("TypeError: Illegal invocation");
            return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
        };
        rt.web_audio.contexts.get_mut(&id).unwrap().state = "closed";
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
        let (channels, length, sample_rate) = {
            let ctx = rt.web_audio.contexts.get_mut(&id).unwrap();
            let off = ctx.offline.as_mut().unwrap();
            if off.rendering_started {
                let err = throw_dom_exception(rt, 11, "InvalidStateError");
                return Ok(JsVal::Object(rt.create_promise(PromiseState::Rejected(err))));
            }
            off.rendering_started = true;
            ctx.state = "running";
            (off.number_of_channels, off.length, ctx.sample_rate)
        };
        let buffer = alloc_audio_buffer(rt, None, channels, length, sample_rate);
        let promise = rt.create_promise(PromiseState::Pending);
        rt.web_audio.pending_renders.push_back(PendingRender {
            ctx: id,
            buffer,
            promise,
        });
        let cb = rt.alloc_native_fn("finishOfflineRender", finish_offline_render);
        rt.enqueue_callback_microtask(cb);
        Ok(JsVal::Object(promise))
    });
    idl::finish(rt, "OfflineAudioContext", Some("BaseAudioContext"), 1, "", "");
    rt.set_global("webkitOfflineAudioContext", JsVal::Object(off_ctor));
}
